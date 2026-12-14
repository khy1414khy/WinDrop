//! MAC 전원/TRX/FIFO 초기화 (rtw88 `mac.c`, rtw8822b.c `rtw8822b_mac_init`, usb.c interface cfg).

use crate::error::{DriverError, Result};
use crate::io::{RegIo, Transport, UsbSpeed};
use crate::regs::*;
use crate::tables::{PwrBase, PwrCmdKind, PwrSubSeq};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DmaMapping {
    Extra = 0,
    Low = 1,
    Normal = 2,
    High = 3,
}

/// `struct rtw_rqpn`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Rqpn {
    pub vo: DmaMapping,
    pub vi: DmaMapping,
    pub be: DmaMapping,
    pub bk: DmaMapping,
    pub mg: DmaMapping,
    pub hi: DmaMapping,
}

/// `rqpn_table_8822b[bulkout_num]` (USB 2~4 EP).
pub fn rqpn_for(bulkout_num: usize) -> Result<Rqpn> {
    use DmaMapping::*;
    let r = |vo, vi, be, bk, mg, hi| Rqpn { vo, vi, be, bk, mg, hi };
    match bulkout_num {
        2 => Ok(r(Normal, Normal, Normal, High, High, High)),
        3 => Ok(r(Normal, Normal, Low, Low, High, High)),
        4 => Ok(r(Normal, Normal, Low, Low, Extra, High)),
        n => Err(DriverError::Unsupported(format!("{n} bulk OUT endpoints (need 2..=4)"))),
    }
}

/// `page_table_8822b[bulkout_num]`: (hq, nq, lq, exq, gapq).
pub fn page_table_for(bulkout_num: usize) -> Result<[u16; 5]> {
    match bulkout_num {
        2 => Ok([64, 64, 0, 0, 1]),
        3 => Ok([64, 64, 64, 0, 1]),
        4 => Ok([64, 64, 64, 64, 1]),
        n => Err(DriverError::Unsupported(format!("{n} bulk OUT endpoints"))),
    }
}

/// `rtw_set_trx_fifo_info` 결과.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FifoConf {
    pub txff_pg_num: u16,
    pub rsvd_boundary: u16,
    pub acq_pg_num: u16,
    pub rsvd_h2cq_addr: u16,
}

pub fn fifo_conf() -> FifoConf {
    let txff = (TXFF_SIZE / TX_PAGE_SIZE) as u16;
    let rsvd = RSVD_DRV_PG_NUM + RSVD_PG_H2C_EXTRAINFO_NUM + RSVD_PG_H2C_STATICINFO_NUM + RSVD_PG_H2CQ_NUM
        + RSVD_PG_FW_TXBUF_NUM;
    let h2cq = txff - RSVD_PG_FW_TXBUF_NUM - RSVD_PG_H2CQ_NUM;
    FifoConf { txff_pg_num: txff, rsvd_boundary: txff - rsvd, acq_pg_num: txff - rsvd, rsvd_h2cq_addr: h2cq }
}

/// `cut_version_to_mask`.
pub fn cut_mask(cut: u8) -> u8 {
    1u8 << (cut + 1).min(7)
}

