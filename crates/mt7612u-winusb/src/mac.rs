//! 전원/MAC 초기화와 monitor 모드 (Linux `mt76x2/usb_init.c`, `usb_mac.c`, `mt76x02_mac.c`).

use crate::eeprom::Eeprom;
use crate::error::{DriverError, Result};
use crate::io::{Mt76Io, TxEp, UsbIo};
use crate::regs::*;

/// `mt76x2_reset_wlan(dev, true)` + `mt76x2_set_wlan_state(dev, true)`.
pub fn reset_wlan<I: UsbIo + ?Sized>(io: &mut I) -> Result<()> {
    let mut val = io.rr(WLAN_FUN_CTRL)? & !WLAN_FUN_CTRL_FRC_WL_ANT_SEL;
    if val & WLAN_FUN_CTRL_WLAN_EN != 0 {
        io.wr(WLAN_FUN_CTRL, val | WLAN_FUN_CTRL_WLAN_RESET_RF)?;
        io.delay_us(20);
        val &= !WLAN_FUN_CTRL_WLAN_RESET_RF;
    }
    io.wr(WLAN_FUN_CTRL, val)?;
    io.delay_us(20);
    io.set(WLAN_FUN_CTRL, WLAN_FUN_CTRL_WLAN_EN | WLAN_FUN_CTRL_WLAN_CLK_EN)?;
    io.delay_us(20);
    Ok(())
}

fn power_on_rf<I: UsbIo + ?Sized>(io: &mut I, unit: u32) -> Result<()> {
    let shift = if unit == 0 { 0 } else { 8 };
    io.set(cfg(0x130), 1 << shift)?;
    io.delay_us(10);
    io.set(cfg(0x130), ((1 << 1) | (1 << 3) | (1 << 4) | (1 << 5)) << shift)?;
    io.delay_us(10);
    io.clear(cfg(0x130), (1 << 2) << shift)?;
    io.delay_us(10);
    // mt76x2u_power_on_rf_patch
    io.set(cfg(0x130), (1 << 0) | (1 << 16))?;
    io.delay_us(1);
    io.clear(cfg(0x1c), 0xff)?;
    io.set(cfg(0x1c), 0x30)?;
    io.wr(cfg(0x14), 0x484f)?;
    io.delay_us(1);
    io.set(cfg(0x130), 1 << 17)?;
    io.delay_us(150);
    io.clear(cfg(0x130), 1 << 16)?;
    io.delay_us(50);
    io.set(cfg(0x14c), (1 << 19) | (1 << 20))?;
    io.set(0x530, 0xf)?;
    Ok(())
}

/// `mt76x2u_power_on`.
pub fn power_on<I: UsbIo + ?Sized>(io: &mut I) -> Result<()> {
    io.set(cfg(0x148), 1)?; // MTCMOS_PWR_UP
    let ack = (1 << 28) | (1 << 12) | (1 << 13);
    if !io.poll(cfg(0x148), ack, ack, 1000)? {
        log::warn!("MT76x2U MTCMOS power ack missing");
    }
    io.clear(cfg(0x148), 0x7f << 16)?;
    io.delay_us(10);
    io.clear(cfg(0x148), 0xf << 24)?;
    io.delay_us(10);
    io.set(cfg(0x148), 0xf << 24)?;
    io.clear(cfg(0x148), 0xfff)?;
    io.clear(cfg(0x1204), 1 << 3)?; // AD/DA power down off
    io.set(cfg(0x80), 1)?; // WLAN function enable
    io.clear(cfg(0x64), 1 << 18)?; // release BBP software reset
    power_on_rf(io, 0)?;
    power_on_rf(io, 1)
}

/// `mt76x02_wait_for_mac`.
pub fn wait_for_mac<I: UsbIo + ?Sized>(io: &mut I) -> Result<u32> {
    for _ in 0..500 {
        match io.rr(MAC_CSR0)? {
            0 | u32::MAX => io.delay_us(5_000),
            v => return Ok(v),
        }
    }
    Err(DriverError::Timeout("MAC_CSR0 not ready".into()))
}

