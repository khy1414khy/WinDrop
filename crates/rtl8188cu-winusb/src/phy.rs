//! BB/RF 3-wire 접근, 2.4GHz 채널 튜닝, promiscuous RX 필터 및 MACID 설정.

use crate::error::{DriverError, Result};
use crate::io::RegIo;
use crate::regs::*;

/// RF path 레지스터 세트 조회. path A(0)/B(1) 외에는 `InvalidRfPath`.
fn rf_path_regs(path: usize) -> Result<RfPathRegs> {
    RF_PATH_REGS.get(path).copied().ok_or(DriverError::InvalidRfPath(path))
}

/// RF 레지스터 쓰기: LSSI 파라미터 레지스터에 `(addr << 20) | data(20bit)`.
pub fn rf_write<R: RegIo + ?Sized>(io: &mut R, path: usize, addr: u8, value: u32) -> Result<()> {
    let regs = rf_path_regs(path)?;
    io.write32(regs.lssi_parm, (((addr & 0x3F) as u32) << 20) | (value & RF_DATA_MASK))
}

/// RF 레지스터 읽기 (HSSI edge-read 시퀀스).
pub fn rf_read<R: RegIo + ?Sized>(io: &mut R, path: usize, addr: u8) -> Result<u32> {
    let regs = rf_path_regs(path)?;
    let mut hssia = io.read32(RF_PATH_REGS[0].hssi_parm2)?;
    let mut v = if path == 0 { hssia } else { io.read32(regs.hssi_parm2)? };
    v &= !HSSI_PARM2_ADDR_MASK;
    v |= ((addr as u32) << HSSI_PARM2_ADDR_SHIFT) & HSSI_PARM2_ADDR_MASK;
    v |= HSSI_PARM2_EDGE_READ;

    hssia &= !HSSI_PARM2_EDGE_READ;
    io.write32(RF_PATH_REGS[0].hssi_parm2, hssia)?;
    io.delay_us(10);
    io.write32(regs.hssi_parm2, v)?;
    io.delay_us(100);
    io.write32(RF_PATH_REGS[0].hssi_parm2, hssia | HSSI_PARM2_EDGE_READ)?;
    io.delay_us(10);

    let pi = io.read32(regs.hssi_parm1)? & HSSI_PARM1_PI != 0;
    let out = io.read32(if pi { regs.hspi_read } else { regs.lssi_read })?;
    Ok(out & RF_DATA_MASK)
}

pub(crate) fn check_channel_2g(channel: u8) -> Result<()> {
    if !(1..=14).contains(&channel) {
        return Err(DriverError::InvalidChannel(channel));
    }
    Ok(())
}

/// 20MHz 대역폭 + RF `MODE_AG` 채널 필드 설정. `rf_paths` 는 88C=1, 92C=2.
pub fn set_channel_2g<R: RegIo + ?Sized>(io: &mut R, channel: u8, rf_paths: usize) -> Result<()> {
    check_channel_2g(channel)?;
    // MAC/BB 20MHz
    let opmode = io.read8(REG_BW_OPMODE)?;
    io.write8(REG_BW_OPMODE, opmode | BW_OPMODE_20MHZ)?;
    io.write32_mask(REG_FPGA0_RF_MODE, FPGA_RF_MODE_BW40, 0)?;
    io.write32_mask(REG_FPGA1_RF_MODE, FPGA_RF_MODE_BW40, 0)?;
    io.write32_mask(REG_FPGA0_ANALOG2, FPGA0_ANALOG2_20MHZ, FPGA0_ANALOG2_20MHZ)?;

    for path in 0..rf_paths.min(RF_PATH_REGS.len()) {
        let cur = rf_read(io, path, RF_MODE_AG)?;
        let v = (cur & !(RF_MODE_AG_CHANNEL_MASK | RF_MODE_AG_BW_MASK)) | RF_MODE_AG_BW_20MHZ | channel as u32;
        rf_write(io, path, RF_MODE_AG, v)?;
    }
    log::debug!("tuned to 2.4GHz channel {channel} (20MHz, {rf_paths} RF path(s))");
    Ok(())
}

/// Promiscuous RCR + 모든 frame subtype 수용 필터 맵.
pub fn set_promiscuous<R: RegIo + ?Sized>(io: &mut R) -> Result<()> {
    io.write32(REG_RCR, RCR_PROMISC)?;
    io.write16(REG_RXFLTMAP0, 0xFFFF)?;
    io.write16(REG_RXFLTMAP1, 0xFFFF)?;
    io.write16(REG_RXFLTMAP2, 0xFFFF)
}