/// `rtw_pwr_seq_parser` (USB intf mask).
pub fn run_pwr_seq<T: RegIo>(io: &mut T, flow: &[PwrSubSeq], cut: u8) -> Result<()> {
    let cmask = cut_mask(cut);
    const INTF_USB: u8 = 1 << 1;
    for sub in flow {
        for c in &sub.cmds {
            if c.cmd == PwrCmdKind::End {
                break;
            }
            if c.intf_mask & INTF_USB == 0 || c.cut_mask & cmask == 0 {
                continue;
            }
            if c.base == PwrBase::Sdio {
                continue; // USB 에서는 SDIO-local 주소가 선택되지 않는다
            }
            match c.cmd {
                PwrCmdKind::Write => {
                    let v = io.read8(c.offset)?;
                    io.write8(c.offset, (v & !c.mask) | (c.value & c.mask))?;
                }
                PwrCmdKind::Poll => {
                    let target = c.value & c.mask;
                    let mut ok = false;
                    for _ in 0..5000 {
                        if io.read8(c.offset)? & c.mask == target {
                            ok = true;
                            break;
                        }
                        io.delay_us(50);
                    }
                    if !ok {
                        return Err(DriverError::Timeout(format!(
                            "{}: poll 0x{:04X} mask 0x{:02X} value 0x{:02X}",
                            sub.name, c.offset, c.mask, c.value
                        )));
                    }
                }
                PwrCmdKind::Delay => io.delay_us(if c.value == 0 { c.offset as u32 } else { c.offset as u32 * 1000 }),
                PwrCmdKind::Read | PwrCmdKind::End => {}
            }
        }
    }
    Ok(())
}

/// `rtw_mac_pre_system_cfg` (USB, 3081).
pub fn pre_system_cfg<T: RegIo>(io: &mut T) -> Result<()> {
    io.write8(REG_RSV_CTRL, 0)?;
    io.write32_set(REG_PAD_CTRL1, BIT_PAPE_WLBT_SEL | BIT_LNAON_WLBT_SEL)?;
    io.write32_clr(REG_LED_CFG, BIT_PAPE_SEL_EN | BIT_LNAON_SEL_EN)?;
    io.write32_set(REG_GPIO_MUXCFG, BIT_WLRFE_4_5_EN)?;
    io.write8_clr(REG_SYS_FUNC_EN, BIT_FEN_BB_RSTB | BIT_FEN_BB_GLB_RST)?;
    io.write8_clr(REG_RF_CTRL, BIT_RF_SDM_RSTB | BIT_RF_RSTB | BIT_RF_EN)?;
    io.write32_clr(REG_WLRF1, BIT_WLRF1_BBRF_EN)
}

/// 현재 전원 상태 (`rtw_mac_power_switch` 의 cur_pwr 판정).
pub fn is_powered<T: RegIo>(io: &mut T) -> Result<bool> {
    if io.read8(REG_CR)? == 0xEA {
        return Ok(false);
    }
    Ok(io.read8(REG_SYS_STATUS1 + 1)? & 0x01 == 0)
}

const REG_USB_HRPWM: u16 = 0xFE58;

fn wake_running_firmware<T: RegIo>(io: &mut T) -> Result<()> {
    if io.read16(REG_MCUFW_CTRL)? == FW_READY as u16 {
        let rpwm = io.read8(REG_USB_HRPWM)?;
        io.write8(REG_USB_HRPWM, !rpwm & 0x80)?;
    }
    Ok(())
}

/// `rtw_mac_power_on`: 이미 켜져 있으면(-EALREADY) 끈 뒤 다시 켠다.
pub fn power_on<T: RegIo>(io: &mut T, on_flow: &[PwrSubSeq], off_flow: &[PwrSubSeq], cut: u8) -> Result<()> {
    pre_system_cfg(io)?;
    wake_running_firmware(io)?;
    if is_powered(io)? {
        log::info!("chip already powered (stale session); power cycling");
        power_off(io, off_flow, cut)?;
        pre_system_cfg(io)?;
        wake_running_firmware(io)?;
    }
    run_pwr_seq(io, on_flow, cut)?;
    io.write8_clr(REG_SYS_STATUS1 + 1, 0x01)?;

    // __rtw_mac_init_system_cfg
    io.write32_set(REG_CPU_DMEM_CON, BIT_WL_PLATFORM_RST | BIT_DDMA_EN)?;
    io.write8_set(REG_SYS_FUNC_EN + 1, SYS_FUNC_EN_8822B)?;
    let v = (io.read8(REG_CR_EXT + 3)? & 0xF0) | 0x0C;
    io.write8(REG_CR_EXT + 3, v)?;
    let tmp = io.read32(REG_MCUFW_CTRL)?;
    if tmp & BIT_BOOT_FSPI_EN != 0 {
        io.write32(REG_MCUFW_CTRL, tmp & !BIT_BOOT_FSPI_EN)?;
        io.write32_clr(REG_GPIO_MUXCFG, BIT_FSPI_EN)?;
    }
    Ok(())
}

