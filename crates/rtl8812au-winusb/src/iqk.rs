// SPDX-License-Identifier: GPL-2.0 OR BSD-3-Clause
// Adapted from Linux v6.19 rtw88/rtw8812a.c and rtw88xxa.c.
// Copyright(c) 2024 Realtek Corporation.
use crate::{
    channel::{Tuning, read_rf},
    efuse::Board, io::RegIo, regs::*, DriverError, Result,
};

const MAC_BB: [u16; 9] = [
    0x520, REG_BCN_CTRL, REG_RXPSEL, REG_CCK_RX, 0x90c,
    REG_3WIRE_SWA, REG_3WIRE_SWB, REG_CCA2ND, REG_CCASEL,
];
const AFE: [u16; 12] = [
    0xc5c, 0xc60, 0xc64, 0xc68, 0xcb0, 0xcb4,
    0xe5c, 0xe60, 0xe64, 0xe68, 0xeb0, 0xeb4,
];
const RF: [u8; 3] = [0x65, 0x8f, 0];
const IQK_TX: u16 = 0x978;
const IQK_AGC: u16 = 0x984;
const TONE_TX: u16 = 0xc80;
const TONE_RX: u16 = 0xc84;
const TX_PI: u16 = 0xc88;
const RX_PI: u16 = 0xc8c;
const RFE_CTL: u16 = 0xcb8;
const IQK_END: [u16; 2] = [0xd00, 0xd40];
const IQK_READY: u32 = 1 << 10;
const RX_FAILED: u32 = 1 << 11;
const TX_FAILED: u32 = 1 << 12;
const RF_TX: [(u8, u32); 6] = [
    (0xef, 0x80002), (0x30, 0x20000), (0x31, 0x3fffd),
    (0x32, 0xfe83f), (0x65, 0x931d5), (0x8f, 0x8a001),
];
const RF_RX: [(u8, u32); 7] = [
    (0xef, 0x80000), (0x30, 0x30000), (0x31, 0x3f7ff), (0x32, 0xfe7bf),
    (0x8f, 0x88001), (0x65, 0x931d1), (0xef, 0),
];

fn page(io: &mut impl RegIo, c1: bool) -> Result<()> {
    io.write32_mask(REG_CCASEL, 1 << 31, u32::from(c1))
}
fn offset(path: u8) -> u16 {
    u16::from(path) * 0x200
}

pub(crate) fn write_rf(io: &mut impl RegIo, path: u8, reg: u8, value: u32) -> Result<()> {
    io.write32(REG_LSSI_WRITE_A + offset(path), (u32::from(reg) << 20) | value)?;
    io.delay_us(13);
    Ok(())
}

fn backup<const N: usize>(io: &mut impl RegIo, regs: [u16; N]) -> Result<[u32; N]> {
    let mut values = [0; N];
    for (reg, value) in regs.into_iter().zip(&mut values) {
        *value = io.read32(reg)?;
    }
    Ok(values)
}

pub(crate) fn calibrate(io: &mut impl RegIo, b: &Board, t: Tuning) -> Result<()> {
    page(io, false)?;
    let mac_bb = backup(io, MAC_BB)?;
    let afe = backup(io, AFE)?;
    let mut rf = [[0; 3]; 2];
    for path in 0..b.paths {
        for (reg, value) in RF.into_iter().zip(&mut rf[usize::from(path)]) {
            *value = read_rf(io, b, path, reg)?;
        }
    }
    page(io, true)?;
    let calibration = (|| {
        let mut ctl = [0; 2];
        for path in 0..b.paths {
            ctl[usize::from(path)] = io.read32(RFE_CTL + offset(path))?;
        }
        let result = measure(io, b, t);
        page(io, false)?;
        for path in 0..b.paths {
            for (reg, value) in RF.into_iter().zip(rf[usize::from(path)]) {
                write_rf(io, path, reg, value)?;
            }
            write_rf(io, path, 0xef, 0)?;
        }
        for (reg, value) in AFE.into_iter().zip(afe) {
            io.write32(reg, value)?;
        }
        page(io, true)?;
        for path in 0..b.paths {
            let off = offset(path);
            for (reg, val) in [(TONE_TX, 0), (TONE_RX, 0), (TX_PI, 0), (RX_PI, 0x3c000000)] {
                io.write32(reg + off, val)?;
            }
            io.write32_set(0xc90 + off, 1 << 7)?;
            io.write32_set(0xcc4 + off, (1 << 18) | (1 << 29))?;
            io.write32_set(0xcc8 + off, 1 << 29)?;
            io.write32(RFE_CTL + off, ctl[usize::from(path)])?;
        }
        result
    })();
    page(io, false)?;
    for (reg, value) in MAC_BB.into_iter().zip(mac_bb) {
        io.write32(reg, value)?;
    }
    calibration
}

