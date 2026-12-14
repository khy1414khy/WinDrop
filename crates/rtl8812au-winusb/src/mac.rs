// SPDX-License-Identifier: GPL-2.0-or-later
// Adapted from Linux rtw88. Copyright(c) 2018-2024 Realtek Corporation.
use crate::{
    Chip, DriverError, Result, firmware,
    io::{RegIo, Transport, UsbSpeed},
    regs::*,
    tables,
};

pub(crate) fn reset_8051(io: &mut impl RegIo, chip: Chip) -> Result<()> {
    let wrapper = if chip == Chip::Rtl8812au { 8 } else { 1 };
    io.write8_clr(REG_RSV_CTRL, 2)?;
    io.write8_clr(REG_RSV_CTRL + 1, wrapper)?;
    io.write8_clr(REG_SYS_FUNC_EN + 1, 4)?;
    io.write8_clr(REG_RSV_CTRL, 2)?;
    io.write8_set(REG_RSV_CTRL + 1, wrapper)?;
    io.write8_set(REG_SYS_FUNC_EN + 1, 4)
}
/// Physical bulk OUT indices in VO, VI, BE, BK, management, high order.
pub(crate) fn queues(count: usize) -> Result<[usize; 6]> {
    match count {
        2 => Ok([0, 0, 1, 1, 0, 0]),
        3 => Ok([0, 1, 2, 2, 0, 0]),
        4 => Ok([1, 1, 2, 2, 3, 0]),
        _ => Err(DriverError::Unsupported(format!(
            "{count} bulk OUT endpoints"
        ))),
    }
}

fn warm_reset(io: &mut impl RegIo, chip: Chip) -> Result<()> {
    if io.read8(firmware::MCUFW)? & 0x80 == 0 {
        return Ok(());
    }
    reset_8051(io,chip)?;
    io.write8(firmware::MCUFW, 0)?;
    io.write32_set(REG_FPGA0_XCD_RF_PARA, 1 << 6)?;
    io.write8_clr(REG_SYS_FUNC_EN, 3)?;
    io.write8(REG_RF_CTRL, 0)?;
    io.write16(REG_CR, 0)?;
    io.write8_set(REG_APS_FSMCO + 1, 2)?;
    if !io.check_hw_ready(REG_APS_FSMCO, 1 << 9, 0)? {
        return Err(DriverError::Timeout("warm MAC reset".into()));
    }
    io.write8_set(REG_APS_FSMCO + 1, 1)?;
    io.write8_clr(REG_SYS_FUNC_EN + 1, 0x90)?;
    io.write8_set(REG_SYS_FUNC_EN + 1, 0x90)
}

pub(crate) fn start(io: &mut impl RegIo, chip: Chip, fw: &[u8]) -> Result<()> {
    if chip == Chip::Rtl8812au {
        for port in [REG_RF_CTRL, REG_RF_B_CTRL] {
            io.write8(port, 5)?;
            io.write8(port, 7)?;
        }
    }
    warm_reset(io, chip)?;
    tables::power(io, chip, tables::PowerFlow::On)?;
    io.write16(REG_CR, 0)?;
    io.write16(REG_CR, 0x063f)?;
    if chip == Chip::Rtl8821au && io.read8(REG_SYS_CFG1 + 3)? & 1 != 0 {
        io.write8_set(REG_LDO_SWR_CTRL, 0x40)?;
    }
    let boundary = boundary(chip);
    for page in 0..256u32 {
        let next = if page == boundary - 1 {
            255
        } else if page == 255 {
            boundary
        } else {
            page + 1
        };
        io.write32(REG_LLT_INIT, (1 << 30) | (page << 8) | next)?;
        if !io.check_hw_ready(REG_LLT_INIT, 3 << 30, 0)? {
            return Err(DriverError::Timeout(format!("LLT page {page}")));
        }
    }
    io.write16_set(REG_TXDMA_OFFSET_CHK, 1 << 9)?;
    firmware::download(io, chip, fw)?;
    io.write8(REG_HMETFR, 0xf)
}