pub fn power_off<T: RegIo>(io: &mut T, off_flow: &[PwrSubSeq], cut: u8) -> Result<()> {
    wake_running_firmware(io)?;
    run_pwr_seq(io, off_flow, cut)
}

/// `rtw_mac_init` 의 `rtw_init_trx_cfg` (txdma_queue_mapping + priority_queue_cfg + init_h2c).
pub fn init_trx_cfg<T: Transport>(io: &mut T, bulkout_num: usize) -> Result<FifoConf> {
    let rq = rqpn_for(bulkout_num)?;
    let map = (rq.hi as u16) << 14 | (rq.mg as u16) << 12 | (rq.bk as u16) << 10 | (rq.be as u16) << 8
        | (rq.vi as u16) << 6 | (rq.vo as u16) << 4;
    io.write16(REG_TXDMA_PQ_MAP, map)?;
    io.write8(REG_CR, 0)?;
    io.write8(REG_CR, MAC_TRX_ENABLE)?;
    io.write32(REG_H2CQ_CSR, BIT_H2CQ_FULL)?;
    io.write8_set(REG_TXDMA_PQ_MAP, BIT_RXDMA_ARBBW_EN)?;

    // priority_queue_cfg / __priority_queue_cfg
    let fifo = fifo_conf();
    let [hq, nq, lq, exq, gap] = page_table_for(bulkout_num)?;
    let pubq = fifo.acq_pg_num - hq - lq - nq - exq - gap;
    io.write16(REG_FIFOPAGE_INFO_1, hq)?;
    io.write16(REG_FIFOPAGE_INFO_2, lq)?;
    io.write16(REG_FIFOPAGE_INFO_3, nq)?;
    io.write16(REG_FIFOPAGE_INFO_4, exq)?;
    io.write16(REG_FIFOPAGE_INFO_5, pubq)?;
    io.write32_set(REG_RQPN_CTRL_2, BIT_LD_RQPN)?;
    io.write16(REG_FIFOPAGE_CTRL_2, fifo.rsvd_boundary)?;
    io.write8_set(REG_FWHW_TXQ_CTRL + 2, (BIT_EN_WR_FREE_TAIL >> 16) as u8)?;
    io.write16(REG_BCNQ_BDNY_V1, fifo.rsvd_boundary)?;
    io.write16(REG_FIFOPAGE_CTRL_2 + 2, fifo.rsvd_boundary)?;
    io.write16(REG_BCNQ1_BDNY_V1, fifo.rsvd_boundary)?;
    io.write32(REG_RXFF_BNDY, RXFF_SIZE - C2H_PKT_BUF - 1)?;
    io.write8_mask(REG_AUTO_LLT_V1, BIT_MASK_BLK_DESC_NUM, USB_TX_AGG_DESC_NUM)?;
    io.write8(REG_AUTO_LLT_V1 + 3, USB_TX_AGG_DESC_NUM)?;
    io.write8_set(REG_TXDMA_OFFSET_CHK + 1, 1 << 1)?;
    io.write8_set(REG_AUTO_LLT_V1, BIT_AUTO_INIT_LLT_V1)?;
    if !io.check_hw_ready(REG_AUTO_LLT_V1, BIT_AUTO_INIT_LLT_V1 as u32, 0)? {
        return Err(DriverError::Timeout("auto LLT init".into()));
    }
    io.write8(REG_CR + 3, 0)?;

    // init_h2c
    let h2cq_addr = (fifo.rsvd_h2cq_addr as u32) << 7;
    let h2cq_size = (RSVD_PG_H2CQ_NUM as u32) << 7;
    let v = io.read32(REG_H2C_HEAD)?;
    io.write32(REG_H2C_HEAD, (v & 0xFFFC_0000) | h2cq_addr)?;
    let v = io.read32(REG_H2C_READ_ADDR)?;
    io.write32(REG_H2C_READ_ADDR, (v & 0xFFFC_0000) | h2cq_addr)?;
    let v = io.read32(REG_H2C_TAIL)?;
    io.write32(REG_H2C_TAIL, (v & 0xFFFC_0000) | (h2cq_addr + h2cq_size))?;
    let v = io.read8(REG_H2C_INFO)?;
    io.write8(REG_H2C_INFO, (v & 0xFC) | 0x01)?;
    let v = io.read8(REG_H2C_INFO)?;
    io.write8(REG_H2C_INFO, (v & 0xFB) | 0x04)?;
    let v = io.read8(REG_TXDMA_OFFSET_CHK + 1)?;
    io.write8(REG_TXDMA_OFFSET_CHK + 1, (v & 0x7F) | 0x80)?;
    let wp = io.read32(REG_H2C_PKT_WRITEADDR)? & 0x3FFFF;
    let rp = io.read32(REG_H2C_PKT_READADDR)? & 0x3FFFF;
    let free = if wp >= rp { h2cq_size.wrapping_sub(wp - rp) } else { rp - wp };
    if free != h2cq_size {
        log::warn!("H2C queue mismatch (free {free} != {h2cq_size}); continuing without H2C");
    }
    Ok(fifo)
}

