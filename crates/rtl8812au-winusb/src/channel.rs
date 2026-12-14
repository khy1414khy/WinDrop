// SPDX-License-Identifier: GPL-2.0-or-later
// Adapted from Linux rtw88. Copyright(c) 2018-2024 Realtek Corporation.
use crate::{DriverError, Result};
use radio_phy::ChannelWidth::{self, Bw20, Bw40, Bw80};
#[derive(Debug, Clone, Copy)]
pub(crate) struct Tuning {
    pub(crate) primary: u8,
    pub(crate) center: u8,
    pub(crate) width: ChannelWidth,
    pub(crate) primary_idx: u8,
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
        Ok(Self {
            primary: channel,
            center,
            width,
            primary_idx,
        })
    }
}

use crate::{Chip, efuse::Board, io::RegIo, regs::*};

impl Tuning {
    pub(crate) fn sidebands(self) -> u8 {
        let upper = matches!(self.primary_idx, 1 | 3);
        let sc40 = if self.width != Bw80 {
            0
        } else if upper {
            9
        } else {
            10
        };
        sc40 << 4 | self.primary_idx
    }
}

fn front_end(io: &mut impl RegIo, b: &Board, five: bool) -> Result<()> {
    let bt = b.amps & 16 != 0;
    if b.chip == Chip::Rtl8821au {
        if !bt {
            io.write32_clr(REG_LED_CFG, 1 << 23)?;
            io.write32_set(REG_LED_CFG, 1 << 24)?;
            io.write32_mask(REG_RFE_INV_A, 0xff, 0x77)?;
            io.write32_mask(REG_RFE_INV_A, 3 << 28, if five { 2 } else { 1 })?;
        }
        let lna = !five && b.amps & 1 != 0;
        io.write32_mask(REG_RFE_PINMUX_A, 0xf000, if five { 5 } else { 7 })?;
        io.write32_mask(REG_RFE_PINMUX_A, 0xf0, if five { 4 } else { 7 })?;
        io.write32_mask(REG_RFE_INV_A, (1 << 20) | (1 << 22), u32::from(lna))?;
        for mask in [7, 0x700] {
            io.write32_mask(REG_RFE_PINMUX_A, mask, if lna { 2 } else { 7 })?;
        }
        return io.write32_mask(REG_TXSCALE_A, 0xf00, u32::from(five));
    }
    let (pin, inv) = match (b.rfe, five) {
        (0..=2, false) => (0x77777777, 0),
        (3, false) => (0x54337770, 0x10),
        (4, false) => (0x77777777, 1),
        (0, true) => (0x77337717, 0x10),
        (1, true) => (0x77337717, 0),
        (2 | 4, true) => (0x77337777, 0x10),
        (3, true) => (0x54337717, 0x10),
        (5, false) => (0x77777777, 0),
        (5, true) => (0x77337777, 0x10),
        (6, false) => (0x07772770, 0),
        (6, true) => (0x07737717, 0),
        _ => return Err(DriverError::Unsupported(format!("RFE profile {}", b.rfe))),
    };
    for (port, invport) in [
        (REG_RFE_PINMUX_A, REG_RFE_INV_A),
        (REG_RFE_PINMUX_B, REG_RFE_INV_B),
    ] {
        if b.rfe == 5 && port == REG_RFE_PINMUX_A {
            io.write8(port + 2, if five { 0x33 } else { 0x77 })?;
            io.write8_mask(invport + 3, 1, u8::from(five))?;
        } else if b.rfe == 1 && bt && port == REG_RFE_PINMUX_A {
            io.write32_mask(port, 0xffffff, pin & 0xffffff)?;
            io.write32_mask(invport, 0x33f00000, 0)?;
        } else {
            io.write32(port, pin)?;
            if b.rfe == 6 {
                io.write32(invport, 0x77)?;
            } else {
                io.write32_mask(invport, 0x3ff00000, inv)?;
            }
        }
    }
    if b.rfe == 3 {
        io.write32_mask(REG_ANTSEL_SW, 0x303, 1)?;
    }
    Ok(())
}

pub(crate) fn read_rf(io: &mut impl RegIo, b: &Board, path: u8, addr: u8) -> Result<u32> {
    // Changing CCA changes RF mode register 0 itself.
    // IQK can already have CCA disabled across several RF reads.
    let mut restore_cca = false;
    if addr != 0 && b.chip == Chip::Rtl8812au && b.cut != 2 {
        let cca = io.read32(REG_CCA2ND)?;
        if cca & 8 == 0 {
            io.write32(REG_CCA2ND, cca | 8)?;
            restore_cca = true;
        }
    }
    let value = (|| {
        let pi = io.read32(if path == 0 {
            REG_3WIRE_SWA
        } else {
            REG_3WIRE_SWB
        })? & 4
            != 0;
        io.write32_mask(REG_HSSI_READ, 0xff, u32::from(addr))?;
        if b.chip == Chip::Rtl8821au || b.cut == 2 {
            io.delay_us(20);
        }
        let reg = match (path, pi) {
            (0, true) => REG_PI_READ_A,
            (0, false) => REG_SI_READ_A,
            (_, true) => REG_PI_READ_B,
            (_, false) => REG_SI_READ_B,
        };
        let value = io.read32(reg)?;
        if value == u32::MAX {
            return Err(DriverError::Disconnected);
        }
        Ok(value & 0xfffff)
    })();
    if restore_cca {
        io.write32_clr(REG_CCA2ND, 8)?;
    }
    value
}

