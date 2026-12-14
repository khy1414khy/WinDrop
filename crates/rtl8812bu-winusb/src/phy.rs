//! RTL8822B 2T2R initialization and tuning from rtw88 rtw8822b.c and phy.c.

use radio_phy::ChannelWidth::{self, Bw20, Bw40, Bw80};

use crate::efuse::Efuse;
use crate::error::{DriverError, Result};
use crate::io::RegIo;
use crate::mac;
use crate::regs::*;
use crate::tables::{Block, DrvCond, Rtw8822bTables, resolve};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(usize)]
pub enum RfPath {
    A,
    B,
}

const PATHS: [RfPath; 2] = [RfPath::A, RfPath::B];
const BOTH_PATHS: u32 = 0x33;
const REG_RFE_PINMUX: u16 = 0x1990;
const REG_AFE_CTRL2: u16 = 0x0028;
const REG_BF_GROUPING: u16 = 0x1C94;
const CUT_B: u8 = 1;

pub fn read_rf(io: &mut impl RegIo, path: RfPath, addr: u8, mask: u32) -> Result<u32> {
    let mask = mask & RFREG_MASK;
    if mask == 0 {
        return Err(DriverError::Unsupported("empty RF register mask".into()));
    }
    let raw = io.read32(RF_BASE_ADDR[path as usize] + u16::from(addr) * 4)?;
    if raw == u32::MAX {
        return Err(DriverError::Transfer(format!(
            "RF path {path:?} unavailable at register 0x{addr:02X}"
        )));
    }
    Ok((raw & mask) >> mask.trailing_zeros())
}

pub fn write_rf(
    io: &mut impl RegIo,
    path: RfPath,
    addr: u8,
    mask: u32,
    value: u32,
) -> Result<()> {
    let mask = mask & RFREG_MASK;
    if mask == 0 {
        return Err(DriverError::Unsupported("empty RF register mask".into()));
    }
    let data = if mask == RFREG_MASK {
        value & RFREG_MASK
    } else {
        let old = read_rf(io, path, addr, RFREG_MASK)?;
        (old & !mask) | ((value << mask.trailing_zeros()) & mask)
    };
    io.write32(RF_SIPI_ADDR[path as usize], (u32::from(addr) << 20) | data)?;
    io.delay_us(13);
    Ok(())
}

pub fn apply_bb_table(io: &mut impl RegIo, blocks: &[Block], cond: &DrvCond) -> Result<()> {
    for (addr, data) in resolve(blocks, cond) {
        let delay = match addr {
            0xFE => 50_000,
            0xFD => 5_000,
            0xFC => 1_000,
            0xFB => 50,
            0xFA => 5,
            0xF9 => 1,
            _ => {
                io.write32(addr as u16, data)?;
                continue;
            }
        };
        io.delay_us(delay);
    }
    Ok(())
}

pub fn apply_agc_table(io: &mut impl RegIo, blocks: &[Block], cond: &DrvCond) -> Result<()> {
    for (addr, data) in resolve(blocks, cond) {
        io.write32(addr as u16, data)?;
    }
    Ok(())
}

pub fn apply_rf_table(
    io: &mut impl RegIo,
    path: RfPath,
    blocks: &[Block],
    cond: &DrvCond,
) -> Result<()> {
    for (addr, data) in resolve(blocks, cond) {
        match addr {
            0xFFE => io.delay_us(50_000),
            0xFE => io.delay_us(100),
            _ => {
                write_rf(io, path, addr as u8, RFREG_MASK, data)?;
                io.delay_us(1);
            }
        }
    }
    Ok(())
}

fn set_rx_path(io: &mut impl RegIo) -> Result<()> {
    io.write32_clr(REG_RXDESC, bit(22) | bit(18))?;
    io.write32_mask(REG_ADCINI, 0x0F00_0000, 0)?;
    io.write32_mask(REG_RXPSEL, 0xFF, BOTH_PATHS)?;
    io.write32_set(REG_ANTWT, bit(16))?;
    io.write32_set(REG_HTSTFWT, bit(28))?;
    io.write32_set(REG_MRC, bit(23))
}