fn measure(io: &mut impl RegIo, b: &Board, t: Tuning) -> Result<()> {
    page(io, false)?;
    io.write8(REG_TXPAUSE, 0x3f)?;
    io.write32_clr(REG_BCN_CTRL, 0x0808)?;
    io.write8(REG_RXPSEL, 0)?;
    io.write32_mask(REG_CCA2ND, 0xf, 0xc)?;
    io.write8(REG_CCK_RX + 3, 0xf)?;
    for path in 0..b.paths {
        let off = offset(path);
        io.write32(0xc60 + off, 0x77777777)?;
        io.write32(0xc64 + off, 0x77777777)?;
        io.write32(0xc68 + off, 0x19791979)?;
        io.write32_mask(REG_3WIRE_SWA + off, 0xf, 4)?;
        io.write32_mask(0xc5c + off, 0x07000000, 7)?;
        for (reg, val) in RF_TX {
            write_rf(io, path, reg, val)?;
        }
        io.write32_set(0xc94 + off, 1)?;
    }
    io.write32(0x90c, 0x8000)?;
    io.write32(IQK_TX, 0x29002000)?;
    io.write32(0x97c, 0xa9002000)?;
    io.write32(IQK_AGC, 0x00462910)?;
    page(io, true)?;
    for path in 0..b.paths {
        let off = offset(path);
        let tx_pi = if path == 0 && t.center <= 14 && b.rfe == 3 {
            if b.amps & 2 != 0 { 0x821403e3 } else { 0x821403f7 }
        } else if b.amps & 8 == 0 {
            0x821403f1
        } else if b.rfe == 1 {
            0x821403e3
        } else {
            0x821403f7
        };
        io.write32(TX_PI + off, tx_pi)?;
        io.write32(RX_PI + off, if t.center > 14 { 0x68163e96 } else { 0x28163e96 })?;
        io.write32(TONE_TX + off, 0x18008c10)?;
        io.write32(TONE_RX + off, 0x38008c10)?;
        io.write32(0xce8 + off, 0)?;
    }
    let tx = samples(io, b, None)?;

    page(io, false)?;
    for path in 0..b.paths {
        let lok = read_rf(io, b, path, 0x08)?;
        let txmod = read_rf(io, b, path, 0x58)?;
        write_rf(io, path, 0x58, (txmod & !0x7fe00) | ((lok & 0xffc00) >> 1))?;
        if tx[usize::from(path)].is_some() {
            for (reg, val) in RF_RX {
                write_rf(io, path, reg, val)?;
            }
        }
        let off = offset(path);
        io.write32(REG_RFE_PINMUX_A + off, 0x77777717)?;
        io.write32(REG_RFE_INV_A + off, if b.rfe == 1 { 0x77 } else { 0x02000077 })?;
    }
    io.write32_set(IQK_TX, 1 << 31)?;
    io.write32_clr(IQK_TX, 1 << 31)?;
    io.write32(0x90c, 0x8000)?;
    io.write32(IQK_AGC, 0x0046a890)?;
    page(io, true)?;
    for path in 0..b.paths {
        if tx[usize::from(path)].is_none() {
            continue;
        }
        let off = offset(path);
        io.write32(TONE_TX + off, 0x38008c10)?;
        io.write32(TONE_RX + off, 0x18008c10)?;
        io.write32(TX_PI + off, 0x82140119)?;
    }
    let rx = samples(io, b, Some(&tx))?;
    log::debug!("RTL8812AU IQK channel {} RFE {}: TX {tx:?}, RX {rx:?}", t.center, b.rfe);
    for path in 0..b.paths {
        let off = offset(path);
        let idx = usize::from(path);
        let (x, y) = tx[idx].unwrap_or(IDENTITY);
        page(io, true)?;
        io.write32_mask(0xccc + off, 0x7ff, y)?;
        io.write32_mask(0xcd4 + off, 0x7ff, x)?;
        page(io, false)?;
        let (x, y) = rx[idx].unwrap_or(IDENTITY);
        let (x, y) = (x >> 1, y >> 1);
        let (x, y) = if x >= 0x112 || (0x12..=0x3ee).contains(&y) {
            (0x100, 0)
        } else {
            (x, y)
        };
        io.write32_mask(0xc10 + off, 0x3ff, x)?;
        io.write32_mask(0xc10 + off, 0x03ff0000, y)?;
    }
    Ok(())
}

