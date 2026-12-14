//! RTL8821C path A initialization and tuning from rtw88 rtw8821c.c and phy.c.

use radio_phy::ChannelWidth::{self, Bw20, Bw40, Bw80};

use crate::efuse::Efuse;
use crate::error::{DriverError, Result};
use crate::io::RegIo;
use crate::mac;
use crate::regs::*;
use crate::tables::{Block, DrvCond, Rtw8821cTables, resolve};

pub fn read_rf(io: &mut impl RegIo, addr: u8, mask: u32) -> Result<u32> {
    let mask = mask & RFREG_MASK;
    if mask == 0 {
        return Err(DriverError::Unsupported("empty RF register mask".into()));
    }
    let raw = io.read32(RF_BASE_ADDR + u16::from(addr) * 4)?;
    if raw == u32::MAX {
        return Err(DriverError::Transfer(format!(
            "RF path A unavailable at register 0x{addr:02X}"
        )));
    }
    Ok((raw & mask) >> mask.trailing_zeros())
}

pub fn write_rf(io: &mut impl RegIo, addr: u8, mask: u32, value: u32) -> Result<()> {
    let mask = mask & RFREG_MASK;
    if mask == 0 {
        return Err(DriverError::Unsupported("empty RF register mask".into()));
    }
    let data = if mask == RFREG_MASK {
        value & RFREG_MASK
    } else {
        let old = read_rf(io, addr, RFREG_MASK)?;
        (old & !mask) | ((value << mask.trailing_zeros()) & mask)
    };
    io.write32(RF_SIPI_ADDR, (u32::from(addr) << 20) | data)?;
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

pub fn apply_rf_table(io: &mut impl RegIo, blocks: &[Block], cond: &DrvCond) -> Result<()> {
    for (addr, data) in resolve(blocks, cond) {
        match addr {
            0xFFE => io.delay_us(50_000),
            0xFE => io.delay_us(100),
            _ => {
                write_rf(io, addr as u8, RFREG_MASK, data)?;
                io.delay_us(1);
            }
        }
    }
    Ok(())
}

// Preserve the board's normal CCK filter when switching away from channel 14.
#[derive(Clone, Copy)]
pub(crate) struct CckFilter([u32; 3]);

pub(crate) fn init_bb_rf(
    io: &mut impl RegIo,
    tables: &Rtw8821cTables,
    cond: &DrvCond,
    efuse: &Efuse,
) -> Result<CckFilter> {
    let reset = BIT_FEN_BB_RSTB | BIT_FEN_BB_GLB_RST;
    io.write8_set(REG_SYS_FUNC_EN, 1 << 6)?;
    io.write8_set(REG_SYS_FUNC_EN, reset)?;
    io.write8_clr(REG_SYS_FUNC_EN, reset)?;
    io.write8_set(REG_SYS_FUNC_EN, reset)?;
    for reg in [REG_RF_CTRL, REG_WLRF1 + 3] {
        io.write8(reg, BIT_RF_EN | BIT_RF_RSTB | BIT_RF_SDM_RSTB)?;
        io.delay_us(10);
    }
    io.write32_clr(REG_RXPSEL, BIT_RX_PSEL_RST)?;
    for (reg, value) in resolve(&tables.mac, cond) {
        io.write8(reg as u16, value as u8)?;
    }
    apply_bb_table(io, &tables.bb, cond)?;
    apply_agc_table(io, &tables.agc, cond)?;
    if matches!(efuse.rfe_option, 2 | 4) {
        apply_agc_table(io, &tables.agc_btg_type2, cond)?;
    }
    apply_rf_table(io, &tables.rf_a, cond)?;
    io.write32_mask(REG_AFE_CTRL1, 0x7e00_0000, efuse.crystal_cap.into())?;
    io.write32_mask(0x28, 0x7e, efuse.crystal_cap.into())?;
    io.write32_clr(REG_RXDESC, bit(18) | bit(22))?;
    io.write32_set(REG_RXPSEL, BIT_RX_PSEL_RST)?;
    io.write32(0x1c94, 0xafff_afff)?;
    // rtw8821c_coex_cfg_ant_switch selects BB software control on BTG boards.
    if matches!(efuse.rfe_option, 2 | 4) {
        io.write32_clr(REG_LED_CFG, bit(23))?;
        io.write32_set(REG_LED_CFG, bit(24))?;
        io.write8(REG_RFE_CTRL8, 0x77)?;
        set_ant_switch(io, efuse.rfe_option, true)?;
        io.write8_set(REG_CTRL_TYPE, (1 << 5) | (1 << 4))?;
    }
    Ok(CckFilter([
        io.read32(REG_TXSF2)?,
        io.read32(REG_TXSF6)?,
        io.read32(REG_TXFILTER)?,
    ]))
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
        Ok(Self {
            primary: channel,
            center,
            width,
            primary_idx,
        })
    }
}