fn boundary(chip: Chip) -> u32 {
    if chip == Chip::Rtl8812au { 247 } else { 248 }
}

pub(crate) fn configure(io: &mut impl Transport, chip: Chip) -> Result<()> {
    let n = io.bulk_out_count();
    let queue = queues(n)?;
    let boundary = boundary(chip);
    let dual = chip == Chip::Rtl8812au;
    let high = if dual { 16 } else { 8 };
    let low = if n >= 3 { high } else { 0 };
    let extra = u32::from(!dual && n == 4) * 4;
    let public = boundary - high - low - extra - 1;
    io.write32(REG_RQPN_NPQ, extra << 16)?;
    io.write32(REG_RQPN, (1 << 31) | (public << 16) | (low << 8) | high)?;
    for reg in [
        REG_BCNQ_BDNY,
        REG_MGQ_BDNY,
        REG_WMAC_LBK_BF_HD,
        REG_TRXFF_BNDY,
        REG_DWBCN0_CTRL + 1,
    ] {
        io.write8(reg, boundary as u8)?;
    }
    let mut map = io.read16(REG_TXDMA_PQ_MAP)? & 7;
    for (i, ep) in queue.into_iter().enumerate() {
        map |= (3 - ep as u16) << (4 + i * 2);
    }
    // rtw88 USB v2 low-traffic profile: flush sparse frames promptly.
    io.write16(REG_RXDMA_AGG_PG_TH, 0x0100)?;
    io.write16(REG_TXDMA_PQ_MAP, map | (1 << 2))?;
    if n == 4 {
        io.write8(REG_HIQ_NO_LMT_EN, 0xff)?;
    }
    io.write16(REG_TRXFF_BNDY + 2, 16128 - 128 - 1)?;
    if dual {
        io.write8(REG_PBP, 0x30)?;
    }
    io.write8(REG_RX_DRVINFO_SZ, 4)?;
    io.write32(REG_HIMR0, 0)?;
    io.write32(REG_HIMR1, 0)?;
    // Ad-hoc network type and promiscuous RCR. Keep FCS and Jaguar PHY status.
    io.write32_mask(REG_CR, 0x30000, 1)?;
    io.write32(REG_RCR, 0x9000780f)?;
    for reg in [REG_RXFLTMAP0, REG_RXFLTMAP1, REG_RXFLTMAP2] {
        io.write16(reg, 0xffff)?;
    }
    io.write32(REG_MAR, u32::MAX)?;
    io.write32(REG_MAR + 4, u32::MAX)?;
    for reg in [REG_SPEC_SIFS, REG_MAC_SPEC_SIFS, REG_SIFS, REG_SIFS + 2] {
        io.write16(reg, 0x100a)?;
    }
    io.write16(REG_RETRY_LIMIT, 0x0707)?;
    for (reg, val) in [
        // Keep AIFS and ECWmin. Limit RTL8812AU BE backoff to 63 slots.
        (REG_EDCA_BE_PARAM, if dual { 0x0000642b } else { 0x0000a42b }),
        (REG_EDCA_BK_PARAM, 0xa44f),
        (REG_EDCA_VI_PARAM, 0x005ea324),
        (REG_EDCA_VO_PARAM, 0x002fa226),
    ] {
        io.write32(reg, val)?;
    }
    io.write8(REG_ACKTO, 0x80)?;
    io.write16(REG_BCN_CTRL,0x1010)?;
    io.write32_mask(REG_TBTT_PROHIBIT,0xfffff,0x6404)?;
    io.write8(REG_DRVERLYINT,5)?;
    io.write8(REG_BCNDMATIM,2)?;
    io.write16(REG_BCNTCFG,0x4413)?;
    io.write8(REG_BCN_MAX_ERR,0xff)?;
    let agg = if dual { 1 } else { 6 };
    io.write32_mask(REG_DWBCN0_CTRL, 0xf0, agg)?;
    if !dual {
        io.write8(REG_DWBCN1_CTRL, (agg << 1) as u8)?;
    }
    let burst = match io.usb_speed() {
        UsbSpeed::Super => 0,
        UsbSpeed::High => 1,
        UsbSpeed::Full => 2,
    };
    io.write8(REG_RXDMA_MODE, 0xe | (burst << 4))?;
    io.write8(REG_USB3_RXITV, 1)?;
    io.write16(REG_RXDMA_STATUS, 0x7400)?;
    io.write8(REG_RXDMA_STATUS + 1, 0xf5)?;
    io.write8(REG_AMPDU_MAX_TIME, if dual { 0x70 } else { 0x5e })?;
    io.write32(REG_AMPDU_MAX_LENGTH, u32::MAX)?;
    io.write8(REG_USTIME_TSF, 0x50)?;
    io.write8(REG_USTIME_EDCA, 0x50)?;
    if burst == 0 {
        io.write8_clr(REG_USB_MOD, 0x18)?;
    }
    io.write8(REG_RX_PKT_LIMIT, 0x18)?;
    io.write8(REG_PIFS, 0)?;
    io.write16(REG_MAX_AGGR_NUM, 0x1f1f)?;
    io.write8_set(REG_RSV_CTRL, 0x60)?;
    io.write8_set(REG_SINGLE_AMPDU_CTRL,0x80)?;
    if dual{io.write8_clr(REG_FWHW_TXQ_CTRL,0x80)?;}else{
        io.write8(REG_FWHW_TXQ_CTRL,0x80)?;
        io.write32(REG_FAST_EDCA_CTRL,0x03087777)?;
    }
    io.write8_set(REG_CR, 0xc0)?;
    io.write8(REG_HWSEQ_CTRL, 0xff)?;
    io.write32(REG_BAR_MODE_CTRL, 0x0201ffff)?;
    io.write8(REG_NAV_CTRL+2,0)?;
    io.write8_clr(REG_GPIO_MUXCFG,0x20)?;
    io.write8_clr(REG_QUEUE_CTRL,8)?;
    io.write8(REG_FWHW_TXQ_CTRL+1,0xf)?;
    io.write8(REG_EARLY_MODE_CONTROL+3,1)?;
    io.write16(REG_TX_RPT_TIME,0x3df0)?;
    io.write8(REG_SYS_SDIO_CTRL,0)?;
    io.write8(REG_ACLK_MON,0)?;
    io.write8(REG_USB_HRPWM,0)?;
    io.write32_set(REG_FWHW_TXQ_CTRL,1<<12)?;
    io.write8(REG_TXPAUSE, 0)
}
pub(crate) fn stop(io: &mut impl Transport, chip: Chip) -> Result<()> {
    if matches!(io.read8(REG_CR)?,0|0xea|0xff){return Ok(())}
    if io.usb_speed()==UsbSpeed::Super{io.write8_set(REG_USB_MOD,0x18)?;}
    io.write32(REG_HISR0,u32::MAX)?;
    io.write32(REG_HISR1,u32::MAX)?;
    io.write32(REG_HIMR0,0)?;
    io.write32(REG_HIMR1,0)?;
    let fsm=io.read16(REG_APS_FSMCO)?;
    io.write16(REG_APS_FSMCO,fsm & !0x8000)?;
    io.write8_clr(REG_TX_RPT_CTRL,2)?;
    io.write8(REG_CR, 0)?;
    tables::power(io,chip,tables::PowerFlow::Lps)?;
    if io.read8(firmware::MCUFW)? &0x80!=0{reset_8051(io,chip)?;}
    io.write8_clr(REG_SYS_FUNC_EN + 1, 4)?;
    io.write8(firmware::MCUFW, 0)?;
    tables::power(io, chip, tables::PowerFlow::Off)?;
    if fsm&0x8000!=0{io.write16_set(REG_APS_FSMCO,0x8000)?;}
    Ok(())
}
