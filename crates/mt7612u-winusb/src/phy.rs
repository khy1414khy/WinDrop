//! 채널 튜닝 (Linux `mt76x2/usb_phy.c` `mt76x2u_phy_set_channel`, `mt76x2/phy.c`, `mt76x02_phy.c`).
//!
//! 2.4 GHz 는 20/40 MHz, 5 GHz 는 20/40/80 MHz. MCU 에는 전체 대역의 중심 채널과 primary 위치
//! (`bw_index`)를 보낸다.

use radio_phy::{ChannelWidth, validate_channel_width};

use crate::eeprom::{Eeprom, RxGain};
use crate::error::{DriverError, Result};
use crate::io::{Mt76Io, UsbIo};
use crate::mac;
use crate::mcu::{Cal, ChannelMsg, Mcu};
use crate::regs::*;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Tuning {
    pub primary: u8,
    pub width: ChannelWidth,
    pub center: u8,
    /// MCU bw code: 0 = 20, 1 = 40, 2 = 80 MHz.
    pub bw: u8,
    pub bw_index: u8,
    /// Position of the primary 20 MHz channel inside the bandwidth (`ch_group_index`).
    pub ctrl: u8,
}

impl Tuning {
    pub fn new(primary: u8, width: ChannelWidth) -> Result<Self> {
        validate_channel_width(primary, width).map_err(|_| DriverError::InvalidChannel(primary, width))?;
        let base = if primary >= 149 { 149 } else { 36 };
        let (bw, bw_index, ctrl) = match width {
            ChannelWidth::Bw20 => (0, 0, 0),
            ChannelWidth::Bw40 => {
                let above = if primary <= 14 { primary <= 7 } else { ((primary - base) / 4).is_multiple_of(2) };
                if above { (1, 1, 0) } else { (1, 3, 1) }
            }
            ChannelWidth::Bw80 => {
                let ctrl = ((primary - base) / 4) % 4;
                (2, ctrl, ctrl)
            }
        };
        let center = match width {
            ChannelWidth::Bw20 => primary,
            ChannelWidth::Bw40 => primary + 2 - ctrl * 4,
            ChannelWidth::Bw80 => primary + 6 - ctrl * 4,
        };
        Ok(Self { primary, width, center, bw, bw_index, ctrl })
    }

    pub fn is_5ghz(&self) -> bool {
        self.primary > 14
    }

    /// `ext_cca_chan[ch_group_index]`.
    pub fn ext_cca(&self) -> u32 {
        const ORDER: [[u32; 4]; 4] = [[0, 1, 2, 3], [1, 0, 2, 3], [2, 3, 1, 0], [3, 2, 1, 0]];
        let o = ORDER[usize::from(self.ctrl)];
        o[0] | (o[1] << 2) | (o[2] << 4) | (o[3] << 6) | ((1 << self.ctrl) << 8)
    }
}

/// 채널별 보정 상태.
#[derive(Debug, Clone)]
pub struct Calibration {
    pub rev: u16,
    pub chainmask: u16,
    /// `true` 면 매 튜닝마다 전체 채널 보정을 다시 한다 (느림).
    pub always: bool,
    init_done: bool,
    done: Vec<(u8, u8)>,
}

impl Calibration {
    pub fn new(rev: u16, chainmask: u16, always: bool) -> Self {
        Self {
            rev,
            chainmask,
            always,
            init_done: false,
            done: Vec::new(),
        }
    }
}