/// `REG_MACID (0x0610)`: RCR APM 과 결합되어 자기 주소로 온 unicast 에 HW auto-ACK.
pub fn set_mac_addr<R: RegIo + ?Sized>(io: &mut R, mac: [u8; 6]) -> Result<()> {
    if mac == [0; 6] || mac[0] & 1 != 0 {
        return Err(DriverError::InvalidMac);
    }
    io.write_block(REG_MACID, &mac)
}

/// USB SIE 엔드포인트 레지스터(`0xFE66..0xFE67`)와 칩 종류에 맞춰 `REG_RQPN_NPQ`, `REG_RQPN`,
/// `REG_TRXDMA_CTRL` 을 정확히 설정한다 (`HPQ + LPQ + NPQ + PUBQ == 0xF8`).
pub fn configure_tx_queues<R: RegIo + ?Sized>(io: &mut R, test_chip: bool, bulk_out_count: usize) -> Result<()> {
    const TX_TOTAL_PAGE_NUMBER: u32 = 0xF8;
    const CHIP_A_PUBQ: u32 = 0x7E;
    const CHIP_B_PUBQ: u32 = 0xE7;
    const Q_LOW: u16 = 1;
    const Q_NORM: u16 = 2;
    const Q_HIGH: u16 = 3;

    let ep_hn = io.read8(REG_NORMAL_SIE_EP + 1)?;
    let ep_l = io.read8(REG_NORMAL_SIE_EP + 2)?;
    let (mut has_hq, mut has_nq, mut has_lq) =
        (!test_chip && (ep_hn & 0x0F) != 0, !test_chip && ((ep_hn >> 4) & 0x0F) != 0, !test_chip && (ep_l & 0x0F) != 0);

    let sie_count = usize::from(has_hq) + usize::from(has_nq) + usize::from(has_lq);
    let out_eps = bulk_out_count.clamp(1, 3);
    if sie_count != out_eps {
        // 테스트 칩이거나 mock/비표준 SIE 값이면 엔드포인트 개수 기준으로 폴백한다.
        has_hq = true;
        has_nq = out_eps >= 3;
        has_lq = out_eps >= 2;
    }

    let active_eps = (u32::from(has_hq) + u32::from(has_nq) + u32::from(has_lq)).max(1);
    let pubq = if test_chip { CHIP_A_PUBQ } else { CHIP_B_PUBQ };
    let txq_pages = TX_TOTAL_PAGE_NUMBER - pubq;
    let unit = txq_pages / active_eps;
    let rem = txq_pages % active_eps;

    let mut hq = if has_hq { unit } else { 0 };
    let lq = if has_lq { unit } else { 0 };
    let nq = if has_nq { unit } else { 0 };
    if active_eps > 1 && rem > 0 {
        if has_hq {
            hq += rem;
        } else if has_nq {
            // HQ 가 없는 2-EP (NQ+LQ) 희귀 조합에서도 총합 0xF8 을 보장
            hq = 0;
        }
    }
    let nq = if !has_hq && active_eps > 1 { nq + rem } else { nq };

    if !test_chip {
        io.write8(REG_RQPN_NPQ, nq as u8)?;
    }
    let rqpn = (hq & 0xFF) | ((lq & 0xFF) << 8) | ((pubq & 0xFF) << 16) | LD_RQPN;
    io.write32(REG_RQPN, rqpn)?;

    let map_queues = |be: u16, bk: u16, vi: u16, vo: u16, mgt: u16, hi: u16| -> u16 {
        (vo << 4) | (vi << 6) | (be << 8) | (bk << 10) | (mgt << 12) | (hi << 14)
    };
    let prio = if test_chip {
        let hq_sele: u8 = if out_eps >= 2 { 0x39 } else { 0x3F };
        (hq_sele as u16) << 8
    } else {
        match (has_hq, has_nq, has_lq) {
            (true, true, true) => map_queues(Q_LOW, Q_LOW, Q_NORM, Q_HIGH, Q_HIGH, Q_HIGH),
            (true, false, true) => map_queues(Q_LOW, Q_LOW, Q_HIGH, Q_HIGH, Q_HIGH, Q_HIGH),
            (true, true, false) => map_queues(Q_NORM, Q_NORM, Q_HIGH, Q_HIGH, Q_HIGH, Q_HIGH),
            (false, true, true) => map_queues(Q_LOW, Q_LOW, Q_NORM, Q_NORM, Q_NORM, Q_NORM),
            (true, false, false) => map_queues(Q_HIGH, Q_HIGH, Q_HIGH, Q_HIGH, Q_HIGH, Q_HIGH),
            (false, true, false) => map_queues(Q_NORM, Q_NORM, Q_NORM, Q_NORM, Q_NORM, Q_NORM),
            _ => map_queues(Q_LOW, Q_LOW, Q_LOW, Q_LOW, Q_LOW, Q_LOW),
        }
    };
    let cur_dma = io.read16(REG_TRXDMA_CTRL)?;
    let new_dma = if test_chip { (cur_dma & 0x00FF) | prio } else { (cur_dma & 0x0007) | prio };
    io.write16(REG_TRXDMA_CTRL, new_dma)?;
    log::info!(
        "TX queues configured: SIE(0xFE66=0x{ep_hn:02X}, 0xFE67=0x{ep_l:02X}) outs={out_eps} HQ={hq} NQ={nq} LQ={lq} PUBQ=0x{pubq:02X} RQPN=0x{rqpn:08X} TRXDMA=0x{new_dma:04X}"
    );
    Ok(())
}

