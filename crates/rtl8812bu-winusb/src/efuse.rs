//! efuse 물리 맵 덤프 + 논리 맵 디코딩 (rtw88 `efuse.c`) 과 `struct rtw8822b_efuse` 파싱.

use crate::error::{DriverError, Result};
use crate::io::RegIo;
use crate::regs::*;

pub const PHYSICAL_SIZE: usize = 1024;
pub const LOGICAL_SIZE: usize = 768;
/// `ptct_efuse_size`: 물리 맵 끝의 보호 영역.
pub const PROTECT_SIZE: usize = 96;

/// RTL8822BU 에서 쓰는 efuse 값.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Efuse {
    pub rtl_id: u16,
    pub usb_mode_switch: bool,
    pub raw_rfe_option: u8,
    pub rfe_option: u8,
    pub raw_crystal_cap: u8,
    pub crystal_cap: u8,
    pub thermal_meter: u8,
    pub channel_plan: u8,
    pub mac_addr: [u8; 6],
    /// path A/B 의 2.4G CCK base[6], 2.4G BW40 base[5], 5G BW40 base[14].
    pub cck_base: [[u8; 6]; 2],
    pub bw40_base_2g: [[u8; 5]; 2],
    pub bw40_base_5g: [[u8; 14]; 2],
    /// [path][band][one-stream, two-stream].
    pub ht_diff: [[[u8; 2]; 2]; 2],
    pub vht_diff: [[u8; 2]; 2],
}

const TXPWR_IDX_OFFSET: usize = 0x10;
const TXPWR_IDX_SIZE: usize = 42; // sizeof(struct rtw_txpwr_idx)

pub(crate) fn board_rfe(raw: u8) -> u8 {
    match raw {
        2 | 3 | 5 => raw,
        _ => {
            log::warn!("Unknown RTL8822B RFE option 0x{raw:02X}, using internal-FEM profile 5");
            5
        }
    }
}

impl Efuse {
    /// `rtw8822b_read_efuse` + `rtw8822bu_efuse_parsing`.
    pub fn parse(log: &[u8]) -> Result<Self> {
        if log.len() < LOGICAL_SIZE {
            return Err(DriverError::Unsupported("efuse logical map too short".into()));
        }
        let mut e = Efuse {
            rtl_id: u16::from_le_bytes([log[0], log[1]]),
            usb_mode_switch: log[6] & 0x80 != 0,
            raw_rfe_option: log[0xCA],
            rfe_option: board_rfe(log[0xCA]),
            raw_crystal_cap: log[0xB9],
            crystal_cap: if log[0xB9] == 0xff { 0x20 } else { log[0xB9] },
            thermal_meter: log[0xBA],
            channel_plan: log[0xB8],
            mac_addr: log[0x107..0x10D].try_into().unwrap(),
            cck_base: [[0; 6]; 2],
            bw40_base_2g: [[0; 5]; 2],
            bw40_base_5g: [[0; 14]; 2],
            ht_diff: [[[0; 2]; 2]; 2],
            vht_diff: [[0; 2]; 2],
        };
        for p in 0..2 {
            let b = TXPWR_IDX_OFFSET + p * TXPWR_IDX_SIZE;
            e.ht_diff[p] = [[log[b + 11], log[b + 12]], [log[b + 32], log[b + 33]]];
            e.vht_diff[p] = [log[b + 38], log[b + 39]];
            e.cck_base[p].copy_from_slice(&log[b..b + 6]);
            e.bw40_base_2g[p].copy_from_slice(&log[b + 6..b + 11]);
            e.bw40_base_5g[p].copy_from_slice(&log[b + 18..b + 32]);
        }
        Ok(e)
    }

    /// efuse 가 비어 있을 때 쓰는 기본값 (rfe 5, crystal 0x20).
    pub fn blank() -> Self {
        let mut map = [0xff; LOGICAL_SIZE];
        map[0xca] = 5;
        Self::parse(&map).expect("default map is valid")
    }

    pub fn has_mac(&self) -> bool {
        valid_mac(self.mac_addr)
    }
}

pub(crate) fn valid_mac(mac: [u8; 6]) -> bool {
    mac != [0; 6] && mac[0] & 1 == 0
}

/// `rtw_dump_physical_efuse_map` (8822B: efuse_grant 없음, cfg_ldo25(false), WiFi bank).
pub fn read_physical_map<T: RegIo>(io: &mut T) -> Result<Vec<u8>> {
    io.write32_mask(REG_LDO_EFUSE_CTRL, BIT_MASK_EFUSE_BANK_SEL, 0)?; // switch_efuse_bank
    io.write8_clr(REG_LDO_EFUSE_CTRL + 3, BIT_LDO25_EN)?; // rtw8822b_cfg_ldo25(false)
    let mut ctl = io.read32(REG_EFUSE_CTRL)?;
    let mut map = vec![0xFFu8; PHYSICAL_SIZE];
    for (addr, slot) in map.iter_mut().enumerate() {
        ctl &= !(0xFF | (0x3FF << 8));
        ctl |= ((addr as u32) & 0x3FF) << 8;
        io.write32(REG_EFUSE_CTRL, ctl & !BIT_EF_FLAG)?;
        let mut ok = false;
        for _ in 0..1000 {
            ctl = io.read32(REG_EFUSE_CTRL)?;
            if ctl & BIT_EF_FLAG != 0 {
                ok = true;
                break;
            }
            io.delay_us(1);
        }
        if !ok {
            return Err(DriverError::Timeout(format!("efuse read at 0x{addr:03X}")));
        }
        *slot = ctl as u8;
    }
    Ok(map)
}