/// `mt76x2u_init_dma`: 수신 URB 하나에 프레임 하나 (RX bulk aggregation 끔).
pub fn init_dma<I: UsbIo + ?Sized>(io: &mut I) -> Result<()> {
    let val = io.rr(cfg(USB_U3DMA_CFG))?;
    let val = (val | USB_DMA_CFG_RX_DROP_OR_PAD | USB_DMA_CFG_RX_BULK_EN | USB_DMA_CFG_TX_BULK_EN)
        & !USB_DMA_CFG_RX_BULK_AGG_EN;
    io.wr(cfg(USB_U3DMA_CFG), val)
}

/// `mt76x2_mac_reg_table` (initvals.h).
pub const MAC_INITVALS: &[(u32, u32)] = &[
    (PBF_SYS_CTRL, 0x0008_0c00),
    (PBF_CFG, 0x1efe_bcff),
    (FCE_PSE_CTRL, 0x0000_0001),
    (MAC_SYS_CTRL, 0x0000_000c),
    (MAX_LEN_CFG, 0x003e_3f00),
    (AMPDU_MAX_LEN_20M1S, 0xaaa9_9887),
    (AMPDU_MAX_LEN_20M2S, 0x0000_00aa),
    (XIFS_TIME_CFG, 0x33a4_0d0a),
    (BKOFF_SLOT_CFG, 0x0000_0209),
    (TBTT_SYNC_CFG, 0x0042_2010),
    (PWR_PIN_CFG, 0x0000_0000),
    (0x1238, 0x0017_00c8),
    (TX_SW_CFG0, 0x0010_1001),
    (TX_SW_CFG1, 0x0001_0000),
    (TX_SW_CFG2, 0x0000_0000),
    (TXOP_CTRL_CFG, 0x0400_583f),
    (TX_RTS_CFG, 0x00ff_ff20),
    (TX_TIMEOUT_CFG, 0x000a_2290),
    (TX_RETRY_CFG, 0x47f0_1f0f),
    (EXP_ACK_TIME, 0x002c_00dc),
    // mt76x2 protection rates, NAV and permitted TXOPs for an unprotected HT BSS.
    (CCK_PROT_CFG, 0x03f4_0003),
    (OFDM_PROT_CFG, 0x03f4_2004),
    (MM20_PROT_CFG, 0x0174_2004),
    (MM40_PROT_CFG, 0x03f4_2084),
    (GF20_PROT_CFG, 0x0174_2004),
    (GF40_PROT_CFG, 0x03f4_2084),
    (TX_PROT_CFG6, 0xe3f4_2004),
    (TX_PROT_CFG7, 0xe3f4_2084),
    (TX_PROT_CFG8, 0xe3f4_2104),
    (PIFS_TX_CFG, 0x0006_0fff),
    (RX_FILTR_CFG, 0x0001_5f97),
    (LEGACY_BASIC_RATE, 0x0000_017f),
    (HT_BASIC_RATE, 0x0000_4003),
    (PN_PAD_MODE, 0x0000_0003),
    (TXOP_HLDR_ET, 0x0000_0002),
    (0xa44, 0x0000_0000),
    (HEADER_TRANS_CTRL_REG, 0x0000_0000),
    (TSO_CTRL, 0x0000_0000),
    (AUX_CLK_CFG, 0x0000_0000),
    (DACCLK_EN_DLY_CFG, 0x0000_0000),
    (TX_ALC_CFG_4, 0x0000_0000),
    (TX_ALC_VGA3, 0x0000_0000),
    (TX_PWR_CFG_0, 0x3a3a_3a3a),
    (TX_PWR_CFG_1, 0x3a3a_3a3a),
    (TX_PWR_CFG_2, 0x3a3a_3a3a),
    (TX_PWR_CFG_3, 0x3a3a_3a3a),
    (TX_PWR_CFG_4, 0x3a3a_3a3a),
    (TX_PWR_CFG_7, 0x3a3a_3a3a),
    (TX_PWR_CFG_8, 0x0000_003a),
    (TX_PWR_CFG_9, 0x0000_003a),
    (EFUSE_CTRL, 0x0000_d000),
    (PAUSE_ENABLE_CONTROL1, 0x0000_000a),
    (FCE_WLAN_FLOW_CONTROL1, 0x6040_1c18),
    (DELAY_INT_CFG, 0x94ff_0000),
    (TX_SW_CFG3, 0x0000_0004),
    (HT_FBK_TO_LEGACY, 0x0000_1818),
    (VHT_HT_FBK_CFG1, 0xedcb_a980),
    (PROT_AUTO_TX_CFG, 0x0083_0083),
    (HT_CTRL_CFG, 0x0000_01ff),
];