fn set_tx_path(io: &mut impl RegIo) -> Result<()> {
    io.write32s_mask(REG_AGCTR_A, 0xFFFF, 0x3231)?;
    io.write32_mask(REG_CDDTXP, 0xFFFC_0000, (0x001 << 2) | 3)?;
    io.write32_mask(REG_TXPSEL, bit(29) | bit(28) | bit(30), 0x5)?;
    io.write32_mask(REG_ADCINI, 0xF000_0000, 0x8)?;
    io.write32_mask(REG_TXPSEL1, 0xFFF0, 0x43)?;
    io.write32_mask(REG_TXPSEL, 0xFF, BOTH_PATHS)
}

fn configure_rf_mode_table(io: &mut impl RegIo) -> Result<()> {
    let path = RfPath::A;
    for _ in 0..100 {
        write_rf(io, path, RF_LUTWE, RFREG_MASK, 0x80000)?;
        write_rf(io, path, RF_LUTWA, RFREG_MASK, 0x00001)?;
        io.delay_us(2);
        if read_rf(io, path, RF_LUTWA, RFREG_MASK)? == 1 {
            write_rf(io, path, RF_LUTWD1, RFREG_MASK, 0x00034)?;
            write_rf(io, path, RF_LUTWD0, RFREG_MASK, 0x4080C)?;
            write_rf(io, path, RF_LUTWE, RFREG_MASK, 0)?;
            return write_rf(io, path, RF_LUTWE, RFREG_MASK, 0);
        }
    }
    write_rf(io, path, RF_LUTWE, RFREG_MASK, 0)?;
    Err(DriverError::Timeout("RF mode table write".into()))
}