fn set_txpower_regs<I: UsbIo + ?Sized>(io: &mut I, ee: &Eeprom, band_5g: bool) -> Result<()> {
    let ext_pa = ee.ext_pa(band_5g);
    let pa_mode = if band_5g {
        io.wr(TX_ALC_CFG_2, if ext_pa { 0x2f0f_0400 } else { 0x1b0f_0400 })?;
        io.wr(TX_ALC_CFG_3, if ext_pa { 0x2f0f_0476 } else { 0x1b0f_0476 })?;
        let adj = if ext_pa { 0x0400_0000 } else { 0 };
        io.wr(RF_PA_MODE_ADJ0, adj)?;
        io.wr(RF_PA_MODE_ADJ1, adj)?;
        [0x0000_ffff, 0x00ff_00ff]
    } else {
        io.wr(TX_ALC_CFG_2, 0x3516_0a00)?;
        io.wr(TX_ALC_CFG_3, 0x3516_0a06)?;
        io.wr(RF_PA_MODE_ADJ0, if ext_pa { 0x0000_ec00 } else { 0xf400_0200 })?;
        io.wr(RF_PA_MODE_ADJ1, if ext_pa { 0x0000_ec00 } else { 0xfa00_0200 })?;
        [0x0100_55ff, 0x0055_0055]
    };
    io.wr(BB_PA_MODE_CFG0, pa_mode[0])?;
    io.wr(BB_PA_MODE_CFG1, pa_mode[1])?;
    io.wr(RF_PA_MODE_CFG0, pa_mode[0])?;
    io.wr(RF_PA_MODE_CFG1, pa_mode[1])?;
    let (c0, c1, alc4) = match (ext_pa, band_5g) {
        (true, false) => (0x3c3c_023c, 0x3c3c_023c, 0x1818),
        (true, true) => (0x363c_023c, 0x363c_023c, 0x1818),
        (false, false) => (0x0f3c_3c3c, 0x0f3c_3c3c, 0x0606),
        (false, true) => (0x383c_023c, 0x2428_2e28, 0),
    };
    io.wr(TX0_RF_GAIN_CORR, c0)?;
    io.wr(TX1_RF_GAIN_CORR, c1)?;
    io.wr(TX_ALC_CFG_4, alc4)
}

/// `mt76x2_configure_tx_delay`.
fn configure_tx_delay<I: UsbIo + ?Sized>(io: &mut I, ext_pa: bool, bw: u8) -> Result<()> {
    let (cfg0, cfg1) = match (ext_pa, bw != 0) {
        (true, true) => (0x000b_0c01, 0x0001_1414),
        (true, false) => (0x0010_1101, 0x0001_1414),
        (false, true) => (0x000b_0b01, 0x0002_1414),
        (false, false) => (0x0010_1001, 0x0002_1414),
    };
    io.wr(TX_SW_CFG0, cfg0)?;
    io.wr(TX_SW_CFG1, cfg1)?;
    io.rmw_field(XIFS_TIME_CFG, XIFS_TIME_CFG_OFDM_SIFS, 15)?;
    Ok(())
}

/// `mt76x02_phy_set_band` + `mt76x02_phy_set_bw`.
fn set_band_bw<I: UsbIo + ?Sized>(io: &mut I, t: &Tuning) -> Result<()> {
    if t.is_5ghz() {
        io.rmw(TX_BAND_CFG, TX_BAND_CFG_2G, TX_BAND_CFG_5G)?;
    } else {
        io.rmw(TX_BAND_CFG, TX_BAND_CFG_5G, TX_BAND_CFG_2G)?;
    }
    io.rmw_field(TX_BAND_CFG, TX_BAND_CFG_UPPER_40M, u32::from(t.ctrl & 1))?;
    let (core, agc) = match t.width {
        ChannelWidth::Bw80 => (3, 7),
        ChannelWidth::Bw40 => (2, 3),
        ChannelWidth::Bw20 => (0, 1),
    };
    io.rmw_field(bbp(BBP_CORE, 1), 0x3 << 3, core)?;
    io.rmw_field(bbp(BBP_AGC, 0), 0x7 << 12, agc)?;
    io.rmw_field(bbp(BBP_AGC, 0), 0x3 << 8, u32::from(t.ctrl))?;
    io.rmw_field(bbp(BBP_TXBE, 0), 0x3, u32::from(t.ctrl))?;
    Ok(())
}