/// `mt76x2u_mac_reset`.
pub fn mac_reset<I: UsbIo + ?Sized>(io: &mut I, chip: u16) -> Result<()> {
    io.wr(WPDMA_GLO_CFG, (1 << 4) | (1 << 5))?;
    io.wr(PBF_TX_MAX_PCNT, 0xefef_3f1f)?;
    io.wr(PBF_RX_MAX_PCNT, 0xfebf)?;
    for &(reg, val) in MAC_INITVALS {
        io.wr(reg, val)?;
    }
    io.wr(TX_LINK_CFG, 0x1020)?;
    io.wr(AUTO_RSP_CFG, 0x13)?;
    io.wr(MAX_LEN_CFG, 0x2f00)?;
    configure_edca(io, io.best_effort_pipe())?;
    io.clear(MAC_SYS_CTRL, MAC_SYS_CTRL_RESET_CSR | MAC_SYS_CTRL_RESET_BBP)?;
    if chip == 0x7612 {
        io.clear(COEXCFG0, COEXCFG0_COEX_EN)?;
    }
    io.set(EXT_CCA_CFG, 0xf000)?;
    io.clear(TX_ALC_CFG_4, 1 << 31)?;
    Ok(())
}

// mt76x02_conf_tx programs both the MAC and DMA views of each hardware queue.
fn configure_edca<I: UsbIo + ?Sized>(io: &mut I, best_effort: TxEp) -> Result<()> {
    let bk_aifs = if best_effort == TxEp::AcBk { 3 } else { 7 };
    let queues: [(u32, u32, u32, u32); 4] =
        [(3, 4, 10, 0), (bk_aifs, 4, 10, 0), (2, 3, 4, 94), (2, 2, 3, 47)];
    let (mut aifsn, mut cwmin, mut cwmax) = (0, 0, 0);
    for (idx, (aifs, min, max, txop)) in queues.into_iter().enumerate() {
        let shift = idx * 4;
        aifsn |= aifs << shift;
        cwmin |= min << shift;
        cwmax |= max << shift;
        io.wr(EDCA_CFG_BASE + idx as u32 * 4, (max << 16) | (min << 12) | (aifs << 8) | txop)?;
    }
    io.wr(WMM_AIFSN, aifsn)?;
    io.wr(WMM_CWMIN, cwmin)?;
    io.wr(WMM_CWMAX, cwmax)?;
    io.wr(WMM_TXOP_01, 0)?;
    io.wr(WMM_TXOP_23, queues[2].3 | (queues[3].3 << 16))
}

/// mt76x2u_mac_fixup_xtal, after MAC reset and before channel calibration.
pub fn fixup_xtal<I: UsbIo + ?Sized>(io: &mut I, ee: &Eeprom) -> Result<()> {
    io.rmw_field(cfg(0x114), 0x7f00, u32::from(ee.xtal_trim()))?;
    io.set(cfg(0x118), 0x7f00)?;
    io.wr(0x504, 0x0600_0000)?;
    io.wr(0x50c, 0x0880_0000)?;
    io.delay_us(5_000);
    io.wr(0x504, 0)?;
    io.rmw_field(XIFS_TIME_CFG, XIFS_TIME_CFG_OFDM_SIFS, 0xd)?;
    io.rmw_field(BKOFF_SLOT_CFG, 0xf00, 1)?;
    io.clear(0x080c, 1 << 4)?; // FCE_L2_STUFF_WR_MPDU_LEN_EN
    match ee.xtal_option() {
        0 => io.wr(0x11c, 0x5c1f_ee80),
        1 => io.wr(0x11c, 0x5c1f_eed0),
        _ => Ok(()),
    }
}