/// RF PLL LC 탱크 보정 (`_rtl92cu_phy_lc_calibrate`).
pub fn lc_calibrate<R: RegIo + ?Sized>(io: &mut R, rf_paths: usize) -> Result<()> {
    let d03 = io.read8(0x0D03)?;
    let continuous_tx = d03 & 0x70 != 0;
    let (tx_reg, original_tx, paused_tx) = if continuous_tx {
        (0x0D03, d03, d03 & !0x70)
    } else {
        (REG_TXPAUSE, io.read8(REG_TXPAUSE)?, 0xFF)
    };
    let mut saved_modes = [None; RF_PATH_REGS.len()];
    let mut result = (|| {
        io.write8(tx_reg, paused_tx)?;
        if continuous_tx {
            for (path, saved_mode) in saved_modes.iter_mut().take(rf_paths).enumerate() {
                let mode = rf_read(io, path, 0)?;
                *saved_mode = Some(mode);
                rf_write(io, path, 0, (mode & 0x8FFFF) | 0x10000)?;
            }
        }
        let lc = rf_read(io, 0, RF_MODE_AG)?;
        rf_write(io, 0, RF_MODE_AG, lc | 0x08000)?;
        io.delay_us(100_000);
        Ok(())
    })();

    // 보정이나 개별 복원이 실패해도 저장한 RF 모드와 TX 상태를 모두 복원한다.
    for (path, saved_mode) in saved_modes.into_iter().enumerate() {
        if let Some(mode) = saved_mode {
            result = result.and(rf_write(io, path, 0, mode));
        }
    }
    result.and(io.write8(tx_reg, original_tx))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::io::mock::MockDevice;

    #[test]
    fn channel6_tuning_writes_rf_mode_ag() {
        let mut dev = MockDevice::new();
        dev.set32(0x08A0, 0x0000_0C01); // 이전 RF 0x18 값: ch1, BW 비트 1
        dev.set32(REG_FPGA0_RF_MODE, 0x0000_0003);
        set_channel_2g(&mut dev, 6, 1).unwrap();

        // HSSI read: 주소 0x18 + EDGE_READ 가 기록된 쓰기가 있어야 한다
        // (마지막 쓰기는 원래 hssia 값 복원이므로 최종 레지스터 값이 아니라 이력을 검사).
        let addr_writes: Vec<u32> = dev
            .writes_to(0x0824)
            .iter()
            .map(|d| u32::from_le_bytes([d[0], d[1], d[2], d[3]]))
            .filter(|v| v & HSSI_PARM2_EDGE_READ != 0)
            .map(|v| (v & HSSI_PARM2_ADDR_MASK) >> HSSI_PARM2_ADDR_SHIFT)
            .collect();
        assert!(addr_writes.contains(&0x18), "{addr_writes:?}");
        // 0x0C01 → 채널 6, BW 비트(10,11) = 20MHz(bit10)만
        assert_eq!(dev.get32(0x0840), (0x18 << 20) | 0x0406);
        assert_ne!(dev.get8(REG_BW_OPMODE) & BW_OPMODE_20MHZ, 0);
        assert_eq!(dev.get32(REG_FPGA0_RF_MODE), 0x2);
        assert_ne!(dev.get32(REG_FPGA0_ANALOG2) & FPGA0_ANALOG2_20MHZ, 0);
        assert!(dev.writes_to(0x0844).is_empty(), "88C 는 path B 를 건드리지 않음");
    }

    #[test]
    fn channel_92c_tunes_both_paths() {
        let mut dev = MockDevice::new();
        set_channel_2g(&mut dev, 11, 2).unwrap();
        assert_eq!(dev.get32(0x0840), (0x18 << 20) | 0x040B);
        assert_eq!(dev.get32(0x0844), (0x18 << 20) | 0x040B);
    }

    #[test]
    fn invalid_channel_rejected() {
        let mut dev = MockDevice::new();
        assert!(matches!(set_channel_2g(&mut dev, 0, 1), Err(DriverError::InvalidChannel(0))));
        assert!(matches!(set_channel_2g(&mut dev, 36, 1), Err(DriverError::InvalidChannel(36))));
        assert!(dev.writes.is_empty());
    }

    #[test]
    fn invalid_rf_path_rejected() {
        let mut dev = MockDevice::new();
        assert!(matches!(rf_write(&mut dev, 2, RF_MODE_AG, 0), Err(DriverError::InvalidRfPath(2))));
        assert!(matches!(rf_read(&mut dev, 5, RF_MODE_AG), Err(DriverError::InvalidRfPath(5))));
        assert!(dev.writes.is_empty());
    }

    #[test]
    fn calibration_preserves_previously_paused_queues() {
        let mut dev = MockDevice::new();
        dev.mem.insert(REG_TXPAUSE, 0x14);
        lc_calibrate(&mut dev, 1).unwrap();
        assert_eq!(dev.writes_to(REG_TXPAUSE), [vec![0xFF], vec![0x14]]);
    }

    #[test]
    fn calibration_failure_restores_tx_and_rf_modes() {
        struct FailLcTrigger(MockDevice);
        impl RegIo for FailLcTrigger {
            fn read_block(&mut self, addr: u16, buf: &mut [u8]) -> Result<()> {
                self.0.read_block(addr, buf)
            }

            fn write_block(&mut self, addr: u16, data: &[u8]) -> Result<()> {
                self.0.write_block(addr, data)
            }

            fn write32(&mut self, addr: u16, value: u32) -> Result<()> {
                if addr == RF_PATH_REGS[0].lssi_parm && value >> 20 == u32::from(RF_MODE_AG) {
                    return Err(DriverError::Transfer("LC trigger failed".into()));
                }
                self.0.write32(addr, value)
            }

            fn delay_us(&mut self, us: u32) {
                self.0.delay_us(us);
            }
        }
        for d03 in [0x02, 0x72] {
            let mut dev = FailLcTrigger(MockDevice::new());
            dev.0.mem.insert(0x0D03, d03);
            dev.0.mem.insert(REG_TXPAUSE, 0x24);
            let modes = [0x23456, 0x37654];
            for (regs, mode) in RF_PATH_REGS.iter().zip(modes) {
                dev.0.set32(regs.lssi_read, mode);
            }
            assert!(matches!(lc_calibrate(&mut dev, 2), Err(DriverError::Transfer(_))));
            assert_eq!(dev.0.get8(REG_TXPAUSE), 0x24);
            assert_eq!(dev.0.get8(0x0D03), d03);
            if d03 == 0x72 {
                for (regs, mode) in RF_PATH_REGS.iter().zip(modes) {
                    assert_eq!(dev.0.get32(regs.lssi_parm), mode);
                }
            }
        }
    }

    #[test]
    fn promisc_and_macid() {
        let mut dev = MockDevice::new();
        set_promiscuous(&mut dev).unwrap();
        let rcr = dev.get32(REG_RCR);
        assert_eq!(rcr & (RCR_AAP | RCR_APM | RCR_AM | RCR_AB), 0xF);
        assert_ne!(rcr & RCR_APP_PHYSTS, 0);
        assert_ne!(rcr & RCR_APP_FCS, 0, "RxPacket::payload() 가 FCS 4바이트를 제거하므로 필수");
        assert_eq!(rcr & (RCR_CBSSID_DATA | RCR_CBSSID_BCN | RCR_ACRC32), 0);

        set_mac_addr(&mut dev, [0x02, 0x11, 0x22, 0x33, 0x44, 0x55]).unwrap();
        let mac: Vec<u8> = (0..6).map(|i| dev.get8(REG_MACID + i)).collect();
        assert_eq!(mac, [0x02, 0x11, 0x22, 0x33, 0x44, 0x55]);
    }

    #[test]
    fn tx_queues_match_sie_endpoints_and_sum_to_total_pages() {
        for (ep_hn, ep_l, outs) in [(0x32u8, 0x00u8, 2usize), (0x02, 0x03, 2), (0x32, 0x04, 3)] {
            let mut dev = MockDevice::new();
            dev.mem.insert(REG_NORMAL_SIE_EP + 1, ep_hn);
            dev.mem.insert(REG_NORMAL_SIE_EP + 2, ep_l);
            configure_tx_queues(&mut dev, false, outs).unwrap();
            let rqpn = dev.get32(REG_RQPN);
            let npq = dev.get8(REG_RQPN_NPQ) as u32;
            let hq = rqpn & 0xFF;
            let lq = (rqpn >> 8) & 0xFF;
            let pubq = (rqpn >> 16) & 0xFF;
            assert_ne!(rqpn & LD_RQPN, 0);
            assert_eq!(hq + lq + npq + pubq, 0xF8, "HPQ+LPQ+NPQ+PUBQ 합은 반드시 0xF8");
            assert_ne!(dev.get32(REG_TRXDMA_CTRL) & 0xFFF0, 0);
        }
    }
}
