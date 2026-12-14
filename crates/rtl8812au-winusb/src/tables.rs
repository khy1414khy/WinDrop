// SPDX-License-Identifier: GPL-2.0-or-later
// Adapted from Linux rtw88. Copyright(c) 2018-2024 Realtek Corporation.
//! Linux v6.19 rtw88 PHY conditions and USB power sequences.
use crate::{Chip, DriverError, Result, efuse::Board, io::RegIo};
pub(crate) mod rtw8812a;
pub(crate) mod rtw8821a;
enum PowerStep {
    Write(u16, u8, u8),
    Poll(u16, u8, u8),
    Delay(u32),
}
pub(crate) enum PowerFlow { On, Lps, Off }
pub(crate) fn power(io: &mut impl RegIo, chip: Chip, flow: PowerFlow) -> Result<()> {
    let seq = match (chip, flow) {
        (Chip::Rtl8812au, PowerFlow::Lps)=>rtw8812a::LPS,
        (Chip::Rtl8821au, PowerFlow::Lps)=>rtw8821a::LPS,
        (Chip::Rtl8812au, PowerFlow::On) => rtw8812a::ON,
        (Chip::Rtl8812au, PowerFlow::Off) => rtw8812a::OFF,
        (Chip::Rtl8821au, PowerFlow::On) => rtw8821a::ON,
        (Chip::Rtl8821au, PowerFlow::Off) => rtw8821a::OFF,
    };
    for s in seq {
        match *s {
            PowerStep::Write(reg, mask, val) => {
                let old = io.read8(reg)?;
                io.write8(reg, (old & !mask) | (val & mask))?;
            }
            PowerStep::Delay(us) => io.delay_us(us),
            PowerStep::Poll(reg, mask, val) => {
                let mut ready = false;
                for _ in 0..1000 {
                    if io.read8(reg)? & mask == val {
                        ready = true;
                        break;
                    }
                    io.delay_us(50);
                }
                if !ready {
                    return Err(DriverError::Timeout(format!("power sequence {reg:#06x}")));
                }
            }
        }
    }
    Ok(())
}
fn matches(board: &Board, cond: u32, types: u32) -> bool {
    let cut = if board.cut == 0 {
        15
    } else {
        u32::from(board.cut)
    };
    let flags = cond as u8;
    for (shift, want) in [(24, cut), (12, 15), (8, 2)] {
        let field = (cond >> shift) & 15;
        if field != 0 && field != want {
            return false;
        }
    }
    flags & 15 == 0
        || ((flags & board.amps) == flags
            && types
                .to_le_bytes()
                .iter()
                .zip(board.types)
                .enumerate()
                .all(|(i, (&req, have))| flags & (1 << i) == 0 || req == have))
}

#[derive(Clone, Copy)]
enum Kind {
    Mac,
    Bb,
    Agc,
    Rf(u16),
}
fn apply(io: &mut impl RegIo, board: &Board, kind: Kind, rows: &[(u32, u32)]) -> Result<()> {
    let mut enabled = true;
    let mut taken = false;
    let mut condition = (0, 0);
    for &(reg, val) in rows {
        match reg >> 28 {
            8 | 9 => condition = (reg, val),
            4 => {
                enabled = !taken && matches(board, condition.0, condition.1);
                taken |= enabled;
            }
            10 => enabled = !taken,
            11 => {
                taken = false;
                enabled = true;
            }
            _ if !enabled => (),
            _ => match kind {
                Kind::Mac => io.write8(reg as u16, val as u8)?,
                Kind::Bb if (0xf9..=0xfe).contains(&reg) => {
                    io.delay_us([1, 5, 50, 1000, 5000, 50000][(reg - 0xf9) as usize])
                }
                Kind::Bb | Kind::Agc => io.write32(reg as u16, val)?,
                Kind::Rf(_) if reg == 0xffe => io.delay_us(50000),
                Kind::Rf(_) if reg == 0xfe => io.delay_us(100),
                Kind::Rf(port) => {
                    io.write32(port, (reg << 20) | (val & 0xfffff))?;
                    io.delay_us(14);
                }
            },
        }
    }
    Ok(())
}
pub(crate) fn mac(io: &mut impl RegIo, b: &Board) -> Result<()> {
    apply(
        io,
        b,
        Kind::Mac,
        match b.chip {
            Chip::Rtl8812au => rtw8812a::MAC,
            Chip::Rtl8821au => rtw8821a::MAC,
        },
    )
}
pub(crate) fn bb_rf(io: &mut impl RegIo, b: &Board) -> Result<()> {
    let dual = b.chip == Chip::Rtl8812au;
    let (bb, agc, rfa) = if dual {
        (rtw8812a::BB, rtw8812a::AGC, rtw8812a::RF_A)
    } else {
        (rtw8821a::BB, rtw8821a::AGC, rtw8821a::RF_A)
    };
    io.write8_set(2, 0x04)?; // FEN_USBA
    io.write8_set(2, 3)?;
    io.write8(0x1f, 7)?;
    if dual {
        io.write8(0x76, 7)?;
    }
    apply(io, b, Kind::Bb, bb)?;
    apply(io, b, Kind::Agc, agc)?;
    io.write32_mask(
        0x2c,
        if dual { 0x7ff80000 } else { 0xfff000 },
        b.xtal | (b.xtal << 6),
    )?;
    apply(io, b, Kind::Rf(0xc90), rfa)?;
    if b.paths == 2 {
        apply(io, b, Kind::Rf(0xe90), rtw8812a::RF_B)?;
    } else if dual {
        for (reg, mask, value) in [
            (0x808, 0xff, 0x11),
            (0x80c, 0xffff, 0x1111),
            (0xa04, 0xc000000, 0),
            (0x8bc, 0xc0000060, 4),
            (0xe00, 0xf, 4),
            (0xe90, u32::MAX, 0),
            (0xe60, u32::MAX, 0),
            (0xe64, u32::MAX, 0),
        ] {
            io.write32_mask(reg, mask, value)?;
        }
    }
    Ok(())
}

pub(crate) fn band_agc(io:&mut impl RegIo,b:&Board,center:u8)->Result<()>{
    if b.chip==Chip::Rtl8812au && center>=36 {
        let rows=if center<=64{rtw8812a::AGC_DIFF_LB}else{rtw8812a::AGC_DIFF_HB};
        apply(io,b,Kind::Agc,rows)?;
    }
    Ok(())
}