/// WCID 속성/주소 표와 공유 키 모드를 비운다 (`mt76x02_mac_wcid_setup`, `shared_key_setup`).
pub fn reset_wcid_and_keys<I: UsbIo + ?Sized>(io: &mut I) -> Result<()> {
    io.copy(WCID_ATTR_BASE, &[0; 256 * 4])?;
    io.copy(WCID_ADDR_BASE, &[0; 128 * 8])?;
    io.copy(SKEY_MODE_BASE_0, &[0; 32])
}

/// TSF 타이머를 켜고 beacon 송신/TBTT 는 끈다 (RX 타임스탬프 기준).
pub fn init_tsf_timer<I: UsbIo + ?Sized>(io: &mut I) -> Result<()> {
    let mask = BEACON_TIME_CFG_INTVAL
        | BEACON_TIME_CFG_TIMER_EN
        | BEACON_TIME_CFG_SYNC_MODE
        | BEACON_TIME_CFG_TBTT_EN
        | BEACON_TIME_CFG_BEACON_TX;
    io.rmw(BEACON_TIME_CFG, mask, (100 << 4) | BEACON_TIME_CFG_TIMER_EN)?;
    Ok(())
}

/// `mt76x02_phy_set_rxpath` + `mt76x02_phy_set_txdac` (chainmask 0x0202 = 2T2R).
pub fn set_rxpath_txdac<I: UsbIo + ?Sized>(io: &mut I, chainmask: u16) -> Result<()> {
    let mut agc = io.rr(bbp(BBP_AGC, 0))? & !(1 << 4);
    if chainmask & 0xf == 2 { agc |= 1 << 3 } else { agc &= !(1 << 3) }
    io.wr(bbp(BBP_AGC, 0), agc)?;
    if (chainmask >> 8) & 0xf == 2 {
        io.set(bbp(BBP_TXBE, 5), 0x3)?;
    } else {
        io.clear(bbp(BBP_TXBE, 5), 0x3)?;
    }
    Ok(())
}

/// `mt76x02_mac_setaddr`: 자기 주소와 BSSID (auto-ACK 대상).
pub fn set_mac_addr<I: UsbIo + ?Sized>(io: &mut I, mac: [u8; 6]) -> Result<()> {
    let lo = u32::from_le_bytes(mac[..4].try_into().unwrap());
    let hi = u32::from(u16::from_le_bytes([mac[4], mac[5]]));
    io.wr(MAC_ADDR_DW0, lo)?;
    io.wr(MAC_ADDR_DW1, hi | MAC_ADDR_DW1_U2ME_MASK)?;
    io.wr(MAC_BSSID_DW0, lo)?;
    io.wr(MAC_BSSID_DW1, hi | MAC_BSSID_DW1_MBSS_MODE)?;
    // mt76x02_mac_set_bssid: the station BSSID goes in the APC slot.
    io.wr(MAC_APC_BSSID0_L, u32::from_le_bytes([0x00, 0x25, 0x00, 0xff]))?;
    let bssid_hi = u32::from(u16::from_le_bytes([0x94, 0x73]));
    io.rmw(MAC_APC_BSSID0_H, 0xffff, bssid_hi | MAC_APC_BSSID0_H_EN)?;
    Ok(())
}

/// Monitor RX 필터: CRC/PHY/버전 오류와 제어 프레임만 버리고 다른 BSS·유니캐스트를 모두 받는다.
pub const MONITOR_RX_FILTER: u32 =
    RX_FILTR_CFG_CRC_ERR | RX_FILTR_CFG_PHY_ERR | RX_FILTR_CFG_VER_ERR | RX_FILTR_CFG_CTRL_FRAMES;

pub fn mac_start<I: UsbIo + ?Sized>(io: &mut I, rx_filter: u32) -> Result<()> {
    io.wr(RX_FILTR_CFG, rx_filter)?;
    io.wr(MAC_SYS_CTRL, MAC_SYS_CTRL_ENABLE_TX | MAC_SYS_CTRL_ENABLE_RX)
}

/// Page-count registers polled by `mt76x2u_mac_stop` (unnamed in mt76).
const TXQ_PAGE_CNT: u32 = 0x0438;
const RXQ_PAGE_CNT: u32 = 0x0430;
const FCE_PAGE_CNT0: u32 = 0x0a30;
const FCE_PAGE_CNT1: u32 = 0x0a34;
/// Host RX buffers recycled per RxQ page-count poll in [`mac_stop_hw`].
const RX_DRAIN_PER_POLL: usize = 64;

