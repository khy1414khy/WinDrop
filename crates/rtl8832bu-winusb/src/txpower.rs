//! RTL8852B power reference, per-rate targets and AX limit pages.
use crate::{phy::{BB, Channel, write_rf}, regs::*, usb::Io, Result};
use radio_phy::ChannelWidth;

mod tables { include!("tables/tx_limits.rs"); }

pub(crate) struct Trims {
    pub thermal: [u8; 2],
    pub pa_bias: [u8; 2],
}

pub(crate) fn initialize(io: &mut dyn Io, trims: Trims) -> Result<()> {
    // rtw8852bx_bb_sethw clears per-MACID power overrides after BB initialization.
    for addr in (0xd36c..=0xd568).step_by(4) {
        io.write(addr, 4, 0)?;
    }
    for addr in [0x0d7c, 0x2d7c] {
        io.field(BB+addr, 1<<1, 0)?;
    }
    for path in 0..2 {
        let thermal = trims.thermal[path];
        if thermal != 0xff {
            write_rf(io, path as u32, RR_TM2, RR_TM2_OFF,
                     u32::from(((thermal & 1) << 3) | ((thermal & 0x1f) >> 1)))?;
        }
        let bias = trims.pa_bias[path];
        if bias != 0xff {
            write_rf(io, path as u32, RR_BIASA, RR_BIASA_TXG, u32::from(bias & 15))?;
            write_rf(io, path as u32, RR_BIASA, RR_BIASA_TXA, u32::from(bias >> 4))?;
        }
    }
    io.write(R_AX_PWR_UL_CTRL2, 4, 0x07763333)?;
    io.write(R_AX_PWR_COEXT_CTRL, 4, 0x01ebf000)?;
    io.write(R_AX_PWR_UL_CTRL0, 4, 0x0002f8ff)?;
    io.field(R_AX_PWR_UL_TB_CTRL, 1<<31, 1)?;
    io.field(R_AX_PWR_UL_TB_1T, 0x1f, 0)?;
    io.field(R_AX_PWR_UL_TB_2T, 0x1f, 0x1d)?;
    io.field(R_AX_PWR_RATE_CTRL, 0x0fff_fc00, 0)?;
    // Zero reference and path offset, base CW 0x27, TSSI at 16 dBm = 0x12c.
    let reference = ((0x12c - 16 * 8) << 18) | ((0x27 * 8) << 9);
    for addr in [0x5804, 0x5808, 0x7804, 0x7808] {
        io.field(BB + addr, 0x07ff_ffff, reference)?;
    }
    // Both bands have identical defaults in rtw89_8852b_txpwr_byrate.
    // Each target byte is converted from quarter-dBm to half-dBm.
    for (i, value) in [0x28282828,0x28282828,0x24262828,
                       0x28282828,0x22242628,0x1a1c1e20,0x28282828,
                       0x28282828,0x22242628,0x1a1c1e20,0x28282828].into_iter().enumerate() {
        io.write(R_AX_PWR_BY_RATE_TABLE0 + 4*i as u32, 4, value)?;
    }
    io.field(R_AX_PWR_RATE_OFST_CTRL, 0x000f_ffff, 0)
}

fn index(ch: u8) -> usize {
    usize::from(match ch {
        1..=14 => ch-1,
        36..=64 => (ch-36)/2,
        100..=144 => 15+(ch-100)/2,
        149..=177 => 38+(ch-149)/2,
        _ => unreachable!("channel already validated"),
    })
}

pub(crate) fn set_limits(io: &mut dyn Io, ch: Channel) -> Result<()> {
    use tables::*;
    let is_2g = ch.primary <= 14;
    if is_2g {
        let dfir = if ch.center == 14 {
            [0x023b13ff,0x001c42de,0x00fdb0ad,0x00f60f6e,0x00fd8f92,0x0602d011,0x0001c02c,0x00fff00a]
        } else {
            [0x023d23ff,0x0029b354,0x000fc1c8,0x00fdb053,0x00f86f9a,0x06faef92,0x00fe5fcc,0x00ffdff5]
        };
        for (i, value) in dfir.into_iter().enumerate() {
            io.write(BB+R_TXFIR0+4*i as u32,4,value)?;
        }
    }
    io.field(BB+0x4494, 3<<24, 0)?;
    let count = match ch.width {
        ChannelWidth::Bw20 => 1usize, ChannelWidth::Bw40 => 2, ChannelWidth::Bw80 => 4,
    };
    let first = ch.center - 2*(count as u8-1);
    for ntx in 0..2 {
        let limit = |bw: usize, rs: usize, bf: usize, subch| {
            if is_2g { LIMIT_2G[LIMIT_2G_INDEX[bw][ntx][rs][bf]][index(subch)] }
            else { LIMIT_5G[LIMIT_5G_INDEX[bw][ntx][rs][bf]][index(subch)] }
        };
        let mut page = [0;40];
        let mut ru_page = [0;24];
        for bf in 0..2 {
            if count <= 2 {
                page[bf] = limit(0,0,bf,first);
                page[2+bf] = limit(1,0,bf,ch.center);
            }
            page[4+bf] = limit(0,1,bf,ch.primary);
            for i in 0..count {
                page[6+2*i+bf] = limit(0,2,bf,first+4*i as u8);
            }
            for i in 0..count/2 {
                page[22+2*i+bf] = limit(1,2,bf,first+2+8*i as u8);
            }
            if count == 4 {
                page[30+bf] = limit(2,2,bf,ch.center);
                page[36+bf] = page[22+bf].min(page[24+bf]);
            }
        }
        for ru in 0..3 {
            for i in 0..count {
                let idx = index(first+4*i as u8);
                ru_page[8*ru+i] = if is_2g {RU_2G[RU_2G_INDEX[ru][ntx]][idx]}
                                    else {RU_5G[RU_5G_INDEX[ru][ntx]][idx]};
            }
        }
        for (base, bytes) in [(R_AX_PWR_LMT_TABLE0, &page[..]), (R_AX_PWR_RU_LMT_TABLE0, &ru_page[..])] {
            let addr = base + (ntx*bytes.len()) as u32;
            for (i, word) in bytes.as_chunks::<4>().0.iter().enumerate() {
                io.write(addr + 4*i as u32, 4, u32::from_le_bytes(*word))?;
            }
        }
    }
    Ok(())
}