/// `rtw8822b_mac_init`.
pub fn mac_init_8822b<T: RegIo>(io: &mut T) -> Result<()> {
    io.write8_clr(REG_SW_AMPDU_BURST_MODE_CTRL, BIT_PRE_TX_CMD)?;
    io.write8(REG_AMPDU_MAX_TIME_V1, 0x70)?;
    io.write8_set(REG_TX_HANG_CTRL, BIT_EN_EOF_V1)?;
    io.write32(REG_PROT_MODE_CTRL, 0xFF | (0x08 << 8) | (0x20 << 16) | (0x20 << 24))?;
    io.write16(REG_BAR_MODE_CTRL + 2, 0x01 | (0x08 << 8))?;
    io.write8(REG_FAST_EDCA_VOVI_SETTING, 0x06)?;
    io.write8(REG_FAST_EDCA_VOVI_SETTING + 2, 0x06)?;
    io.write8(REG_FAST_EDCA_BEBK_SETTING, 0x06)?;
    io.write8(REG_FAST_EDCA_BEBK_SETTING + 2, 0x06)?;
    io.write8_clr(REG_TIMER0_SRC_SEL, BIT_TSFT_SEL_TIMER0)?;
    io.write16(REG_TXPAUSE, 0x0000)?;
    io.write8(REG_SLOT, 0x09)?;
    io.write8(REG_PIFS, 0x19)?;
    io.write32(REG_SIFS, 0x0A | (0x0E << 8) | (0x10 << 16) | (0x10 << 24))?;
    io.write16(REG_EDCA_VO_PARAM + 2, 0x186)?;
    io.write16(REG_EDCA_VI_PARAM + 2, 0x3BC)?;
    io.write32(REG_RD_NAV_NXT, 0x05 | (0x1B << 16))?;
    io.write16(REG_RXTSF_OFFSET_CCK, 0x30 | (0x30 << 8))?;
    io.write8_set(REG_BCN_CTRL, BIT_EN_BCN_FUNCTION)?;
    io.write32(REG_TBTT_PROHIBIT, 0x04 | (0x064 << 8))?;
    io.write8(REG_DRVERLYINT, 0x04)?;
    io.write8(REG_BCNDMATIM, 0x02)?;
    io.write8_clr(REG_TX_PTCL_CTRL + 1, (BIT_SIFS_BK_EN >> 8) as u8)?;
    io.write16(REG_RXFLTMAP0, 0xFFFF)?;
    io.write16(REG_RXFLTMAP1, 0x0FFF)?;
    io.write16(REG_RXFLTMAP2, 0xFFFF)?;
    io.write32(REG_RCR, RCR_DEFAULT)?;
    io.write8(REG_RX_PKT_LIMIT, (12288 >> 9) as u8)?;
    io.write8(REG_TCR + 2, 0x30)?;
    io.write8(REG_TCR + 1, 0x30)?;
    io.write32(REG_WMAC_OPTION_FUNCTION + 8, 0xB081_0041)?;
    io.write8(REG_WMAC_OPTION_FUNCTION + 4, 0x98)?;
    io.write8_set(REG_SND_PTCL_CTRL, BIT_DIS_CHK_VHTSIGB_CRC)
}

