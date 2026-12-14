//! Path A TXAGC. Linux v6.12 rtw8821c_table.c type0 BCD rate powers and
//! minimum across regulatory domains (rtw88 WW), in TX power index units.
//! Copyright(c) 2018-2019 Realtek Corporation. GPL-2.0 OR BSD-3-Clause.
use crate::{efuse::Efuse, error::Result, io::RegIo, regs::REG_TXAGC_A};
use radio_phy::ChannelWidth::{self, Bw20, Bw40, Bw80};
const RATE_POWER: [[u8; 54]; 2] = [
    [
        38, 36, 34, 32, 36, 36, 36, 36, 34, 32, 30, 28, 36, 36, 36, 34, 32, 30, 28, 26, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
        0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 36, 36, 36, 34, 32, 30, 28, 26, 24, 22,
    ],
    [
        0, 0, 0, 0, 34, 34, 34, 34, 32, 30, 28, 26, 34, 34, 34, 32, 30, 28, 26, 24, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
        0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 34, 34, 34, 32, 30, 28, 26, 24, 22, 20,
    ],
];

// (center channel, width code, [CCK, OFDM, HT 1SS, VHT 1SS]).
const LIMITS: &[(u8, u8, [u8; 4])] = &[
    (1, 0, [28, 30, 26, 63]),
    (1, 1, [63, 63, 63, 63]),
    (2, 0, [28, 30, 30, 63]),
    (2, 1, [63, 63, 63, 63]),
    (3, 0, [28, 30, 30, 63]),
    (3, 1, [63, 63, 26, 63]),
    (4, 0, [28, 30, 30, 63]),
    (4, 1, [63, 63, 26, 63]),
    (5, 0, [28, 30, 30, 63]),
    (5, 1, [63, 63, 29, 63]),
    (6, 0, [28, 30, 30, 63]),
    (6, 1, [63, 63, 29, 63]),
    (7, 0, [28, 30, 30, 63]),
    (7, 1, [63, 63, 29, 63]),
    (8, 0, [28, 30, 30, 63]),
    (8, 1, [63, 63, 25, 63]),
    (9, 0, [28, 30, 30, 63]),
    (9, 1, [63, 63, 21, 63]),
    (10, 0, [28, 26, 24, 63]),
    (10, 1, [63, 63, 17, 63]),
    (11, 0, [28, 22, 20, 63]),
    (11, 1, [63, 63, 5, 63]),
    (12, 0, [24, 18, 16, 63]),
    (12, 1, [63, 63, 63, 63]),
    (13, 0, [16, 2, 0, 63]),
    (13, 1, [63, 63, 63, 63]),
    (14, 0, [34, 63, 63, 63]),
    (14, 1, [63, 63, 63, 63]),
    (36, 0, [63, 27, 27, 27]),
    (38, 1, [63, 63, 22, 22]),
    (40, 0, [63, 27, 27, 27]),
    (42, 2, [63, 63, 63, 19]),
    (44, 0, [63, 27, 27, 27]),
    (46, 1, [63, 63, 27, 27]),
    (48, 0, [63, 27, 26, 26]),
    (52, 0, [63, 16, 7, 7]),
    (54, 1, [63, 63, 22, 22]),
    (56, 0, [63, 27, 27, 27]),
    (58, 2, [63, 63, 63, 22]),
    (60, 0, [63, 27, 27, 27]),
    (62, 1, [63, 63, 23, 23]),
    (64, 0, [63, 27, 27, 27]),
    (100, 0, [63, 27, 27, 27]),
    (102, 1, [63, 63, 21, 21]),
    (104, 0, [63, 27, 27, 27]),
    (106, 2, [63, 63, 63, 18]),
    (108, 0, [63, 27, 27, 27]),
    (110, 1, [63, 63, 27, 27]),
    (112, 0, [63, 27, 27, 27]),
    (116, 0, [63, 27, 27, 27]),
    (118, 1, [63, 63, 27, 27]),
    (120, 0, [63, 27, 27, 27]),
    (122, 2, [63, 63, 63, 26]),
    (124, 0, [63, 27, 27, 27]),
    (126, 1, [63, 63, 27, 27]),
    (128, 0, [63, 27, 27, 27]),
    (132, 0, [63, 27, 27, 27]),
    (134, 1, [63, 63, 27, 27]),
    (136, 0, [63, 27, 27, 27]),
    (138, 2, [63, 63, 63, 28]),
    (140, 0, [63, 27, 27, 27]),
    (142, 1, [63, 63, 29, 29]),
    (144, 0, [63, 30, 27, 27]),
    (149, 0, [63, 14, 14, 14]),
    (151, 1, [63, 63, 14, 14]),
    (153, 0, [63, 14, 14, 14]),
    (155, 2, [63, 63, 63, 14]),
    (157, 0, [63, 14, 14, 14]),
    (159, 1, [63, 63, 14, 14]),
    (161, 0, [63, 14, 14, 14]),
    (165, 0, [63, 14, 14, 14]),
];