pub(crate) fn tune(io: &mut impl RegIo, t: Tuning, filter: CckFilter, efuse: &Efuse) -> Result<()> {
    let ch = t.center;
    let two_g = ch <= 14;
    io.write32_mask(REG_RXPSEL, bit(28), two_g.into())?;
    io.write8_mask(REG_CCK_CHECK, BIT_CHECK_CCK_EN, (!two_g).into())?;
    io.write32_mask(REG_ENTXCCK, bit(18), (!two_g).into())?;
    io.write32_mask(REG_RXCCAMSK, 0xfc00, 15)?;
    let (band, clock) = match ch {
        1..=14 => (0, 0x96a),
        36..=48 => (1, 0x494),
        52..=64 => (1, 0x453),
        100..=116 => (2, 0x452),
        118..=144 => (2, 0x412),
        _ => (3, 0x412),
    };
    io.write32_mask(REG_TXSCALE_A, 0xf00, band)?;
    io.write32_mask(REG_CLKTRK, 0x1ffe0000, clock)?;
    if two_g {
        set_cck_filter(io, t, filter, efuse.country == *b"CN")?;
    }
    let (bw, keep, clocks) = match t.width {
        Bw20 => (0, 0xffcffc00, 0x10010000),
        Bw40 => (1, 0xff3ff300, 0x20020000),
        Bw80 => (2, 0xfcffcf00, 0x40040000),
    };
    if t.width == Bw40 {
        io.write32_mask(REG_RXSB, bit(4), (t.primary_idx == 1).into())?;
    }
    let adc = (io.read32(REG_ADCCLK)? & keep) | clocks | u32::from(t.primary_idx) << 2 | u32::from(bw);
    io.write32(REG_ADCCLK, adc)?;
    io.write32_set(REG_ADC160, bit(30))?;
    let swing = efuse.bb_swing[usize::from(!two_g)];
    let gain = [0x200, 0x16a, 0x101, 0xb6]
        .get(usize::from(swing / 3))
        .copied()
        .unwrap_or(0x200);
    io.write32_mask(REG_TXSCALE_A, 0xffe00000, if swing <= 9 { gain } else { 0x200 })?;
    mac::set_channel_mac(io, ch, bw, t.primary_idx)?;
    set_channel_rf(io, t, efuse)?;
    io.write32_mask(REG_ACBB0, 0x30000000, 2)?;
    io.write32_mask(REG_ACBBRXFIR, 0x30000000, if t.width == Bw80 { 1 } else { 2 })?;
    io.write32_mask(REG_TXDFIR, bit(31), (t.width == Bw20).into())?;
    io.write32_mask(REG_CHFIR, bit(31), (t.width == Bw80).into())?;
    crate::power::program(io, efuse, t.primary, ch, t.width)
}

fn set_cck_filter(io: &mut impl RegIo, t: Tuning, filter: CckFilter, srrc: bool) -> Result<()> {
    let edge = srrc && (t.center == 13 || (t.center == 11 && t.width == Bw40));
    let [sf2, sf6, tx] = if t.center == 14 {
        [0xb81c, 0, 0x3667]
    } else if edge {
        [0x64b80c1c, 0x8810, 0x01235667]
    } else {
        filter.0
    };
    io.write32(REG_TXSF2, sf2)?;
    io.write32_mask(REG_TXSF6, 0xffff, sf6 & 0xffff)?;
    io.write32(REG_TXFILTER, tx)?;
    if srrc {
        io.write32_mask(0xa20, 0xffff0000, if edge { 0xf8fe } else { 0xe82c })?;
        write_rf(io, 0xee, RFREG_MASK, 2)?;
        for (index, value) in [(0x1e, 0x27), (0x1c, 0x27), (0x0e, 0x29), (0x0c, 0x26)] {
            write_rf(io, RF_LUTWA, RFREG_MASK, index)?;
            write_rf(io, RF_LUTWD0, RFREG_MASK, if edge { value } else { 0 })?;
        }
        write_rf(io, 0xee, RFREG_MASK, 0)?;
    }
    Ok(())
}

/// DPDT selector (`REG_RFE_CTRL8[31:28]`) as programmed by rtw88 `rtw8821c_coex_cfg_ant_switch`
/// for BB software control: WLG = 2 and WLA = 1 on RFE 2; RFE 4 (aux antenna) inverts the polarity.
/// A fixed WLG selector leaves the 5 GHz LNA disconnected, so every band switch must update it.
pub(crate) fn ant_switch_selector(rfe_option: u8, two_g: bool) -> u32 {
    let inverse = rfe_option == 4;
    if two_g != inverse { 2 } else { 1 }
}

