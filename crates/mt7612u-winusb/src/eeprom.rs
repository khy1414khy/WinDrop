//! EEPROM (`mt76x2u_init_eeprom`: `MT_VEND_READ_EEPROM` 로 512바이트) 과 RX 이득/TX 전력 값
//! (`mt76x02_eeprom.c`, `mt76x2/eeprom.c`).

use crate::error::Result;
use crate::io::{Mt76Io, UsbIo};
use crate::regs::eeprom;

pub const EEPROM_SIZE: usize = 512;
pub const EE_CHIP_ID: usize = 0x000;
pub const EE_MAC_ADDR: usize = 0x004;
pub const EE_NIC_CONF_0: usize = 0x034;
pub const EE_NIC_CONF_1: usize = 0x036;
const EE_XTAL_TRIM_1: usize = 0x03a;
const EE_NIC_CONF_2: usize = 0x042;
const EE_XTAL_TRIM_2: usize = 0x09e;
const EE_RF_2G_RX_HIGH_GAIN: usize = 0x0f8;
const EE_RF_5G_RX_HIGH_GAIN: usize = 0x0fa;
const EE_POWER_DELTA_BW40: usize = 0x050;
const EE_POWER_DELTA_BW80: usize = 0x052;
const EE_POWER_CCK: usize = 0x0a0;
const EE_POWER_OFDM_2G: usize = 0x0a2;
const EE_POWER_HT: usize = 0x0a6;
const EE_POWER_OFDM_5G: usize = 0x0b2;
const EE_POWER_VHT_5G: usize = 0x0bf;
pub const EE_LNA_GAIN: usize = 0x044;
pub const EE_RSSI_OFFSET_2G_0: usize = 0x046;
pub const EE_RSSI_OFFSET_2G_1: usize = 0x048;
pub const EE_RSSI_OFFSET_5G_0: usize = 0x04a;
pub const EE_RSSI_OFFSET_5G_1: usize = 0x04c;
pub const EE_TX_POWER_0_START_2G: usize = 0x056;
pub const EE_TX_POWER_1_START_2G: usize = 0x05c;
pub const EE_TX_POWER_0_START_5G: usize = 0x062;
pub const EE_TX_POWER_1_START_5G: usize = 0x080;
pub const EE_BT_RCAL_RESULT: usize = 0x138;
const NIC_CONF_0_PA_INT_2G: u16 = 1 << 8;
const NIC_CONF_0_PA_INT_5G: u16 = 1 << 9;
const NIC_CONF_1_LNA_EXT_2G: u16 = 1 << 2;
const NIC_CONF_1_LNA_EXT_5G: u16 = 1 << 3;
const NIC_CONF_1_TEMP_TX_ALC: u16 = 1 << 1;
const NIC_CONF_1_TX_ALC_EN: u16 = 1 << 13;
pub const EE_TX_POWER_EXT_PA_5G: usize = 0x054;
const DEFAULT_TARGET_POWER: u8 = 0x1e;

pub fn field_valid(v: u8) -> bool {
    v != 0 && v != 0xff
}

/// `mt76x02_sign_extend`: 부호 비트가 1 이면 양수.
pub fn sign_extend(val: u32, size: u32) -> i8 {
    let sign = val & (1 << (size - 1)) != 0;
    let v = (val & ((1 << (size - 1)) - 1)) as i8;
    if sign { v } else { -v }
}

/// `mt76x02_sign_extend_optional`: `BIT(size)` 가 enable 비트.
pub fn sign_extend_optional(val: u32, size: u32) -> i8 {
    if val & (1 << size) != 0 { sign_extend(val, size) } else { 0 }
}

/// `mt76x02_mac_get_rssi` 보정 값.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct RxGain {
    pub rssi_offset: [i8; 2],
    pub lna_gain: i8,
    /// `CMD_INIT_GAIN_OP` 에 보내는 2G/5G LNA 값 묶음.
    pub mcu_gain: u32,
}