pub(crate) fn tune(io: &mut impl RegIo, b: &Board, t: Tuning) -> Result<()> {
    let five = t.center > 14;
    front_end(io, b, five)?;
    io.write32_set(REG_RXPSEL, 3 << 28)?;
    io.write8_mask(REG_CCK_CHECK, 0x80, u8::from(five))?;
    if b.chip == Chip::Rtl8812au {
        io.write32_mask(REG_BWINDICATION, 3, if five { 2 } else { 1 })?;
        io.write32_mask(REG_PDMFTH, 0x3e000, if five { 0x15 } else { 0x17 })?;
        io.write32_mask(
            REG_PDMFTH,
            0xe,
            if !five && t.width == Bw20 && b.paths == 1 && b.amps & 1 == 0 {
                2
            } else {
                4
            },
        )?;
        io.write32_mask(REG_CCASEL, 3, u32::from(five))?;
    }
    io.write32_mask(REG_TXPSEL, 0xf0, u32::from(!five))?;
    io.write32_mask(REG_CCK_RX, 0xf000000, if five { 15 } else { 1 })?;
    io.write32_mask(REG_RRSR, 0xfffff, if five { 0x150 } else { 0x15f })?;
    let fc = match t.center {
        36..=48 => 0x494,
        50..=64 => 0x453,
        100..=116 => 0x452,
        118.. => 0x412,
        _ => 0x96a,
    };
    io.write32_mask(REG_CLKTRK, 0x1ffe0000, fc)?;
    let (mode, rf_bw) = match t.width {
        Bw20 => (0, 3),
        Bw40 => (1, 1),
        Bw80 => (2, 0),
    };
    let ctl = io.read16(REG_WMAC_TRXPTCL_CTL)?;
    io.write16(REG_WMAC_TRXPTCL_CTL, (ctl & !0x180) | (mode << 7))?;
    io.write8(REG_DATA_SC, t.sidebands())?;
    io.write32_mask(REG_ADCCLK, 0x003003c3, 0x00300200 + u32::from(mode))?;
    io.write32_mask(REG_ADC160, 1 << 30, u32::from(mode == 2))?;
    if mode > 0 {
        io.write32_mask(REG_ADCCLK, 0x3c, u32::from(t.primary_idx))?;
        io.write32_mask(REG_CCA2ND, 0xf0000000, u32::from(t.primary_idx))?;
    }
    if mode == 1 {
        io.write32_mask(REG_RXSB, 16, u32::from(t.primary_idx == 1))?;
    }
    let pk = if mode > 0 && io.read8(REG_BWINDICATION + 3)? & 4 != 0 {
        7 - u32::from(mode)
    } else {
        9 - u32::from(b.paths) - u32::from(mode == 2)
    };
    io.write32_mask(REG_L1PKTH, 0x03c00000, pk)?;
    if b.chip == Chip::Rtl8812au {
        let spur20 = mode == 0 && matches!(t.center, 13 | 14);
        if b.cut == 2 {
            let spur40 = mode == 1 && t.center == 11;
            io.write32_mask(REG_ADCCLK, 0xc00, if spur40 { 3 } else { 2 })?;
            if spur20 || (!spur40 && mode != 2) {
                io.write32_mask(REG_ADCCLK, 0x300, if spur20 { 3 } else { 2 })?;
            }
            if mode != 2 {
                io.write32_mask(REG_ADC160, 1 << 30, u32::from(spur20 || spur40))?;
            }
        } else if !five {
            io.write32_mask(REG_ADCCLK, 0x300, if spur20 { 3 } else { 2 })?;
        }
    }
    let band = match t.center {
        36..=64 => 0x101,
        100..=140 => 0x301,
        141.. => 0x501,
        _ => 0,
    };
    for path in 0..b.paths {
        let swing = (b.swing[usize::from(five)] >> (2 * path)) & 3;
        io.write32_mask(
            if path == 0 {
                REG_TXSCALE_A
            } else {
                REG_TXSCALE_B
            },
            0xffe00000,
            [0x200, 0x16a, 0x101, 0xb6][usize::from(swing)],
        )?;
        let old = read_rf(io, b, path, 0x18)?;
        let cfg = (old & !0x70fff) | (band << 8) | (rf_bw << 10) | u32::from(t.center);
        io.write32(
            if path == 0 {
                REG_LSSI_WRITE_A
            } else {
                REG_LSSI_WRITE_B
            },
            (0x18 << 20) | cfg,
        )?;
        io.delay_us(13);
    }
    crate::tables::band_agc(io,b,t.center)?;
    crate::power_index::program(io, b, t)
}