/// `MT_MAC_STATUS` idle for `status` and no baseband activity (`MT_BBP(IBI, 12)`).
fn mac_idle<I: UsbIo + ?Sized>(io: &mut I, status: u32) -> Result<bool> {
    Ok(io.rr(MAC_STATUS)? & status == 0 && io.rr(bbp(BBP_IBI, 12))? == 0)
}

/// Channel-switch stop, `mt76x2_mac_stop(dev, false)`: with the RTS retry limit at zero the MAC
/// gives up queued exchanges instead of retrying them across the retune.
pub fn mac_stop<I: UsbIo + ?Sized>(io: &mut I) -> Result<()> {
    io.clear(TXOP_CTRL_CFG, TXOP_ED_CCA_EN)?;
    io.clear(TXOP_HLDR_ET, TXOP_HLDR_TX40M_BLK_EN)?;
    io.wr(MAC_SYS_CTRL, 0)?;
    let rts_cfg = io.rr(TX_RTS_CFG)?;
    io.wr(TX_RTS_CFG, rts_cfg & !TX_RTS_CFG_RETRY_LIMIT)?;
    let idle = (|| -> Result<bool> {
        for _ in 0..300 {
            if mac_idle(io, MAC_STATUS_TX | MAC_STATUS_RX)? {
                return Ok(true);
            }
            io.delay_us(1);
        }
        Ok(false)
    })();
    io.wr(TX_RTS_CFG, rts_cfg)?;
    if !idle? {
        log::debug!("MAC still busy after the channel-switch stop");
    }
    Ok(())
}

/// `MT_USB_DMA_CFG_{TX,RX}_BUSY` wait of `mt76x2u_mac_stop` (at least 11 samples).
fn wait_usb_dma_idle<I: UsbIo + ?Sized>(io: &mut I, busy: u32) -> Result<()> {
    for i in 0..2000 {
        if io.rr(cfg(USB_U3DMA_CFG))? & busy == 0 && i > 10 {
            break;
        }
        io.delay_us(50);
    }
    Ok(())
}

/// Full `mt76x2u_mac_stop` (end of `mt76x2u_init_hardware`, `mt76x2u_stop_hw`): zero the RTS
/// retry limit, let the TX DMA and TxQ pages drain, disable TX/RX, wait for the MAC and the
/// RxQ pages, then restore the RTS configuration. Nothing stays queued in the MAC for the
/// next session.
pub fn mac_stop_hw<I: UsbIo + ?Sized>(io: &mut I) -> Result<()> {
    let rts_cfg = io.rr(TX_RTS_CFG)?;
    io.wr(TX_RTS_CFG, rts_cfg & !TX_RTS_CFG_RETRY_LIMIT)?;
    let drained = drain_and_disable(io);
    io.wr(TX_RTS_CFG, rts_cfg)?;
    drained
}