/// `WLAN_RCR_CFG` (APP_FCS | APP_MIC | APP_ICV | VHT_DACK | AMF | AICV | AB | AM | APM).
pub const RCR_DEFAULT: u32 = 0xE400_220E;
/// Accept other BSS traffic, including beacons whose TA differs from the BSSID.
pub const RCR_MONITOR: u32 = (RCR_DEFAULT | bit(28) | bit(0)) & !(bit(6) | bit(7) | bit(11));

/// `rtw_drv_info_cfg` + `rtw_usb_interface_cfg` (burst 길이) + RX 집적 v1.
pub fn drv_info_and_usb_cfg<T: Transport>(io: &mut T, rx_agg: bool) -> Result<()> {
    io.write8(REG_RX_DRVINFO_SZ, PHY_STATUS_SIZE)?;
    let v = (io.read8(REG_TRXFF_BNDY + 1)? & 0xF0) | 0x0F;
    io.write8(REG_TRXFF_BNDY + 1, v)?;
    io.write32_set(REG_RCR, bit(28))?; // BIT_APP_PHYSTS
    io.write32_clr(REG_WMAC_OPTION_FUNCTION + 4, bit(8) | bit(9))?;

    let burst = match io.usb_speed() {
        UsbSpeed::Super => 0u8,
        UsbSpeed::High => 1,
        UsbSpeed::Full => 2,
    };
    io.write8(REG_RXDMA_MODE, BIT_DMA_BURST_CNT | BIT_DMA_MODE | (burst << 4))?;
    io.write16_set(REG_TXDMA_OFFSET_CHK, BIT_DROP_DATA_EN)?;

    // rtw_usb_dynamic_rx_agg_v1
    io.write8_set(REG_TXDMA_PQ_MAP, BIT_RXDMA_AGG_EN)?;
    io.write8_clr(REG_RXDMA_AGG_PG_TH + 3, 1 << 7)?;
    let (size, timeout) = if rx_agg { (0x5u16, 0x20u16) } else { (0, 1) };
    io.write16(REG_RXDMA_AGG_PG_TH, size | (timeout << 8))
}

/// 모든 802.11 mgmt/ctrl/data 수신 (promiscuous).
pub fn set_promiscuous<T: RegIo>(io: &mut T) -> Result<()> {
    io.write32(REG_MAR, u32::MAX)?;
    io.write32(REG_MAR + 4, u32::MAX)?;
    io.write32(REG_RCR, RCR_MONITOR)?;
    io.write16(REG_RXFLTMAP0, 0xFFFF)?;
    io.write16(REG_RXFLTMAP1, 0xFFFF)?;
    io.write16(REG_RXFLTMAP2, 0xFFFF)
}

/// port 0 MAC 주소 (`REG_MACID`).
pub fn set_mac_addr<T: RegIo>(io: &mut T, mac: [u8; 6]) -> Result<()> {
    if !crate::efuse::valid_mac(mac) {
        return Err(DriverError::Unsupported("invalid local MAC".into()));
    }
    io.write_block(REG_MACID, &mac)
}