/// 덤프 분석용. 첫 오류 전에 복원한 word를 반환한다.
pub fn decode_logical_map(phy: &[u8]) -> Vec<u8> {
    let mut log = [0xFF; LOGICAL_SIZE];
    let _ = decode_into(phy, &mut log);
    log.to_vec()
}

fn decode_into(phy: &[u8], log: &mut [u8; LOGICAL_SIZE]) -> Result<()> {
    let size = phy.len().min(PHYSICAL_SIZE - PROTECT_SIZE);
    let mut i = 0usize;
    while i < size {
        let hdr1 = phy[i];
        if hdr1 == 0xFF {
            break;
        }
        let (blk, word_en) = if hdr1 & 0x1F == 0x0F {
            i += 1;
            if i >= size {
                return Err(DriverError::Unsupported("truncated extended efuse header".into()));
            }
            let hdr2 = phy[i];
            if hdr2 == 0xFF {
                break;
            }
            ((((hdr2 & 0xF0) >> 1) | ((hdr1 >> 5) & 0x07)) as usize, hdr2 & 0x0F)
        } else {
            (((hdr1 & 0xF0) >> 4) as usize, hdr1 & 0x0F)
        };
        i += 1;
        for w in 0..4 {
            if word_en & (1 << w) != 0 {
                continue; // bit set = word not present
            }
            let li = (blk << 3) + (w << 1);
            if i + 1 >= size || li + 1 >= LOGICAL_SIZE {
                return Err(DriverError::Unsupported(format!("invalid efuse word at physical {i:#x}, logical {li:#x}")));
            }
            log[li] = phy[i];
            log[li + 1] = phy[i + 1];
            i += 2;
        }
    }
    Ok(())
}

pub fn read_efuse<T: RegIo>(io: &mut T) -> Result<Efuse> {
    let phy = read_physical_map(io)?;
    let mut log = [0xFF; LOGICAL_SIZE];
    decode_into(&phy, &mut log)?;
    Efuse::parse(&log)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn logical_map_decoding_and_parse() {
        let mut phy = vec![0xFFu8; PHYSICAL_SIZE];
        // block 0 word 0 only (word_en = 0b1110): rtl_id 0x8129
        phy[0] = 0x0E;
        phy[1] = 0x29;
        phy[2] = 0x81;
        // extended header for block 0x19 (log 0xC8..0xCF) words 1 (0xCA..0xCB): rfe=3
        // blk = ((hdr2 & 0xF0) >> 1) | ((hdr1 >> 5) & 7) = 0x19 -> hdr1 = 0x2F (1<<5 | 0x0F), hdr2 = 0x3D
        phy[3] = 0x2F;
        phy[4] = 0x3D;
        phy[5] = 0x03;
        phy[6] = 0x00;
        let log = decode_logical_map(&phy);
        assert_eq!((log[0], log[1], log[0xCA]), (0x29, 0x81, 0x03));
        let e = Efuse::parse(&log).unwrap();
        assert_eq!((e.rtl_id, e.rfe_option), (0x8129, 3));
        assert!(!e.has_mac());
        assert_eq!(Efuse::blank().rfe_option, 5);
    }

    #[test]
    fn strict_decoder_rejects_incomplete_words_headers_and_invalid_blocks() {
        let mut log = [0xFF; LOGICAL_SIZE];
        for raw in [&[0x0F][..], &[0x0E, 0x12], &[0x0F, 0xCE, 1, 2]] {
            assert!(decode_into(raw, &mut log).is_err());
        }
        // Last word of block 95, then a replacement for the same word.
        let raw = [0xEF, 0xB7, 1, 2, 0xEF, 0xB7, 3, 4, 0xFF];
        assert_eq!(&decode_logical_map(&raw)[LOGICAL_SIZE - 2..], &[3, 4]);
        assert!(Efuse::parse(&log[..LOGICAL_SIZE - 1]).is_err());
    }

    #[test]
    fn decoder_never_reads_a_word_from_the_protected_tail() {
        let end = PHYSICAL_SIZE - PROTECT_SIZE;
        let mut phy = vec![0x1F; PHYSICAL_SIZE + 32]; // standard headers with no words
        phy[end - 3..end].copy_from_slice(&[0x0E, 7, 8]);
        let mut log = [0xFF; LOGICAL_SIZE];
        decode_into(&phy, &mut log).unwrap();
        assert_eq!(&log[..2], &[7, 8]);
        phy[end - 3..end].copy_from_slice(&[0x1F, 0x0E, 9]);
        assert!(decode_into(&phy, &mut log).is_err());
    }

    #[test]
    fn unknown_board_and_blank_crystal_use_separate_defaults() {
        let mut map = [0xff; LOGICAL_SIZE];
        for rfe in [0, 1, 2, 3, 4, 5, 6, 7, 0xff] {
            map[0xca] = rfe;
            let e = Efuse::parse(&map).unwrap();
            assert_eq!(e.raw_rfe_option, rfe);
            assert_eq!(e.rfe_option, if matches!(rfe, 2 | 3) { rfe } else { 5 });
            assert_eq!((e.raw_crystal_cap, e.crystal_cap), (0xff, 0x20));
        }
        map[0xb9] = 0x19;
        assert_eq!(Efuse::parse(&map).unwrap().crystal_cap, 0x19);
    }
}