fn drain_and_disable<I: UsbIo + ?Sized>(io: &mut I) -> Result<()> {
    io.clear(TXOP_CTRL_CFG, TXOP_ED_CCA_EN)?;
    io.clear(TXOP_HLDR_ET, TXOP_HLDR_TX40M_BLK_EN)?;
    wait_usb_dma_idle(io, USB_DMA_CFG_TX_BUSY)?;
    // Page count on TxQ.
    for _ in 0..200 {
        if io.rr(TXQ_PAGE_CNT)? == 0 && io.rr(FCE_PAGE_CNT0)? & 0xff == 0 && io.rr(FCE_PAGE_CNT1)? & 0xff00_ff00 == 0 {
            break;
        }
        io.delay_us(10);
    }
    io.clear(MAC_SYS_CTRL, MAC_SYS_CTRL_ENABLE_RX | MAC_SYS_CTRL_ENABLE_TX)?;
    let mut stopped = false;
    for _ in 0..1000 {
        if mac_idle(io, MAC_STATUS_TX)? {
            stopped = true;
            break;
        }
        io.delay_us(10);
    }
    if !stopped {
        // Reset the baseband TX/RX state machines.
        for bit in [1 << 1, 1 << 0] {
            io.set(bbp(BBP_CORE, 4), bit)?;
            io.clear(bbp(BBP_CORE, 4), bit)?;
        }
    }
    // Page count on RxQ: 11 idle samples, 50 ms apart.
    let mut idle_samples = 0;
    for _ in 0..200 {
        // The kernel's RX URBs always resubmit; here the host buffers have to be recycled or
        // received frames would stay in the RxQ.
        for _ in 0..RX_DRAIN_PER_POLL {
            match io.poll_rx() {
                Ok(Some(_)) => {}
                Err(DriverError::Disconnected) => return Err(DriverError::Disconnected),
                Ok(None) | Err(_) => break,
            }
        }
        if io.rr(RXQ_PAGE_CNT)? & 0x00ff_0000 == 0 && io.rr(FCE_PAGE_CNT0)? == 0 && io.rr(FCE_PAGE_CNT1)? == 0 {
            idle_samples += 1;
            if idle_samples > 10 {
                break;
            }
        }
        io.delay_us(50_000);
    }
    if !io.poll(MAC_STATUS, MAC_STATUS_RX, 0, 2_000)? {
        log::warn!("MAC RX failed to stop");
    }
    wait_usb_dma_idle(io, USB_DMA_CFG_RX_BUSY)
}