impl RxGain {
    /// RXWI 원시 RSSI(체인별)를 dBm 으로 바꾸고 최댓값을 고른다. 값이 없으면 0.
    pub fn rssi_dbm(&self, raw: [i8; 2], nstreams: usize) -> i8 {
        let chain = |i: usize| i16::from(raw[i]) + i16::from(self.rssi_offset[i]) - i16::from(self.lna_gain);
        if raw[..nstreams.clamp(1, 2)].iter().all(|&r| r == 0) {
            return 0;
        }
        let best = (0..nstreams.clamp(1, 2)).filter(|&i| raw[i] != 0).map(chain).max().unwrap_or(0);
        best.clamp(-127, -1) as i8
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Eeprom {
    data: Vec<u8>,
}

impl Eeprom {
    pub fn read<I: UsbIo + ?Sized>(io: &mut I) -> Result<Self> {
        let mut data = Vec::with_capacity(EEPROM_SIZE);
        for off in (0..EEPROM_SIZE).step_by(4) {
            data.extend_from_slice(&io.rr(eeprom(off as u32))?.to_le_bytes());
        }
        Ok(Self { data })
    }

    pub fn from_bytes(bytes: &[u8]) -> Self {
        let mut data = bytes[..bytes.len().min(EEPROM_SIZE)].to_vec();
        data.resize(EEPROM_SIZE, 0xff);
        Self { data }
    }

    pub fn as_bytes(&self) -> &[u8] {
        &self.data
    }

    pub fn byte(&self, off: usize) -> u8 {
        self.data[off]
    }

    /// mt76x02_rate_power_val: enabled signed EEPROM offsets in half-dB units.
    fn power_offset(&self, off: usize) -> i16 {
        let raw = self.byte(off);
        if field_valid(raw) { i16::from(sign_extend_optional(u32::from(raw), 7)) } else { 0 }
    }

    pub(crate) fn channel_power(&self, channel: u8, width: radio_phy::ChannelWidth) -> ([u8; 2], [u32; 8]) {
        use radio_phy::ChannelWidth::*;
        let band_5g = channel > 14;
        let bandwidth_delta = match width {
            Bw20 => 0,
            Bw40 => self.power_offset(EE_POWER_DELTA_BW40 + usize::from(band_5g)),
            Bw80 => self.power_offset(EE_POWER_DELTA_BW80),
        };
        // Each entry covers a pair of adjacent rates, as in mt76x2_get_rate_power.
        let ofdm = if band_5g { EE_POWER_OFDM_5G } else { EE_POWER_OFDM_2G };
        let cck = [self.power_offset(EE_POWER_CCK), self.power_offset(EE_POWER_CCK + 1)];
        let ofdm: [i16; 4] = std::array::from_fn(|i| self.power_offset(ofdm + i));
        let ht: [i16; 8] = std::array::from_fn(|i| self.power_offset(EE_POWER_HT + i));
        let vht = if band_5g { self.power_offset(EE_POWER_VHT_5G) } else { 0 };
        let lowest = *cck.iter().chain(&ofdm).chain(&ht).min().unwrap();
        let mut base_delta = bandwidth_delta + lowest.min(vht);
        let targets = self.target_power(channel).map(i16::from);
        let low_chain = targets[0].min(targets[1]);
        // Move the common gain into ALC and keep the residuals in the rate fields.
        base_delta = base_delta.clamp(-low_chain, 0x2f - low_chain);
        let chains = targets.map(|target| (target + base_delta).clamp(0, 0x3f) as u8);
        let field = |rate: i16| ((rate + bandwidth_delta - base_delta).clamp(-32, 31) as u8) & 0x3f;
        let [c0, c2] = cck.map(field);
        let [o0, o2, o4, o6] = ofdm.map(field);
        let [h0, h2, h4, h6, h8, h10, h12, h14] = ht.map(field);
        let v = field(vht);
        let words = [
            [c0, c2, o0, o2], [o4, o6, h0, h2], [h4, h6, h8, h10], [h12, h14, h0, h2],
            [h4, h6, 0, 0], [o6, v, h6, v], [h14, 0, v, v], [h6, 0, v, v],
        ];
        (chains, words.map(u32::from_le_bytes))
    }

    pub fn u16_at(&self, off: usize) -> u16 {
        u16::from_le_bytes([self.data[off], self.data[off + 1]])
    }

    pub fn chip_id(&self) -> u16 {
        self.u16_at(EE_CHIP_ID)
    }

    pub fn mac_addr(&self) -> [u8; 6] {
        self.data[EE_MAC_ADDR..EE_MAC_ADDR + 6].try_into().unwrap()
    }

    pub fn has_valid_mac(&self) -> bool {
        let m = self.mac_addr();
        m[0] & 1 == 0 && m != [0; 6]
    }

    pub fn nic_conf0(&self) -> u16 {
        self.u16_at(EE_NIC_CONF_0)
    }

    pub fn nic_conf1(&self) -> u16 {
        self.u16_at(EE_NIC_CONF_1)
    }

    pub fn xtal_trim(&self) -> u8 {
        let offset = self.byte(EE_XTAL_TRIM_2);
        let trim = [self.byte(EE_XTAL_TRIM_2 + 1), self.byte(EE_XTAL_TRIM_1)]
            .into_iter().find(|&v| field_valid(v)).unwrap_or(0x14) & 0x7f;
        match offset {
            0xff => trim,
            0x80.. => trim.wrapping_sub(offset & 0x7f) & 0x7f,
            v => trim.wrapping_add(v) & 0x7f,
        }
    }

    pub fn xtal_option(&self) -> u16 {
        (self.u16_at(EE_NIC_CONF_2) >> 9) & 3
    }

    /// `mt76x02_ext_pa_enabled`.
    pub fn ext_pa(&self, band_5g: bool) -> bool {
        let bit = if band_5g { NIC_CONF_0_PA_INT_5G } else { NIC_CONF_0_PA_INT_2G };
        self.nic_conf0() & bit == 0
    }

    /// `mt76 chainmask` (`tx << 8 | rx` 체인 수). EEPROM 이 1T/1R 을 명시하지 않으면 2T2R.
    pub fn chainmask(&self) -> u16 {
        let conf = self.nic_conf0();
        let paths = |v: u16| if v == 1 { 1 } else { 2 };
        (paths((conf >> 4) & 0xf) << 8) | paths(conf & 0xf)
    }

    /// `mt76x2_has_ext_lna`.
    pub fn ext_lna(&self, band_5g: bool) -> bool {
        let bit = if band_5g { NIC_CONF_1_LNA_EXT_5G } else { NIC_CONF_1_LNA_EXT_2G };
        self.nic_conf1() & bit != 0
    }

    /// `mt76x2_temp_tx_alc_enabled`: open-loop temperature TX ALC (Linux only applies it on PCI).
    pub fn temp_tx_alc_enabled(&self) -> bool {
        self.u16_at(EE_TX_POWER_EXT_PA_5G) & (1 << 15) != 0 && self.nic_conf1() & NIC_CONF_1_TEMP_TX_ALC != 0
    }

    /// `mt76x2_tssi_enabled`: closed-loop TSSI TX power control.
    pub fn tssi_enabled(&self) -> bool {
        !self.temp_tx_alc_enabled() && self.nic_conf1() & NIC_CONF_1_TX_ALC_EN != 0
    }

    /// Per-chain (`tssi_slope`, `tssi_offset`) of the channel's power group
    /// (`mt76x2_get_power_info_{2g,5g}` `data[0]` / `data[1]`).
    pub fn tssi_params(&self, channel: u8) -> ([u8; 2], [u8; 2]) {
        let (starts, _) = Self::power_info_offsets(channel);
        (starts.map(|off| self.byte(off)), starts.map(|off| self.byte(off + 1)))
    }

    pub fn bt_rcal_valid(&self) -> bool {
        self.byte(EE_BT_RCAL_RESULT) != 0xff
    }

    /// Per-chain high-gain trim from the primary channel's EEPROM calibration group.
    pub(crate) fn high_gain(&self, channel: u8) -> [i8; 2] {
        let addr = match channel {
            ..=14 => EE_RF_2G_RX_HIGH_GAIN + 1,
            184..=196 => EE_RF_5G_RX_HIGH_GAIN,
            15..=48 => EE_RF_5G_RX_HIGH_GAIN + 1,
            49..=64 => EE_RF_5G_RX_HIGH_GAIN + 2,
            65..=114 => EE_RF_5G_RX_HIGH_GAIN + 3,
            115..=144 => EE_RF_5G_RX_HIGH_GAIN + 4,
            _ => EE_RF_5G_RX_HIGH_GAIN + 5,
        };
        let raw = self.byte(addr);
        if field_valid(raw) {
            [sign_extend(u32::from(raw), 4), sign_extend(u32::from(raw >> 4), 4)]
        } else {
            [0; 2]
        }
    }

    /// `mt76x2_read_rx_gain` + `mt76x02_get_rx_gain` + `mt76x02_get_lna_gain`.
    pub fn rx_gain(&self, channel: u8) -> RxGain {
        let band_5g = channel > 14;
        let lna_2g = self.byte(EE_LNA_GAIN);
        let mut lna_5g = [self.byte(EE_LNA_GAIN + 1), self.byte(EE_RSSI_OFFSET_2G_1 + 1), self.byte(EE_RSSI_OFFSET_5G_1 + 1)];
        for i in 1..3 {
            if !field_valid(lna_5g[i]) {
                lna_5g[i] = lna_5g[0];
            }
        }
        let mcu_gain = u32::from_le_bytes([lna_2g, lna_5g[0], lna_5g[1], lna_5g[2]]);
        let offsets = self.u16_at(if band_5g { EE_RSSI_OFFSET_5G_0 } else { EE_RSSI_OFFSET_2G_0 });
        let offset = |v: u8| if field_valid(v) { sign_extend_optional(u32::from(v), 7) } else { 0 };
        let conf1 = self.nic_conf1();
        let lna = match channel {
            _ if !band_5g => if conf1 & NIC_CONF_1_LNA_EXT_2G != 0 { 0 } else { lna_2g },
            _ if conf1 & NIC_CONF_1_LNA_EXT_5G != 0 => 0,
            ..=64 => lna_5g[0],
            65..=128 => lna_5g[1],
            _ => lna_5g[2],
        };
        let lna = if lna == 0xff { 0 } else { lna };
        RxGain {
            rssi_offset: [offset(offsets as u8), offset((offsets >> 8) as u8)],
            lna_gain: sign_extend(u32::from(lna), 8),
            mcu_gain,
        }
    }

    /// `mt76x2_get_power_info_{2g,5g}`: 체인별 `target_power + delta` (`MT_TX_ALC_CFG_0` 초기값).
    pub fn target_power(&self, channel: u8) -> [u8; 2] {
        let (starts, delta_idx) = Self::power_info_offsets(channel);
        starts.map(|off| {
            let target = self.byte(off + 2);
            if !field_valid(target) {
                return DEFAULT_TARGET_POWER;
            }
            // An unprogrammed (0xff) delta byte would otherwise read as +63.
            let raw = self.byte(off + delta_idx);
            let delta = if field_valid(raw) { sign_extend_optional(u32::from(raw), 7) } else { 0 };
            (i16::from(target) + i16::from(delta)).clamp(0, 0x3f) as u8
        })
    }

    /// Per-chain offsets of the channel's `[tssi_slope, tssi_offset, target_power, delta..]`
    /// group and the index of its delta byte.
    fn power_info_offsets(channel: u8) -> ([usize; 2], usize) {
        if channel <= 14 {
            let d = if channel < 6 { 3 } else if channel < 11 { 4 } else { 5 };
            ([EE_TX_POWER_0_START_2G, EE_TX_POWER_1_START_2G], d)
        } else {
            let group = match channel {
                ..=48 => 1,
                49..=64 => 2,
                65..=114 => 3,
                115..=144 => 4,
                _ => 5,
            };
            let d = match channel {
                ..44 => 3,
                44..52 => 4,
                52..58 => 3,
                58..98 => 4,
                98..106 => 3,
                106..116 => 4,
                116..130 => 3,
                130..149 => 4,
                149..157 => 3,
                _ => 4,
            };
            ([EE_TX_POWER_0_START_5G + group * 5, EE_TX_POWER_1_START_5G + group * 5], d)
        }
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::io::mock::MockUsb;

    pub const TEST_MAC: [u8; 6] = [0x00, 0x0c, 0x43, 0x76, 0x12, 0x01];

    pub fn test_eeprom() -> Vec<u8> {
        let mut e = vec![0xffu8; EEPROM_SIZE];
        e[0..2].copy_from_slice(&0x7612u16.to_le_bytes());
        e[EE_MAC_ADDR..EE_MAC_ADDR + 6].copy_from_slice(&TEST_MAC);
        e[EE_NIC_CONF_0..EE_NIC_CONF_0 + 2].copy_from_slice(&0x0322u16.to_le_bytes());
        e[EE_NIC_CONF_1..EE_NIC_CONF_1 + 2].copy_from_slice(&0x0000u16.to_le_bytes());
        e[EE_LNA_GAIN] = 0x8c; // +12 dB
        e[EE_LNA_GAIN + 1] = 0x8a;
        e[EE_RSSI_OFFSET_2G_0] = 0x82; // +2
        e[EE_RSSI_OFFSET_2G_0 + 1] = 0x81; // +1
        e[EE_TX_POWER_0_START_2G + 2] = 0x1c;
        e[EE_TX_POWER_0_START_2G + 4] = 0xc2; // +2 for channels 6..10
        e
    }

    pub fn load(io: &mut MockUsb, bytes: &[u8]) {
        for (i, w) in bytes.chunks(4).enumerate() {
            io.put(eeprom(4 * i as u32), u32::from_le_bytes(w.try_into().unwrap()));
        }
    }

    #[test]
    fn reads_eeprom_over_vendor_requests() {
        let mut io = MockUsb::new();
        load(&mut io, &test_eeprom());
        let ee = Eeprom::read(&mut io).unwrap();
        assert_eq!(io.ctrl.len(), 0);
        assert_eq!(ee.as_bytes(), &test_eeprom()[..]);
        assert_eq!(ee.chip_id(), 0x7612);
        assert_eq!(ee.mac_addr(), TEST_MAC);
        assert!(ee.has_valid_mac());
        assert!(!ee.ext_pa(false) && !ee.ext_pa(true));
        assert!(!ee.bt_rcal_valid());
        assert_eq!(ee.chainmask(), 0x0202);
        let mut one = test_eeprom();
        one[EE_NIC_CONF_0] = 0x11;
        assert_eq!(Eeprom::from_bytes(&one).chainmask(), 0x0101);
        one[EE_NIC_CONF_0] = 0xff;
        assert_eq!(Eeprom::from_bytes(&one).chainmask(), 0x0202);
    }

    #[test]
    fn sign_helpers_follow_mt76() {
        assert_eq!(sign_extend(0x8c, 8), 12);
        assert_eq!(sign_extend(0x0c, 8), -12);
        assert_eq!(sign_extend_optional(0xc2, 7), 2);
        assert_eq!(sign_extend_optional(0x82, 7), -2);
        assert_eq!(sign_extend_optional(0x42, 7), 0);
    }

    #[test]
    fn xtal_trim_uses_signed_offset_and_fallbacks() {
        let mut data = [0xff; EEPROM_SIZE];
        assert_eq!(Eeprom::from_bytes(&data).xtal_trim(), 0x14);
        data[EE_XTAL_TRIM_1] = 0x98;
        data[EE_XTAL_TRIM_2] = 0x82;
        assert_eq!(Eeprom::from_bytes(&data).xtal_trim(), 0x16);
        data[EE_XTAL_TRIM_2 + 1] = 0x30;
        data[EE_XTAL_TRIM_2] = 3;
        assert_eq!(Eeprom::from_bytes(&data).xtal_trim(), 0x33);
    }

    #[test]
    fn rx_gain_and_rssi() {
        let ee = Eeprom::from_bytes(&test_eeprom());
        let g = ee.rx_gain(6);
        assert_eq!(g.lna_gain, 12);
        assert_eq!(g.rssi_offset, [-2, -1]);
        assert_eq!(g.mcu_gain, u32::from_le_bytes([0x8c, 0x8a, 0x8a, 0x8a]));
        assert_eq!(ee.rx_gain(36).lna_gain, 10);
        // max(-40 - 2 - 12, -30 - 1 - 12) = -43
        assert_eq!(g.rssi_dbm([-40, -30], 2), -43);
        assert_eq!(g.rssi_dbm([-40, -30], 1), -54);
        assert_eq!(g.rssi_dbm([0, 0], 2), 0);
        assert_eq!(g.rssi_dbm([-120, 0], 2), -127);
    }

    #[test]
    fn tssi_enable_and_slopes_follow_mt76x2_eeprom() {
        let mut e = test_eeprom();
        assert!(!Eeprom::from_bytes(&e).tssi_enabled(), "TX_ALC_EN clear");
        e[EE_NIC_CONF_1 + 1] = 0x20; // MT_EE_NIC_CONF_1_TX_ALC_EN = BIT(13)
        assert!(Eeprom::from_bytes(&e).tssi_enabled());
        // Temperature TX ALC (NIC_CONF_1 BIT(1) and EXT_PA_5G BIT(15)) takes precedence.
        e[EE_NIC_CONF_1] = 0x02;
        let ee = Eeprom::from_bytes(&e);
        assert!(ee.temp_tx_alc_enabled() && !ee.tssi_enabled());
        e[EE_TX_POWER_EXT_PA_5G + 1] = 0x7f;
        let ee = Eeprom::from_bytes(&e);
        assert!(!ee.temp_tx_alc_enabled() && ee.tssi_enabled());
        // An unprogrammed EEPROM never enables TSSI.
        assert!(!Eeprom::from_bytes(&[0xff; EEPROM_SIZE]).tssi_enabled());

        // 2.4 GHz: one group per chain. 5 GHz: five bytes per calibration group.
        e[EE_TX_POWER_0_START_2G..EE_TX_POWER_0_START_2G + 2].copy_from_slice(&[0x11, 0x22]);
        e[EE_TX_POWER_1_START_2G..EE_TX_POWER_1_START_2G + 2].copy_from_slice(&[0x33, 0x44]);
        e[EE_TX_POWER_0_START_5G + 25..EE_TX_POWER_0_START_5G + 27].copy_from_slice(&[0x81, 0x12]);
        e[EE_TX_POWER_1_START_5G + 25..EE_TX_POWER_1_START_5G + 27].copy_from_slice(&[0x83, 0x34]);
        e[EE_TX_POWER_0_START_5G + 5] = 0x55;
        let ee = Eeprom::from_bytes(&e);
        assert_eq!(ee.tssi_params(6), ([0x11, 0x33], [0x22, 0x44]));
        assert_eq!(ee.tssi_params(149), ([0x81, 0x83], [0x12, 0x34]));
        assert_eq!(ee.tssi_params(36).0[0], 0x55);
    }

    #[test]
    fn target_power_uses_group_and_delta() {
        let ee = Eeprom::from_bytes(&test_eeprom());
        assert_eq!(ee.target_power(6), [0x1e, DEFAULT_TARGET_POWER]);
        assert_eq!(ee.target_power(1), [0x1c, DEFAULT_TARGET_POWER]);
        assert_eq!(ee.target_power(149), [DEFAULT_TARGET_POWER; 2]);
    }
}