/// `mt76x2u_phy_set_channel` (MAC 정지/재개 포함). 반환값은 새 채널의 RSSI 보정 값.
pub fn set_channel<I: UsbIo + ?Sized>(
    io: &mut I,
    mcu: &mut Mcu,
    ee: &Eeprom,
    cal: &mut Calibration,
    t: &Tuning,
) -> Result<RxGain> {
    let band_5g = t.is_5ghz();
    let key = (t.primary, t.bw);
    let needs_calibration = cal.always || !cal.done.contains(&key);
    mac::mac_stop(io)?;

    let gain = ee.rx_gain(t.primary);
    set_txpower_regs(io, ee, band_5g)?;
    configure_tx_delay(io, ee.ext_pa(band_5g), t.bw)?;
    let ([p0, p1], rate_power) = ee.channel_power(t.primary, t.width);
    io.rmw(TX_ALC_CFG_0, TX_ALC_CFG_0_CH_INIT_0 | TX_ALC_CFG_0_CH_INIT_1, u32::from(p0) | (u32::from(p1) << 8))?;
    let regs = [TX_PWR_CFG_0, TX_PWR_CFG_1, TX_PWR_CFG_2, TX_PWR_CFG_3, TX_PWR_CFG_4, TX_PWR_CFG_7, TX_PWR_CFG_8, TX_PWR_CFG_9];
    for (reg, word) in regs.into_iter().zip(rate_power) {
        io.wr(reg, word)?;
    }
    set_band_bw(io, t)?;
    io.rmw(EXT_CCA_CFG, EXT_CCA_CFG_CCA_ALL, t.ext_cca())?;

    let msg = ChannelMsg { center: t.center, scan: false, bw: t.bw, bw_index: t.bw_index, chainmask: cal.chainmask };
    mcu.set_channel(io, &msg)?;
    mcu.init_gain(io, t.center, gain.mcu_gain, true)?;
    if cal.rev >= REV_E3 {
        io.set(bbp(BBP_RXO, 13), 1 << 10)?; // LDPC RX
    }
    if !cal.init_done && ee.bt_rcal_valid() {
        mcu.calibrate(io, Cal::R, 0)?;
    }
    mcu.calibrate(io, Cal::RxDcoc, u32::from(t.center))?;
    if !cal.init_done {
        mcu.calibrate(io, Cal::Rc, 0)?;
        cal.init_done = true;
    }
    io.wr(bbp(BBP_AGC, 61), 0xff64_a4e2)?;
    io.wr(bbp(BBP_AGC, 7), 0x0808_1010)?;
    io.wr(bbp(BBP_AGC, 11), 0x0000_0404)?;
    io.wr(bbp(BBP_AGC, 2), 0x0000_7070)?;
    // mt76x02_edcca_init with the default (non-ED-monitor) channel configuration.
    io.wr(TXOP_CTRL_CFG, 0x0410_1b3f & !TXOP_ED_CCA_EN)?;
    io.set(bbp(BBP_TXO, 4), 1 << 25)?;
    io.set(bbp(BBP_RXO, 13), 1 << 8)?;

    if needs_calibration {
        // mt76x2u_phy_channel_calibrate (MAC already stopped)
        if band_5g {
            mcu.calibrate(io, Cal::Lc, 0)?;
        }
        let b = u32::from(band_5g);
        mcu.calibrate(io, Cal::TxLoft, b)?;
        mcu.calibrate(io, Cal::TxIq, b)?;
        mcu.calibrate(io, Cal::RxIqcFi, b)?;
        mcu.calibrate(io, Cal::TempSensor, 0)?;
        mcu.calibrate(io, Cal::TxShaping, 0)?;
        if !cal.done.contains(&key) {
            cal.done.push(key);
        }
    }
    // INIT_GAIN above reloads the channel defaults even when the slow calibrations are cached.
    for (chain, offset) in ee.high_gain(t.primary).into_iter().enumerate() {
        if offset == 0 {
            continue;
        }
        for (reg, mask, delta) in [(4, 0x003f_0000u32, -offset / 2), (8, 0x0000_7f00, offset)] {
            let addr = bbp(BBP_AGC, reg + chain as u32);
            let value = io.rr(addr)?;
            let shift = mask.trailing_zeros();
            let gain = ((value & mask) >> shift).wrapping_add_signed(i32::from(delta));
            io.wr(addr, (value & !mask) | ((gain << shift) & mask))?;
        }
    }
    // Channel cycle counters are read-and-clear.
    io.rr(CH_IDLE)?;
    io.rr(CH_BUSY)?;
    io.set(TX_PIN_CFG, TX_PIN_RF_ENABLE)?;
    io.wr(MAC_SYS_CTRL, MAC_SYS_CTRL_ENABLE_TX | MAC_SYS_CTRL_ENABLE_RX)?;
    Ok(gain)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::eeprom::tests::test_eeprom;
    use crate::io::mock::MockUsb;
    use crate::mcu::{CMD_CALIBRATION_OP, CMD_SWITCH_CHANNEL_OP};
    use ChannelWidth::*;

    #[test]
    fn tune_preserves_mac_ack_timeout() {
        let mut io = MockUsb::new();
        mac::mac_reset(&mut io, 0x7612).unwrap();
        assert_eq!(io.get(TX_TIMEOUT_CFG), 0x000a_2290);
        tune(&mut io, &mut Calibration::new(0x44, 0x0202, false), 149, Bw80);
        assert_eq!((io.get(XIFS_TIME_CFG) >> 8) & 0xff, 15);
        assert_eq!(io.get(BKOFF_SLOT_CFG) & 0xff, 9);
        assert_eq!(io.get(TX_TIMEOUT_CFG), 0x000a_2290);
    }

    #[test]
    fn tuning_centers_and_primary_positions() {
        for (ch, w, center, bw, idx, ctrl) in [
            (6, Bw20, 6, 0, 0, 0),
            (1, Bw40, 3, 1, 1, 0),
            (7, Bw40, 9, 1, 1, 0),
            (11, Bw40, 9, 1, 3, 1),
            (13, Bw40, 11, 1, 3, 1),
            (36, Bw40, 38, 1, 1, 0),
            (40, Bw40, 38, 1, 3, 1),
            (144, Bw40, 142, 1, 3, 1),
            (157, Bw40, 159, 1, 1, 0),
            (36, Bw80, 42, 2, 0, 0),
            (44, Bw80, 42, 2, 2, 2),
            (48, Bw80, 42, 2, 3, 3),
            (100, Bw80, 106, 2, 0, 0),
            (149, Bw80, 155, 2, 0, 0),
            (161, Bw80, 155, 2, 3, 3),
            (165, Bw20, 165, 0, 0, 0),
        ] {
            let t = Tuning::new(ch, w).unwrap();
            assert_eq!((t.center, t.bw, t.bw_index, t.ctrl), (center, bw, idx, ctrl), "{ch} {w:?}");
        }
        for (ch, w) in [(6, Bw80), (14, Bw40), (165, Bw40), (38, Bw20), (0, Bw20), (181, Bw20)] {
            assert!(matches!(Tuning::new(ch, w), Err(DriverError::InvalidChannel(c, x)) if (c, x) == (ch, w)));
        }
    }

    #[test]
    fn ext_cca_mapping_matches_mt76() {
        let cca = |ch, w| Tuning::new(ch, w).unwrap().ext_cca();
        assert_eq!(cca(6, Bw20), 0x1e4);
        assert_eq!(cca(40, Bw40), 0x2e1);
        assert_eq!(cca(44, Bw80), 0x41e);
        assert_eq!(cca(48, Bw80), 0x81b);
    }

    fn tune(io: &mut MockUsb, cal: &mut Calibration, ch: u8, w: ChannelWidth) -> RxGain {
        let ee = Eeprom::from_bytes(&test_eeprom());
        set_channel(io, &mut Mcu::default(), &ee, cal, &Tuning::new(ch, w).unwrap()).unwrap()
    }

    #[test]
    fn applies_primary_channel_eeprom_trim_to_each_chain() {
        let mut bytes = test_eeprom();
        bytes[0xff] = 0x3d; // UNII-3: chain 0 +5, chain 1 -3
        let ee = Eeprom::from_bytes(&bytes);
        assert_eq!(ee.high_gain(36), [0, 0]);
        let mut io = MockUsb::new();
        for reg in [4, 5, 8, 9] {
            io.put(bbp(BBP_AGC, reg), 0xa510_1001);
        }
        let t = Tuning::new(149, Bw80).unwrap();
        set_channel(&mut io, &mut Mcu::default(), &ee, &mut Calibration::new(0x44, 0x0202, false), &t).unwrap();
        for (reg, expected) in [(4, 0xa50e_1001), (5, 0xa511_1001), (8, 0xa510_1501), (9, 0xa510_0d01)] {
            assert_eq!(io.get(bbp(BBP_AGC, reg)), expected);
        }
    }

    #[test]
    fn retune_replaces_reset_power_with_board_rate_and_bandwidth_offsets() {
        let mut bytes = test_eeprom();
        bytes[0x62 + 5 * 5 + 2] = 32;
        bytes[0x80 + 5 * 5 + 2] = 28;
        bytes[0x52] = 0x82; // BW80 -2
        bytes[0xb4] = 0xc4; // 5 GHz OFDM 24/36 +4
        bytes[0xa9] = 0x83; // HT MCS6/7 -3
        let ee = Eeprom::from_bytes(&bytes);
        let mut io = MockUsb::new();
        let mut cal = Calibration::new(0x44, 0x0202, false);
        mac::mac_reset(&mut io, 0x7612).unwrap();
        let mut mcu = Mcu::default();
        set_channel(&mut io, &mut mcu, &ee, &mut cal, &Tuning::new(149, Bw80).unwrap()).unwrap();
        assert_eq!(io.get(TX_ALC_CFG_0) & 0x3f3f, 0x171b);
        assert_eq!(io.get(TX_PWR_CFG_1), 0x0303_0307);
        assert_eq!(io.get(TX_PWR_CFG_2), 0x0303_0003);
        assert_eq!(io.get(TX_PWR_CFG_7), 0x0300_0303);
        set_channel(&mut io, &mut mcu, &ee, &mut cal, &Tuning::new(6, Bw20).unwrap()).unwrap();
        assert_eq!(io.get(TX_PWR_CFG_1), 0x0303_0303);
    }

    #[test]
    fn programs_band_bandwidth_and_mcu() {
        let mut io = MockUsb::new();
        let mut cal = Calibration::new(0x44, 0x0202, false);
        let gain = tune(&mut io, &mut cal, 44, Bw80);
        assert_eq!(gain.lna_gain, 10);
        let band = io.get(TX_BAND_CFG);
        assert_eq!(band & 7, TX_BAND_CFG_5G);
        assert_eq!((io.get(bbp(BBP_CORE, 1)) >> 3) & 3, 3);
        assert_eq!(io.get(bbp(BBP_AGC, 0)) & 0x7300, (7 << 12) | (2 << 8));
        assert_eq!(io.get(bbp(BBP_TXBE, 0)) & 3, 2);
        assert_eq!(io.get(MAC_SYS_CTRL), 0xc);
        assert_eq!(io.get(TX_PIN_CFG) & TX_PIN_RF_ENABLE, TX_PIN_RF_ENABLE);
        assert_eq!(io.get(TXOP_CTRL_CFG) & TXOP_ED_CCA_EN, 0);
        let cmds = io.mcu_cmds();
        let sw: Vec<_> = cmds.iter().filter(|c| c.0 == CMD_SWITCH_CHANNEL_OP).map(|c| c.2.clone()).collect();
        assert_eq!(sw, [vec![42, 0, 2, 0, 2, 2, 0, 0], vec![42, 0, 2, 0, 2, 2, 0xe2, 0]]);
        let cals: Vec<_> = cmds.iter().filter(|c| c.0 == CMD_CALIBRATION_OP).map(|c| c.2[0]).collect();
        assert_eq!(cals, [3, 4, 6, 7, 8, 12, 2, 15]);

        // A revisit reuses calibration but remains an operating channel for TX.
        let mut io = MockUsb::new();
        tune(&mut io, &mut cal, 11, Bw40);
        assert_eq!(io.get(TX_BAND_CFG) & 7, TX_BAND_CFG_2G | TX_BAND_CFG_UPPER_40M);
        assert_eq!((io.get(bbp(BBP_CORE, 1)) >> 3) & 3, 2);
        let mut io = MockUsb::new();
        tune(&mut io, &mut cal, 11, Bw40);
        let cmds = io.mcu_cmds();
        assert_eq!(cmds.iter().find(|c| c.0 == CMD_SWITCH_CHANNEL_OP).unwrap().2[1], 0);
        let cals: Vec<_> = cmds.iter().filter(|c| c.0 == CMD_CALIBRATION_OP).map(|c| c.2[0]).collect();
        assert_eq!(cals, [3]);
    }
}