const IDENTITY: (u32, u32) = (0x200, 0);
type Coefficients = [Option<(u32, u32)>; 2];

fn samples(io: &mut impl RegIo, b: &Board, tx: Option<&Coefficients>) -> Result<Coefficients> {
    let mut result = [None; 2];
    let eligible = tx.map_or([true; 2], |coeffs| coeffs.map(|c| c.is_some()));
    let mut history: [Vec<(i32, i32)>; 2] = Default::default();
    for _ in 0..10 {
        if (0..usize::from(b.paths)).all(|i| !eligible[i] || result[i].is_some()) {
            break;
        }
        if let Some(tx) = tx {
            for path in 0..b.paths {
                let Some((x, y)) = tx[usize::from(path)] else {
                    continue;
                };
                let off = offset(path);
                page(io, false)?;
                io.write32_mask(IQK_TX, 0x03ff8000, x)?;
                io.write32_mask(IQK_TX, 0x7ff, y)?;
                page(io, true)?;
                let pi = match (b.rfe, path) {
                    (1, _) => 0x28161500,
                    (_, 0) => 0x28160cc0,
                    _ => 0x28160ca0,
                };
                io.write32(RX_PI + off, pi)?;
                io.write32(RFE_CTL + off, 0x00300000)?;
                io.write32(RFE_CTL + off, 0x00100000)?;
                io.delay_us(5000);
                io.write32(RX_PI + off, 0x3c000000)?;
                io.write32(RFE_CTL + off, 0)?;
            }
        } else {
            for path in 0..b.paths {
                io.write32(RFE_CTL + offset(path), 0x00100000)?;
            }
            io.write32(0x980, 0xfa000000)?;
            io.write32(0x980, 0xf8000000)?;
            io.delay_us(10000);
            for path in 0..b.paths {
                io.write32(RFE_CTL + offset(path), 0)?;
            }
        }
        for path in 0..b.paths {
            let idx = usize::from(path);
            if !eligible[idx] || result[idx].is_some() {
                continue;
            }
            let mut status = 0;
            for _ in 0..20 {
                status = io.read32(IQK_END[idx])?;
                if status == u32::MAX {
                    return Err(DriverError::Disconnected);
                }
                if status & IQK_READY != 0 {
                    break;
                }
                io.delay_us(1000);
            }
            let (fail, selector) = if tx.is_some() { (RX_FAILED, 6) } else { (TX_FAILED, 2) };
            if status & (IQK_READY | fail) != IQK_READY {
                continue;
            }
            let mut read = |sel: u32| -> Result<i32> {
                io.write32(RFE_CTL + offset(path), sel << 24)?;
                let report = io.read32(IQK_END[idx])?;
                if report == u32::MAX {
                    return Err(DriverError::Disconnected);
                }
                let raw = (report >> 16) & 0x7ff;
                Ok(((raw << 21) as i32) >> 21)
            };
            let (x, y) = (read(selector)?, read(selector + 2)?);
            if let Some(&(old_x, old_y)) = history[idx].iter().find(|&&(old_x, old_y)| {
                x.abs_diff(old_x) < 4 && y.abs_diff(old_y) < 4
            }) {
                result[idx] = Some((
                    ((x + old_x) / 2) as u32 & 0x7ff,
                    ((y + old_y) / 2) as u32 & 0x7ff,
                ));
            } else {
                history[idx].push((x, y));
            }
        }
    }
    for i in 0..usize::from(b.paths) {
        if eligible[i] && result[i].is_none() {
            let path = if i == 0 { 'A' } else { 'B' };
            let phase = if tx.is_some() { "RX" } else { "TX" };
            let valid = history[i].len();
            log::warn!("Path {path} {phase} IQK did not converge ({valid} valid samples in 10 attempts); using identity");
        }
    }
    Ok(result)
}
