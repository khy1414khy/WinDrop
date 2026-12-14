// SPDX-License-Identifier: GPL-2.0-or-later
// Adapted from Linux rtw88. Copyright(c) 2018-2024 Realtek Corporation.
use crate::{Chip, DriverError, Result, io::RegIo};
const LOGICAL_SIZE: usize = 512;
fn decode_into(phy: &[u8], log: &mut [u8; LOGICAL_SIZE]) -> Result<()> {
    let size = phy.len();
    let mut i = 0usize;
    while i < size {
        let hdr1 = phy[i];
        if hdr1 == 0xFF {
            break;
        }
        let (blk, word_en) = if hdr1 & 0x1F == 0x0F {
            i += 1;
            if i >= size {
                return Err(DriverError::Unsupported(
                    "truncated extended efuse header".into(),
                ));
            }
            let hdr2 = phy[i];
            if hdr2 == 0xFF {
                break;
            }
            (
                (((hdr2 & 0xF0) >> 1) | ((hdr1 >> 5) & 0x07)) as usize,
                hdr2 & 0x0F,
            )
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
                return Err(DriverError::Unsupported(format!(
                    "invalid efuse word at physical {i:#x}, logical {li:#x}"
                )));
            }
            log[li] = phy[i];
            log[li + 1] = phy[i + 1];
            i += 2;
        }
    }
    Ok(())
}

#[derive(Clone)]
pub(crate) struct Board {
    pub chip: Chip,
    pub paths: u8,
    pub vht: bool,
    pub cut: u8,
    pub amps: u8,
    pub types: [u8; 4],
    pub rfe: u8,
    pub xtal: u32,
    pub swing: [u8; 2],
    pub mac: [u8; 6],
    pub power: [[u8; 42]; 2],
}

fn physical(io: &mut impl RegIo, address: u16) -> Result<u8> {
    let ctl = io.read32(0x30)?;
    io.write32(0x30, (ctl & !0x8003ffff) | (u32::from(address) << 8))?;
    for _ in 0..1000 {
        let ctl = io.read32(0x30)?;
        if ctl & (1 << 31) != 0 {
            return Ok(ctl as u8);
        }
        io.delay_us(1);
    }
    Err(DriverError::Timeout(format!("efuse offset {address:#x}")))
}
fn antenna_caps(antenna: [u8; 2], mode: [u8; 2]) -> (u8, bool) {
    let antenna = antenna
        .into_iter()
        .flat_map(|b| [b >> 5, (b >> 1) & 7])
        .find(|&v| v != 0);
    let mode = mode.into_iter().map(|b| (b >> 2) & 3).find(|&v| v != 0);
    (
        if antenna == Some(1) { 1 } else { 2 },
        (antenna, mode) != (Some(2), Some(2)),
    )
}

pub(crate) fn read(io: &mut impl RegIo, chip: Chip, cut: u8) -> Result<Board> {
    io.write8(0xcf, 0x69)?;
    let result = (|| {
        io.write16_set(2, 1 << 12)?;
        io.write16_set(8, (1 << 5) | (1 << 1))?;
        let mut raw = [0; 512];
        for (i, b) in raw.iter_mut().enumerate() {
            *b = physical(io, i as u16)?;
        }
        let mut map = [0xff; 512];
        decode_into(&raw, &mut map)?;
        if map[..2] != [0x29, 0x81] {
            return Err(DriverError::Unsupported("invalid Realtek efuse ID".into()));
        }
        let dual = chip == Chip::Rtl8812au;
        let (paths, vht) = if dual {
            antenna_caps(
                [physical(io, 1019)?, physical(io, 1018)?],
                [physical(io, 1021)?, physical(io, 1020)?],
            )
        } else {
            (1, true)
        };
        let byte = |i: usize| if map[i] == 0xff { 0 } else { map[i] };
        let pa = byte(0xbc);
        let g = byte(0xbd);
        let a = byte(0xbf);
        let has = |value: u8, mask: u8| u8::from(value & mask == mask);
        let amps = has(g, if dual { 0x88 } else { 8 })
            | has(pa, if dual { 0x30 } else { 0x10 }) << 1
            | has(a, if dual { 0x88 } else { 8 }) << 2
            | has(pa, if dual { 3 } else { 1 }) << 3;
        let bt = if dual {
            byte(0xc1) & 0xe0 == 0x20
        } else {
            io.read32(0x68)? & (1 << 18) != 0
        };
        let lna = |b: u8| (b & 3) | ((b >> 2) & 12);
        let patype = |b: u8| ((b >> 2) & 1) | ((b >> 4) & 4);
        let types = if dual {
            [lna(g), patype(g), lna(a), patype(a)]
        } else {
            [0; 4]
        };
        let rfe = match map[0xca] {
            _ if !dual => 0,
            0xff => 0,
            n if n & 0x80 != 0 => match amps {
                15 => 3,
                n if n & 12 == 12 => 0,
                n if n & 4 != 0 => 2,
                _ => 4,
            },
            n if n & 63 == 4 && amps != 0 => 0,
            n => n & 63,
        };
        let start = if dual { 0xd7 } else { 0x107 };
        Ok(Board {
            chip,
            paths,
            vht,
            cut: cut + u8::from(dual),
            amps: amps | u8::from(bt) << 4,
            types,
            rfe,
            xtal: if map[0xb9] == 0xff {
                32
            } else {
                u32::from(map[0xb9] & 63)
            },
            swing: [byte(0xc6), byte(0xc7)],
            mac: map[start..start + 6].try_into().unwrap(),
            power: [
                map[16..58].try_into().unwrap(),
                map[58..100].try_into().unwrap(),
            ],
        })
    })();
    let revoke = io.write8(0xcf, 0);
    let board = result?;
    revoke?;
    Ok(board)
}

#[cfg(test)]
mod tests{
    use super::*;
    #[test]
    fn physical_map_checks_extended_offsets_and_keeps_latest_word(){
        let mut map=[255;512];
        decode_into(&[0xef,0x77,1,2,0xef,0x77,3,4,0xff],&mut map).unwrap();
        assert_eq!(map[510..],[3,4]);
        for invalid in [&[0x0f][..], &[0x0e,0x29], &[0x0f,0xce,1,2]]{
            assert!(decode_into(invalid,&mut map).is_err());
        }
    }
    #[test]
    fn second_antenna_and_mode_bytes_apply_only_after_empty_fields(){
        assert_eq!(antenna_caps([0,2],[0xff,0xff]),(1,true));
        assert_eq!(antenna_caps([0,4],[0,8]),(2,false));
        assert_eq!(antenna_caps([0xff,2],[8,0]),(2,true));
    }
}