/// port 0 BSSID(`REG_BSSID`, AWDL BSSID) 및 IBSS(Ad-Hoc) 네트워크 타입을 설정해
/// 로컬 주소로 수신한 유니캐스트 프레임의 일반 ACK 경로를 설정한다.
pub fn set_bssid_and_adhoc<T: RegIo>(io: &mut T, bssid: [u8; 6]) -> Result<()> {
    io.write32(REG_BSSID, u32::from_le_bytes([bssid[0], bssid[1], bssid[2], bssid[3]]))?;
    io.write16(REG_BSSID + 4, u16::from_le_bytes([bssid[4], bssid[5]]))?;
    io.write32_mask(REG_CR, BIT_NET_TYPE_MASK, NET_TYPE_ADHOC)
}

/// `rtw_set_channel_mac` (bw: 0=20, 1=40, 2=80).
pub fn set_channel_mac<T: RegIo>(io: &mut T, channel: u8, bw: u8, primary_idx: u8) -> Result<()> {
    let txsc20 = primary_idx;
    let txsc40 = if bw == 2 { if txsc20 == 1 || txsc20 == 3 { 9 } else { 10 } } else { 0 };
    io.write8(REG_DATA_SC, (txsc20 & 0xF) | ((txsc40 & 0xF) << 4))?;
    let mut v = io.read32(REG_WMAC_TRXPTCL_CTL)? & !BIT_RFMOD;
    v |= match bw {
        2 => BIT_RFMOD_80M,
        1 => BIT_RFMOD_40M,
        _ => 0,
    };
    io.write32(REG_WMAC_TRXPTCL_CTL, v)?;
    let v = io.read32(REG_AFE_CTRL1)? & !BIT_MAC_CLK_SEL; // MAC_CLK_HW_DEF_80M = 0
    io.write32(REG_AFE_CTRL1, v)?;
    io.write8(REG_USTIME_TSF, 80)?;
    io.write8(REG_USTIME_EDCA, 80)?;
    let mut c = io.read8(REG_CCK_CHECK)? & !BIT_CHECK_CCK_EN;
    if channel > 14 {
        c |= BIT_CHECK_CCK_EN;
    }
    io.write8(REG_CCK_CHECK, c)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::io::mock::MockDevice;
    use crate::tables::PwrCmd;

    #[test]
    fn fifo_layout_matches_rtw88() {
        let f = fifo_conf();
        assert_eq!((f.txff_pg_num, f.rsvd_boundary, f.rsvd_h2cq_addr), (2048, 1996, 2036));
        assert_eq!(cut_mask(0), 1 << 1);
        assert_eq!(cut_mask(3), 1 << 4);
        assert_eq!(RCR_MONITOR & 0x1, 1);
        assert_eq!(RCR_MONITOR & (1 << 31), 1 << 31, "APP_FCS stays on; driver strips FCS");
    }

    #[test]
    fn warm_power_cycle_toggles_rpwm_before_stopping_firmware() {
        let mut io = MockDevice::new();
        io.set32(REG_MCUFW_CTRL, FW_READY);
        io.set32(REG_USB_HRPWM, 0x25);
        let off = PwrSubSeq {
            name: "stop firmware".into(),
            cmds: vec![PwrCmd {
                offset: REG_MCUFW_CTRL + 1, cut_mask: 0xff, intf_mask: 2, base: PwrBase::Mac,
                cmd: PwrCmdKind::Write, mask: 0xc0, value: 0,
            }],
        };
        power_on(&mut io, &[], &[off], 0).unwrap();
        let power_requests: Vec<_> = io.writes.iter()
            .filter(|(addr, _)| *addr == REG_USB_HRPWM || *addr == REG_MCUFW_CTRL + 1)
            .map(|(addr, data)| (*addr, data[0]))
            .collect();
        assert_eq!(power_requests, [(REG_USB_HRPWM, 0x80), (REG_USB_HRPWM, 0), (REG_MCUFW_CTRL + 1, 0)]);

        let mut cold = MockDevice::new();
        cold.set32(REG_CR, 0xea);
        power_on(&mut cold, &[], &[], 0).unwrap();
        assert!(cold.writes_to(REG_USB_HRPWM).is_empty());
    }
}