fn set_ant_switch(io: &mut impl RegIo, rfe_option: u8, two_g: bool) -> Result<()> {
    io.write32_mask(REG_RFE_CTRL8, 0xf000_0000, ant_switch_selector(rfe_option, two_g))
}

fn set_channel_rf(io: &mut impl RegIo, t: Tuning, efuse: &Efuse) -> Result<()> {
    let ch = t.center;
    let old = read_rf(io, RF_CFGCH, RFREG_MASK)?;
    let band = if ch <= 14 { 0 } else { bit(16) | bit(8) };
    let rfsi = match ch {
        100..=140 => bit(17),
        141.. => bit(18),
        _ => 0,
    };
    let bw = match t.width {
        Bw20 => 3,
        Bw40 => 2,
        Bw80 => 1,
    };
    let rf18 = (old & !0x70fff) | band | rfsi | bw << 10 | u32::from(ch);

    io.write32_set(REG_CPU_DMEM_CON, bit(16))?;
    io.write32_set(0x0000, bit(26))?;
    let switch = if ch <= 14 {
        let btg = matches!(efuse.rfe_option, 2 | 4);
        io.write32_mask(0xa84, 0xff0000, if btg { 0x0e } else { 0x12 })?;
        io.write32_mask(REG_ENTXCCK, 0xffff, if btg { 0xfc84 } else { 0x7532 })?;
        if btg { bit(16) } else { bit(20) | bit(21) | bit(22) }
    } else {
        bit(20) | bit(22) | bit(23)
    };
    let flags = bit(16) | bit(18) | bit(20) | bit(21) | bit(22) | bit(23);
    let control = io.read32(REG_RFECTL)?;
    io.write32(REG_RFECTL, (control & !flags) | switch)?;
    if matches!(efuse.rfe_option, 2 | 4) {
        set_ant_switch(io, efuse.rfe_option, ch <= 14)?;
    }
    write_rf(io, RF_LUTDBG, bit(6), (ch <= 14).into())?;
    if ch <= 14 {
        write_rf(io, 0x64, 0xf, 0xf)?;
    }
    write_rf(io, RF_CFGCH, RFREG_MASK, rf18)?;
    write_rf(io, RF_XTALX2, bit(19), 0)?;
    write_rf(io, RF_XTALX2, bit(19), 1)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::io::mock::{MockDevice, put32};

    pub(crate) fn mirror_rf(mem: &mut std::collections::HashMap<u16, u8>, addr: u16, data: &[u8]) {
        if addr == RF_SIPI_ADDR {
            let word = u32::from_le_bytes(data.try_into().unwrap());
            put32(mem, RF_BASE_ADDR + 4 * ((word >> 20) as u16), word & RFREG_MASK);
        }
    }

    #[test]
    fn channel_and_width_program_the_primary_subchannel_and_one_rf_path() {
        let mut io = MockDevice::new();
        io.hook = Some(Box::new(mirror_rf));
        let e = Efuse::parse(&[0; 512]).unwrap();
        let filter = CckFilter([1, 2, 3]);
        for (primary, width, center, data_sc, rf18) in [
            (6, Bw20, 6, 0, 0xc06),
            (6, Bw40, 8, 2, 0x808),
            (36, Bw80, 42, 0xa4, 0x1052a),
            (40, Bw80, 42, 0xa2, 0x1052a),
            (44, Bw80, 42, 0x91, 0x1052a),
            (48, Bw80, 42, 0x93, 0x1052a),
            (100, Bw40, 102, 2, 0x30966),
            (144, Bw20, 144, 0, 0x50d90),
            (149, Bw80, 155, 0xa4, 0x5059b),
            (14, Bw20, 14, 0, 0xc0e),
            (1, Bw20, 1, 0, 0xc01),
        ] {
            let t = Tuning::new(primary, width).unwrap();
            assert_eq!(t.center, center);
            tune(&mut io, t, filter, &e).unwrap();
            assert_eq!(io.get32(RF_BASE_ADDR + 4 * u16::from(RF_CFGCH)), rf18);
            assert_eq!(io.get8(REG_DATA_SC), data_sc);
            assert_eq!(io.get32(REG_CHFIR) >> 31, u32::from(width == Bw80));
            if center <= 14 {
                assert_eq!(io.get32(REG_TXSF2), if center == 14 { 0xb81c } else { 1 });
            }
        }
        for (ch, width) in [(0, Bw20), (6, Bw80), (14, Bw40), (38, Bw20), (68, Bw20), (165, Bw40)] {
            assert!(Tuning::new(ch, width).is_err());
        }
        assert!(io.writes_to(0xe90).is_empty());
    }
}