pub fn wait_txrx_idle<I: UsbIo + ?Sized>(io: &mut I) -> Result<()> {
    if io.poll(MAC_STATUS, MAC_STATUS_TX | MAC_STATUS_RX, 0, 100_000)? {
        Ok(())
    } else {
        Err(DriverError::Timeout("MAC TX/RX idle".into()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::io::mock::MockUsb;

    #[test]
    fn mac_address_registers() {
        let mut io = MockUsb::new();
        io.put(MAC_APC_BSSID0_H, 1 << 24);
        set_mac_addr(&mut io, [0x02, 0x11, 0x22, 0x33, 0x44, 0x55]).unwrap();
        assert_eq!(io.get(MAC_ADDR_DW0), 0x3322_1102);
        assert_eq!(io.get(MAC_ADDR_DW1), 0x00ff_5544);
        assert_eq!(io.get(MAC_BSSID_DW0), 0x3322_1102);
        assert_eq!(io.get(MAC_BSSID_DW1), 0x0003_5544);
        assert_eq!(io.get(MAC_APC_BSSID0_L), 0xff00_2500);
        assert_eq!(io.get(MAC_APC_BSSID0_H), 0x0101_7394);
    }

    #[test]
    fn contention_matches_the_physical_best_effort_pipe() {
        for (pipe, bk, aifs) in [(TxEp::AcBe, 0xa4700, 0x2273), (TxEp::AcBk, 0xa4300, 0x2233)] {
            let mut io = MockUsb::new();
            configure_edca(&mut io, pipe).unwrap();
            assert_eq!(io.get(EDCA_CFG_BASE), 0xa4300);
            assert_eq!(io.get(EDCA_CFG_BASE + 4), bk);
            assert_eq!(io.get(WMM_AIFSN), aifs);
            assert_eq!(io.get(WMM_TXOP_23), 0x002f005e);
        }
    }

    #[test]
    fn edca_queues_match_mt76x2u_mac_reset_and_mac80211_defaults() {
        let mut io = MockUsb::new();
        mac_reset(&mut io, 0x7612).unwrap();
        // mt76x2u_mac_reset literals.
        assert_eq!((io.get(WMM_AIFSN), io.get(WMM_CWMIN), io.get(WMM_CWMAX)), (0x2273, 0x2344, 0x34aa));
        // mt76x02_conf_tx for hw queues BE, BK, VI, VO with the mac80211 defaults:
        // TXOP[7:0] AIFSN[11:8] CWMIN[15:12] CWMAX[19:16].
        let edca: Vec<_> = (0..4).map(|q| io.get(EDCA_CFG_BASE + q * 4)).collect();
        assert_eq!(edca, [0x000a_4300, 0x000a_4700, 0x0004_325e, 0x0003_222f]);
        assert_eq!((io.get(WMM_TXOP_01), io.get(WMM_TXOP_23)), (0, 0x002f_005e));
        // q->ep = hw_idx + 1.
        assert_eq!([TxEp::AcBe, TxEp::AcBk, TxEp::AcVi, TxEp::AcVo].map(TxEp::index), [1, 2, 3, 4]);
    }

    fn running_mac() -> MockUsb {
        let mut io = MockUsb::new();
        io.put(TX_RTS_CFG, 0x00ff_ff20);
        io.put(TXOP_CTRL_CFG, 0x0410_1b3f);
        io.put(TXOP_HLDR_ET, 0x2);
        io.put(MAC_SYS_CTRL, 0xc);
        io
    }

    fn position(io: &MockUsb, write: (u32, u32)) -> usize {
        io.writes.iter().position(|&w| w == write).unwrap()
    }

    #[test]
    fn channel_switch_stop_matches_mt76x2_mac_stop() {
        let mut io = running_mac();
        mac_stop(&mut io).unwrap();
        assert_eq!(io.writes_to(TX_RTS_CFG), [0x00ff_ff00, 0x00ff_ff20]);
        assert_eq!((io.get(MAC_SYS_CTRL), io.get(TXOP_CTRL_CFG), io.get(TXOP_HLDR_ET)), (0, 0x0400_1b3f, 0));
        assert!(position(&io, (MAC_SYS_CTRL, 0)) < position(&io, (TX_RTS_CFG, 0x00ff_ff00)));
        assert_eq!(io.writes.last(), Some(&(TX_RTS_CFG, 0x00ff_ff20)));
        assert_eq!(io.delayed_us, 0);

        // A busy MAC or baseband is waited for (300 polls) and never force-reset.
        for busy in [(MAC_STATUS, MAC_STATUS_RX), (bbp(BBP_IBI, 12), 1)] {
            let mut io = running_mac();
            io.put(busy.0, busy.1);
            mac_stop(&mut io).unwrap();
            assert_eq!(io.delayed_us, 300);
            assert_eq!(io.get(TX_RTS_CFG), 0x00ff_ff20);
            assert!(io.writes_to(bbp(BBP_CORE, 4)).is_empty());
        }
    }

    #[test]
    fn hw_stop_drains_dma_and_page_counts_like_mt76x2u_mac_stop() {
        let mut io = running_mac();
        io.rx.extend([vec![0; 8], vec![0; 8], vec![0; 8]]);
        mac_stop_hw(&mut io).unwrap();
        // The retry limit is zero for the whole drain and restored last.
        assert_eq!(io.writes.first(), Some(&(TX_RTS_CFG, 0x00ff_ff00)));
        assert_eq!(io.writes.last(), Some(&(TX_RTS_CFG, 0x00ff_ff20)));
        assert_eq!(io.writes_to(TX_RTS_CFG).len(), 2);
        assert_eq!((io.get(MAC_SYS_CTRL), io.get(TXOP_CTRL_CFG), io.get(TXOP_HLDR_ET)), (0, 0x0400_1b3f, 0));
        assert!(position(&io, (TX_RTS_CFG, 0x00ff_ff00)) < position(&io, (MAC_SYS_CTRL, 0)));
        // 11 TX DMA samples, 11 RxQ samples 50 ms apart, 11 RX DMA samples.
        assert_eq!(io.delayed_us, 11 * 50 + 10 * 50_000 + 11 * 50);
        assert!(io.rx.is_empty(), "host RX buffers are recycled while the RxQ drains");
        assert!(io.writes_to(bbp(BBP_CORE, 4)).is_empty());

        // A MAC that stays busy gets the baseband reset pulses (BIT(1), then BIT(0)).
        let mut io = running_mac();
        io.put(MAC_STATUS, MAC_STATUS_TX | MAC_STATUS_RX);
        mac_stop_hw(&mut io).unwrap();
        assert_eq!(io.writes_to(bbp(BBP_CORE, 4)), [2, 0, 1, 0]);
        assert_eq!((io.get(MAC_SYS_CTRL), io.get(TX_RTS_CFG)), (0, 0x00ff_ff20));

        // Pages that never drain end after the bounded waits; a dead device reports the error.
        let mut io = running_mac();
        io.put(FCE_PAGE_CNT0, 0x0101);
        mac_stop_hw(&mut io).unwrap();
        assert_eq!(io.delayed_us, 11 * 50 + 200 * 10 + 200 * 50_000 + 11 * 50);
        assert_eq!(io.get(TX_RTS_CFG), 0x00ff_ff20);
        io.disconnected = true;
        assert!(matches!(mac_stop_hw(&mut io), Err(DriverError::Disconnected)));
    }

    #[test]
    fn monitor_filter_accepts_other_bss_and_unicast() {
        assert_eq!(MONITOR_RX_FILTER & (RX_FILTR_CFG_PROMISC | RX_FILTR_CFG_OTHER_BSS), 0);
        assert_eq!(MONITOR_RX_FILTER & (RX_FILTR_CFG_MCAST | RX_FILTR_CFG_BCAST | RX_FILTR_CFG_DUP), 0);
        assert_eq!(MONITOR_RX_FILTER, 0x1ff13);
        let mut io = MockUsb::new();
        mac_start(&mut io, MONITOR_RX_FILTER).unwrap();
        assert_eq!(io.get(MAC_SYS_CTRL), 0xc);
        mac_stop(&mut io).unwrap();
        assert_eq!(io.get(MAC_SYS_CTRL), 0);
    }

    #[test]
    fn power_and_dma_setup() {
        let mut io = MockUsb::new();
        io.put(WLAN_FUN_CTRL, WLAN_FUN_CTRL_WLAN_EN | WLAN_FUN_CTRL_FRC_WL_ANT_SEL);
        reset_wlan(&mut io).unwrap();
        assert_eq!(io.writes_to(WLAN_FUN_CTRL)[0], WLAN_FUN_CTRL_WLAN_EN | WLAN_FUN_CTRL_WLAN_RESET_RF);
        assert_eq!(io.get(WLAN_FUN_CTRL), 3);
        power_on(&mut io).unwrap();
        assert_eq!(io.get(cfg(0x148)) & 0xf00_0fff, 0xf00_0000);
        assert_eq!(io.get(cfg(0x130)) & 0x3e3f, 0x3a3b);
        io.put(cfg(USB_U3DMA_CFG), USB_DMA_CFG_RX_BULK_AGG_EN);
        init_dma(&mut io).unwrap();
        let dma = io.get(cfg(USB_U3DMA_CFG));
        assert_eq!(dma & USB_DMA_CFG_RX_BULK_AGG_EN, 0);
        assert_ne!(dma & USB_DMA_CFG_TX_BULK_EN, 0);
    }

    #[test]
    fn mac_reset_loads_initvals_and_tsf_timer() {
        let mut io = MockUsb::new();
        io.put(COEXCFG0, 1);
        mac_reset(&mut io, 0x7612).unwrap();
        assert_eq!(io.get(PBF_CFG), 0x1efe_bcff);
        assert_eq!(io.get(MAX_LEN_CFG), 0x2f00);
        assert_eq!(io.get(TX_RTS_CFG), 0x00ff_ff20);
        for reg in [CCK_PROT_CFG, OFDM_PROT_CFG, MM20_PROT_CFG, MM40_PROT_CFG, GF20_PROT_CFG, GF40_PROT_CFG] {
            assert_eq!(io.get(reg) & 0x0003_0000, 0);
            assert_ne!(io.get(reg) & 0x03f0_0000, 0);
        }
        assert_eq!(io.get(COEXCFG0), 0);
        init_tsf_timer(&mut io).unwrap();
        assert_eq!(io.get(BEACON_TIME_CFG), 1600 | BEACON_TIME_CFG_TIMER_EN);
        reset_wcid_and_keys(&mut io).unwrap();
        assert_eq!(io.get(WCID_ATTR_BASE + 4 * 255), 0);
        set_rxpath_txdac(&mut io, 0x0202).unwrap();
        assert_eq!(io.get(bbp(BBP_AGC, 0)) & 0x18, 0x8);
        assert_eq!(io.get(bbp(BBP_TXBE, 5)) & 3, 3);
        let mut dead = MockUsb::new();
        assert!(wait_for_mac(&mut dead).is_err());
        dead.put(MAC_STATUS, 1);
        assert!(wait_txrx_idle(&mut dead).is_err());
    }
}