pub fn init_bb_rf(io: &mut impl RegIo, tables: &Rtw8822bTables, cond: &DrvCond, efuse: &Efuse) -> Result<()> {
    let board = DrvCond { rfe: crate::efuse::board_rfe(cond.rfe), ..*cond };
    let cond = &board;
    if tables.agc.is_empty() || tables.rf_b.is_empty() {
        return Err(DriverError::Tables("missing AGC or RF path B table".into()));
    }

    io.write8_set(REG_SYS_FUNC_EN, BIT_FEN_BB_RSTB | BIT_FEN_BB_GLB_RST)?;
    io.write8_set(REG_RF_CTRL, BIT_RF_EN | BIT_RF_RSTB | BIT_RF_SDM_RSTB)?;
    io.write32_set(REG_WLRF1, BIT_WLRF1_BBRF_EN)?;
    io.write32_clr(REG_RXPSEL, BIT_RX_PSEL_RST)?;

    apply_bb_table(io, &tables.bb, cond)?;
    apply_agc_table(io, &tables.agc, cond)?;
    apply_rf_table(io, RfPath::A, &tables.rf_a, cond)?;
    apply_rf_table(io, RfPath::B, &tables.rf_b, cond)?;

    let crystal_cap = u32::from(efuse.crystal_cap & 0x3F);
    io.write32_mask(REG_AFE_CTRL1, 0x7E00_0000, crystal_cap)?;
    io.write32_mask(REG_AFE_CTRL2, 0x7E, crystal_cap)?;
    io.write32_set(REG_RXPSEL, BIT_RX_PSEL_RST)?;
    set_tx_path(io)?;
    set_rx_path(io)?;
    configure_rf_mode_table(io)?;

    io.write32_set(REG_PAD_CTRL1, BIT_PAPE_WLBT_SEL | BIT_LNAON_WLBT_SEL)?;
    io.write32_clr(REG_LED_CFG, BIT_PAPE_SEL_EN | BIT_LNAON_SEL_EN)?;
    io.write32_set(REG_GPIO_MUXCFG, BIT_WLRFE_4_5_EN)?;
    io.write32_mask(REG_RFE_PINMUX, 0x3F, 0x30)?;
    io.write32_set(REG_RFE_PINMUX, bit(11) | bit(10))?;
    io.write32_set(REG_RFE_CTRL_E, bit(11) | bit(10) | 0x3F)?;
    io.write32(REG_BF_GROUPING, 0xAFFF_AFFF)?;
    Ok(())
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct Tuning {
    primary: u8,
    center: u8,
    width: ChannelWidth,
    primary_idx: u8,
}

impl Tuning {
    pub(crate) fn new(channel: u8, width: ChannelWidth) -> Result<Self> {
        // rtw88 RTW_SC_20_* codes, ordered from lowest to highest frequency.
        const SC_40: [u8; 2] = [2, 1];
        const SC_80: [u8; 4] = [4, 2, 1, 3];

        let invalid = DriverError::InvalidChannel(channel, width);
        let (center, primary_idx) = match channel {
            1..=14 => match width {
                Bw20 => (channel, 0),
                Bw40 if channel <= 7 => (channel + 2, SC_40[0]),
                Bw40 if channel <= 13 => (channel - 2, SC_40[1]),
                _ => return Err(invalid),
            },
            _ => {
                let (first, last) = match channel {
                    36..=64 => (36, 64),
                    100..=144 => (100, 144),
                    149..=165 => (149, 165),
                    _ => return Err(invalid),
                };
                if !(channel - first).is_multiple_of(4) {
                    return Err(invalid);
                }
                match width {
                    Bw20 => (channel, 0),
                    Bw40 if channel < 165 => {
                        let primary = usize::from((channel - first) / 4 % 2);
                        let lower = channel - primary as u8 * 4;
                        (lower + 2, SC_40[primary])
                    }
                    Bw80 if channel < 165 => {
                        let primary = usize::from((channel - first) / 4 % 4);
                        let lower = channel - primary as u8 * 4;
                        if lower + 12 > last {
                            return Err(invalid);
                        }
                        (lower + 6, SC_80[primary])
                    }
                    _ => return Err(invalid),
                }
            }
        };
        Ok(Self { primary: channel, center, width, primary_idx })
    }
}

/// Tune a primary channel using the default (RFE 5) board settings.
pub fn set_channel_width(io: &mut impl RegIo, channel: u8, width: ChannelWidth) -> Result<()> {
    tune(io, Tuning::new(channel, width)?, 0, &Efuse::blank())
}

pub(crate) fn tune(io: &mut impl RegIo, tuning: Tuning, cut: u8, efuse: &Efuse) -> Result<()> {
    let rfe = efuse.rfe_option;
    let Tuning { center, width, primary_idx, .. } = tuning;
    let bw = match width {
        Bw20 => 0,
        Bw40 => 1,
        Bw80 => 2,
    };
    set_channel_bb(io, tuning, bw, rfe)?;
    mac::set_channel_mac(io, center, bw, primary_idx)?;
    set_channel_rf(io, center, width)?;
    set_rx_dfir(io, width)?;
    toggle_igi(io)?;
    set_channel_cca(io, center, width, cut, rfe)?;
    set_channel_rfe(io, center, rfe)?;
    crate::power::program(io, efuse, tuning.primary, center, width)
}

fn set_channel_bb(io: &mut impl RegIo, tuning: Tuning, bw: u8, rfe: u8) -> Result<()> {
    let Tuning { center, width, primary_idx, .. } = tuning;
    let is_2g = center <= 14;
    io.write32_mask(REG_ENTXCCK, bit(18), u32::from(!is_2g))?;
    io.write8_mask(REG_CCK_CHECK, BIT_CHECK_CCK_EN, u8::from(!is_2g))?;
    io.write32_mask(REG_RXPSEL, bit(28), u32::from(is_2g))?;
    io.write32_mask(REG_RXCCAMSK, 0xFC00, if is_2g { 15 } else { 34 })?;

    let (agc, clock) = match center {
        1..=14 => (0, 0x96A),
        36..=48 => (1, 0x494),
        52..=64 => (1, 0x453),
        100..=116 => (2, 0x452),
        118..=144 => (2, 0x412),
        _ => (3, 0x412),
    };
    io.write32_mask(REG_ACGG2TBL, 0x1F, agc)?;
    io.write32_mask(REG_CLKTRK, 0x1FFE_0000, clock)?;
    if is_2g {
        let (txsf2, txsf6) = if center == 14 { (0x0000_6577, 0) } else { (0x384F_6577, 0x1525) };
        io.write32(REG_TXSF2, txsf2)?;
        io.write32_mask(REG_TXSF6, 0xFFFF, txsf6)?;
    }
    io.write32_mask(REG_RFEINV, 0x300, if is_2g { 2 } else { 1 })?;

    let keep = match width {
        Bw20 => 0xFFCF_FC00,
        Bw40 => 0xFF3F_F300,
        Bw80 => 0xFCEF_CF00,
    };
    if width == Bw40 {
        io.write32_mask(REG_RXSB, bit(4), u32::from(primary_idx == 1))?;
    }
    let adc_clock = (io.read32(REG_ADCCLK)? & keep) | (u32::from(primary_idx) << 2) | u32::from(bw);
    io.write32(REG_ADCCLK, adc_clock)?;
    io.write32_set(REG_ADC160, bit(30))?;
    if width == Bw80 && matches!(rfe, 2 | 3) {
        io.write32_mask(REG_L1PKWT, 0xF000, 6)?;
        io.write32_set(REG_ADC40, bit(10))?;
    }
    Ok(())
}

fn set_channel_rf(io: &mut impl RegIo, center: u8, width: ChannelWidth) -> Result<()> {
    const LOW: [u8; 15] = [7, 6, 6, 5, 0, 0, 7, 0xFF, 6, 5, 0, 0, 7, 6, 6];
    const MID: [u8; 23] = [6, 5, 0, 0, 7, 6, 6, 0xFF, 0, 0, 7, 6, 6, 5, 0, 0xFF, 7, 6, 6, 5, 0, 0, 7];
    const HIGH: [u8; 15] = [5, 5, 0, 7, 7, 6, 5, 0xFF, 0, 7, 7, 6, 5, 5, 0];

    const BAND_MASK: u32 = bit(16) | bit(9) | bit(8);
    const BAND_5G: u32 = bit(16) | bit(8);
    const RFSI_MASK: u32 = bit(18) | bit(17);
    const BW_MASK: u32 = bit(11) | bit(10);

    let (band, malsel) = match center {
        1..=14 => (0, 0),
        36..=64 => (BAND_5G, LOW[usize::from((center - 36) / 2)]),
        100..=144 => (BAND_5G, MID[usize::from((center - 100) / 2)]),
        149..=165 => (BAND_5G, HIGH[usize::from((center - 149) / 2)]),
        _ => return Err(DriverError::InvalidChannel(center, width)),
    };
    let rfsi = match center {
        145.. => bit(18),
        80..=144 => bit(17),
        _ => 0,
    };
    let bw = match width {
        Bw20 => BW_MASK,
        Bw40 => bit(11),
        Bw80 => bit(10),
    };
    let path = RfPath::A;
    let old = read_rf(io, path, RF_CFGCH, RFREG_MASK)?;
    let value = (old & !(BAND_MASK | RFSI_MASK | BW_MASK | 0xFF)) | band | rfsi | bw | u32::from(center);

    write_rf(io, path, RF_MALSEL, bit(17) | bit(16) | bit(15), u32::from(malsel))?;
    write_rf(io, path, RF_LUTDBG, bit(18), u32::from(center == 144))?;
    for path in PATHS {
        write_rf(io, path, RF_CFGCH, RFREG_MASK, value)?;
    }
    write_rf(io, path, RF_XTALX2, bit(19), 0)?;
    write_rf(io, path, RF_XTALX2, bit(19), 1)
}

fn set_rx_dfir(io: &mut impl RegIo, width: ChannelWidth) -> Result<()> {
    let (bb, rx_fir, tx_fir) = match width {
        Bw20 => (2, 2, 1),
        Bw40 => (1, 0, 0),
        Bw80 => (2, 1, 0),
    };
    io.write32_mask(REG_ACBB0, bit(29) | bit(28), bb)?;
    io.write32_mask(REG_ACBBRXFIR, bit(29) | bit(28), rx_fir)?;
    io.write32s_mask(REG_TXDFIR, bit(31), tx_fir)
}

fn toggle_igi(io: &mut impl RegIo) -> Result<()> {
    let igi = io.read32_mask(REG_RXIGI_A, 0x7F)?;
    for reg in [REG_RXIGI_A, REG_RXIGI_B] {
        io.write32_mask(reg, 0x7F, igi.wrapping_sub(2))?;
        io.write32_mask(reg, 0x7F, igi)?;
    }
    io.write32_mask(REG_RXPSEL, 0xFF, 0)?;
    io.write32_mask(REG_RXPSEL, 0xFF, BOTH_PATHS)
}

fn set_channel_cca(io: &mut impl RegIo, center: u8, width: ChannelWidth, cut: u8, rfe: u8) -> Result<()> {
    let is_2g = center <= 14;
    let (cca, mut threshold, second) = match (rfe, is_2g) {
        (2, true) => (0x75C9_7010, 0x79A0_EAAC, 0x8774_6341),
        (2, false) => (0x75B7_6010, 0x79A0_EAAA, 0x8776_6431),
        (_, true) => (0x75DA_8010, 0x97A0_EAAC, 0x8666_6341),
        (_, false) => (0x75DA_8010, 0x79A0_EAAA, 0x8666_6361),
    };
    let external_fem = rfe == 2 && !is_2g;
    if !external_fem && ((cut == CUT_B && width == Bw40) || (rfe == 5 && !is_2g)) {
        threshold = 0x79A0_EA28;
    }
    io.write32(REG_CCASEL, cca)?;
    io.write32(REG_PDMFTH, threshold)?;
    io.write32(REG_CCA2ND, second)?;
    if external_fem && cut != CUT_B {
        io.write32(REG_L1WT, 0x9194_B2B9)?;
    }
    if width == Bw20 && matches!(center, 52..=64 | 100..=144) {
        io.write32_mask(REG_CCA2ND, 0xF0, 4)?;
    }
    Ok(())
}

fn set_channel_rfe(io: &mut impl RegIo, center: u8, rfe: u8) -> Result<()> {
    let is_2g = center <= 14;
    let (source, source_high, trsw) = match (rfe, is_2g) {
        (2, true) => (0x705770, 0x57, 0xA501),
        (2, false) => (0x177517, 0x75, 0xA501),
        (_, true) => (0x745774, 0x57, 0xA501),
        (_, false) => (0x477547, 0x75, 0xA5A5),
    };
    io.write32s_mask(REG_RFESEL0, 0xFF_FFFF, source)?;
    io.write32s_mask(REG_RFESEL8, 0xFF00, source_high)?;
    if rfe == 2 {
        io.write32s_mask(REG_RFECTL, bit(if is_2g { 4 } else { 5 }), 0)?;
    }
    io.write32s_mask(REG_RFEINV, bit(11) | bit(10) | 0x3F, 0)?;
    io.write32s_mask(REG_TRSW, 0xFFFF, trsw)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::io::mock::{MockDevice, put32};

    pub(crate) fn mirror_rf(io: &mut std::collections::HashMap<u16, u8>, addr: u16, data: &[u8]) {
        if let Some(path) = RF_SIPI_ADDR.iter().position(|&a| a == addr) {
            let word = u32::from_le_bytes(data.try_into().unwrap());
            let reg = ((word >> 20) & 0xFF) as u16;
            put32(io, RF_BASE_ADDR[path] + reg * 4, word & RFREG_MASK);
        }
    }

    fn mock_rf() -> MockDevice {
        let mut io = MockDevice::new();
        io.hook = Some(Box::new(mirror_rf));
        io
    }

    #[test]
    fn rf_reads_and_masked_sipi_writes() {
        let mut io = mock_rf();
        io.set32(RF_BASE_ADDR[1] + 4 * 0x18, 0xA0050);
        assert_eq!(read_rf(&mut io, RfPath::B, 0x18, 0xF0).unwrap(), 5);
        write_rf(&mut io, RfPath::B, 0x18, 0xF0, 0x1F).unwrap();
        assert_eq!(io.get32(RF_SIPI_ADDR[1]), 0x018A_00F0);
        assert_eq!(read_rf(&mut io, RfPath::B, 0x18, RFREG_MASK).unwrap(), 0xA00F0);
        assert_eq!(io.delayed_us, 13);
        assert!(write_rf(&mut io, RfPath::B, 0x18, 0, 0).is_err());
    }

    #[test]
    fn tunes_149_in_all_widths_on_both_paths() {
        let mut io = mock_rf();
        io.set32(RF_BASE_ADDR[0] + 4 * u16::from(RF_CFGCH), bit(19));
        for (width, rf18, subchannel, adc, fir, mac_bw) in [
            (Bw20, 0xD0D95, 0x00, 0x00, 2, 0),
            (Bw40, 0xD0997, 0x02, 0x09, 0, BIT_RFMOD_40M),
            (Bw80, 0xD059B, 0xA4, 0x12, 1, BIT_RFMOD_80M),
        ] {
            set_channel_width(&mut io, 149, width).unwrap();
            for base in RF_BASE_ADDR {
                assert_eq!(io.get32(base + 4 * u16::from(RF_CFGCH)), rf18);
            }
            assert_eq!(io.get8(REG_DATA_SC), subchannel);
            assert_eq!(io.get8(REG_ADCCLK), adc);
            assert_eq!((io.get32(REG_ACBBRXFIR) >> 28) & 3, fir);
            assert_eq!(io.get32(REG_WMAC_TRXPTCL_CTL) & BIT_RFMOD, mac_bw);
            assert_eq!(io.get8(REG_CCK_CHECK) & BIT_CHECK_CCK_EN, BIT_CHECK_CCK_EN);
            assert_eq!(io.get32(REG_TXAGC_A), 0);
            assert_eq!(io.get32(REG_TXAGC_A + 4), 0);
            assert_eq!(io.get32(REG_TXAGC_B + 0x3C), 0);
        }
    }

    #[test]
    fn retunes_each_primary_position_in_a_5ghz_block() {
        let mut io = mock_rf();
        for (channel, center40, sc40, sc80) in [
            (36, 38, 2, 0xA4),
            (40, 38, 1, 0xA2),
            (44, 46, 2, 0x91),
            (48, 46, 1, 0x93),
        ] {
            for (width, center, data_sc) in [(Bw40, center40, sc40), (Bw80, 42, sc80), (Bw20, channel, 0)] {
                set_channel_width(&mut io, channel, width).unwrap();
                for base in RF_BASE_ADDR {
                    assert_eq!(io.get8(base + 4 * u16::from(RF_CFGCH)), center);
                }
                assert_eq!(io.get8(REG_DATA_SC), data_sc);
                assert_eq!((io.get8(REG_ADCCLK) >> 2) & 0xF, data_sc & 0xF);
            }
        }
    }

    #[test]
    fn retune_pulses_each_rx_gain_before_resetting_both_rx_paths() {
        let mut io = mock_rf();
        io.set32(REG_RXIGI_A, 0x121);
        io.set32(REG_RXIGI_B, 0x220);
        toggle_igi(&mut io).unwrap();
        let writes: Vec<_> = io.writes.iter().map(|(reg, value)| {
            (*reg, u32::from_le_bytes(value.as_slice().try_into().unwrap()))
        }).collect();
        assert_eq!(writes, [
            (REG_RXIGI_A, 0x11F), (REG_RXIGI_A, 0x121),
            (REG_RXIGI_B, 0x21F), (REG_RXIGI_B, 0x221),
            (REG_RXPSEL, 0), (REG_RXPSEL, BOTH_PATHS),
        ]);
    }

    #[test]
    fn switches_from_5ghz_to_channel_6_and_applies_cck_filter() {
        let mut io = mock_rf();
        set_channel_width(&mut io, 44, Bw80).unwrap();
        assert_eq!(io.get8(REG_DATA_SC), 0x91);
        assert_eq!(io.get32(RF_BASE_ADDR[0] + 4 * u16::from(RF_CFGCH)), 0x1052A);

        set_channel_width(&mut io, 6, Bw20).unwrap();
        for base in RF_BASE_ADDR {
            assert_eq!(io.get32(base + 4 * u16::from(RF_CFGCH)), 0xC06);
        }
        assert_eq!(io.get8(REG_CCK_CHECK) & BIT_CHECK_CCK_EN, 0);
        assert_eq!(io.get32(REG_ENTXCCK) & bit(18), 0);
        assert_eq!(io.get32(REG_RXPSEL) & (bit(28) | 0xFF), bit(28) | BOTH_PATHS);
        assert_eq!(io.get32(REG_TXSF2), 0x384F_6577);
        assert_eq!(io.get32(REG_TXAGC_A), 0);
        assert_eq!(io.get32(REG_TXAGC_B + 4), 0);

        set_channel_width(&mut io, 6, Bw40).unwrap();
        assert_eq!(io.get32(RF_BASE_ADDR[0] + 4 * u16::from(RF_CFGCH)), 0x808);
        assert_eq!(io.get8(REG_DATA_SC), 2);

        set_channel_width(&mut io, 14, Bw20).unwrap();
        assert_eq!(io.get32(REG_TXSF2), 0x6577);
        assert_eq!(io.get16(REG_TXSF6), 0);
    }

    #[test]
    fn rejects_invalid_primary_channels_and_widths_without_writes() {
        let mut io = mock_rf();
        for (channel, width) in [(0, Bw20), (6, Bw80), (14, Bw40), (38, Bw20), (68, Bw20), (165, Bw80)] {
            assert!(matches!(set_channel_width(&mut io, channel, width), Err(DriverError::InvalidChannel(_, _))));
        }
        assert!(io.writes.is_empty());
        set_channel_width(&mut io, 144, Bw20).unwrap();
        assert_eq!(io.get32(RF_BASE_ADDR[0] + 4 * u16::from(RF_LUTDBG)) & bit(18), bit(18));
        set_channel_width(&mut io, 165, Bw20).unwrap();
        assert_eq!(io.get32(RF_BASE_ADDR[0] + 4 * u16::from(RF_LUTDBG)) & bit(18), 0);
    }
}