fn group(ch: u8) -> usize {
    match ch {
        1..=2 | 36..=42 => 0,
        3..=5 | 44..=50 => 1,
        6..=8 | 52..=58 => 2,
        9..=11 | 60..=64 => 3,
        12..=14 | 100..=106 => 4,
        108..=114 => 5,
        116..=122 => 6,
        124..=130 => 7,
        132..=138 => 8,
        140..=144 => 9,
        149..=155 => 10,
        157..=163 => 11,
        _ => 12,
    }
}

fn limit(ch: u8, bw: u8, section: usize) -> u8 {
    LIMITS
        .binary_search_by_key(&(ch, bw), |&(c, w, _)| (c, w))
        .map_or(63, |i| LIMITS[i].2[section])
}

// Blank calibration has no measured power index. Use the lowest index.
fn base_index(byte: u8) -> i16 {
    if byte > 63 { 0 } else { i16::from(byte) }
}

pub(crate) fn program(io: &mut impl RegIo, efuse: &Efuse, primary: u8, center: u8, width: ChannelWidth) -> Result<()> {
    let band = usize::from(center > 14);
    let group = group(center);
    let rates = &RATE_POWER[band];
    let ht = efuse.ht_diff[band];
    let diff20 = i16::from((ht as i8) >> 4);
    let ofdm = i16::from(((ht << 4) as i8) >> 4);
    let base40 = if band == 0 {
        base_index(efuse.bw40_base_2g[group])
    } else {
        base_index(efuse.bw40_base_5g[group])
    };
    let base_mcs = match width {
        Bw20 => base40 + diff20,
        Bw40 => base40,
        Bw80 => (base40 + base_index(efuse.bw40_base_5g[group + 1])) / 2 + i16::from((efuse.vht_diff as i8) >> 4),
    };
    let center40 = if width == Bw80 {
        if primary < center { center - 4 } else { center + 4 }
    } else {
        center
    };
    for (section, first, count, reference) in [(0, 0, 4, 3), (1, 4, 8, 11), (2, 12, 8, 19), (3, 44, 10, 51)] {
        if band == 1 && section == 0 {
            continue;
        }
        let mut cap = limit(primary, 0, section);
        if section >= 2 && width != Bw20 {
            cap = cap.min(limit(center40, 1, section));
        }
        if section == 3 && width == Bw80 {
            cap = cap.min(limit(center, 2, section));
        }
        let base = match section {
            0 => base_index(efuse.cck_base[if primary == 14 { 5 } else { group }]),
            1 => base40 + ofdm,
            _ => base_mcs,
        };
        for start in (first..first + count).step_by(4) {
            let mut word = [0; 4];
            for (i, slot) in word.iter_mut().take((first + count - start).min(4)).enumerate() {
                let offset = i16::from(rates[start + i].min(cap)) - i16::from(rates[reference]);
                *slot = (base + offset).clamp(0, 63) as u8;
            }
            io.write32(REG_TXAGC_A + start as u16, u32::from_le_bytes(word))?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::io::mock::MockDevice;

    #[test]
    fn uses_efuse_base_signed_differences_and_worldwide_limit() {
        let mut map = [0; 512];
        map[0x10..0x10 + 6].fill(32);
        map[0x16..0x16 + 5].fill(24);
        map[0x1b] = 0xe1;
        map[0x22..0x22 + 14].fill(32);
        map[0x22 + 11] = 40;
        map[0x22 + 20] = 0xd0;
        let efuse = Efuse::parse(&map).unwrap();
        let mut io = MockDevice::new();
        program(&mut io, &efuse, 1, 1, Bw20).unwrap();
        // WW channel 1 limit 28, PG reference 32, CCK base 32.
        assert_eq!(io.get32(REG_TXAGC_A), 0x1c1c1c1c);
        // HT20 uses signed high nibble -2 and cap 26 (MCS7 reference 26).
        assert_eq!(io.get8(REG_TXAGC_A + 19), 22);
        program(&mut io, &efuse, 149, 155, Bw80).unwrap();
        let expected = 36 - 3 + i16::from(24u8.min(limit(149, 0, 3)).min(limit(151, 1, 3)).min(limit(155, 2, 3))) - 24;
        assert_eq!(io.get8(REG_TXAGC_A + 51), expected as u8);
        assert!(io.writes_to(0x1d80).is_empty());
    }
}
