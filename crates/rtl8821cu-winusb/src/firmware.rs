//! RTL8821C (WCPU 3081) 펌웨어 다운로드 — rtw88 `mac.c` `__rtw_download_firmware`,
//! `start_download_firmware`, `download_firmware_to_mem`, `send_firmware_pkt`, `wlan_cpu_enable`,
//! fw.c `rtw_fw_write_data_rsvd_page` 를 그대로 옮겼다.

use std::path::Path;

use crate::error::{DriverError, Result};
use crate::io::Transport;
use crate::regs::*;
use crate::tx::{QSEL_BEACON, TX_DESC_SIZE, build_rsvd_page_packet};

pub const FW_HDR_SIZE: usize = 64;
pub const FW_HDR_CHKSUM_SIZE: u32 = 8;
pub const FW_SIGNATURE_8821C: u16 = 0x8821;
const DL_CHUNK: u32 = 0x1000;

#[derive(Debug, Clone)]
pub struct Firmware {
    pub data: Vec<u8>,
    pub version: u16,
    pub subversion: u8,
    pub dmem_addr: u32,
    pub dmem_size: u32,
    pub imem_addr: u32,
    pub imem_size: u32,
    pub emem_addr: u32,
    pub emem_size: u32,
}

fn le32(d: &[u8], o: usize) -> u32 {
    u32::from_le_bytes(d[o..o + 4].try_into().unwrap())
}

impl Firmware {
    /// `struct rtw_fw_hdr` 파싱 + `check_firmware_size`.
    pub fn from_bytes(data: &[u8]) -> Result<Self> {
        if data.len() < FW_HDR_SIZE {
            return Err(DriverError::Firmware("image shorter than header".into()));
        }
        let sig = u16::from_le_bytes([data[0], data[1]]);
        if sig != FW_SIGNATURE_8821C {
            return Err(DriverError::Firmware(format!("signature 0x{sig:04X} != 0x8821")));
        }
        let mem_usage = data[0x18];
        let with_checksum = |size: u32| {
            size.checked_add(FW_HDR_CHKSUM_SIZE)
                .ok_or_else(|| DriverError::Firmware("section size overflows with checksum".into()))
        };
        let dmem_size = with_checksum(le32(data, 0x24))?;
        let imem_size = with_checksum(le32(data, 0x30))?;
        let emem_raw = if mem_usage & 0x10 != 0 { le32(data, 0x34) } else { 0 };
        let emem_size = if emem_raw != 0 { with_checksum(emem_raw)? } else { 0 };
        let real = FW_HDR_SIZE as u64 + dmem_size as u64 + imem_size as u64 + emem_size as u64;
        if real != data.len() as u64 {
            return Err(DriverError::Firmware(format!(
                "size mismatch: header says {real}, file has {}",
                data.len()
            )));
        }
        Ok(Self {
            data: data.to_vec(),
            version: u16::from_le_bytes([data[4], data[5]]),
            subversion: data[6],
            dmem_addr: le32(data, 0x20) & !(1 << 31),
            dmem_size,
            imem_addr: le32(data, 0x3C) & !(1 << 31),
            imem_size,
            emem_addr: le32(data, 0x38) & !(1 << 31),
            emem_size,
        })
    }

    pub fn from_file(path: impl AsRef<Path>) -> Result<Self> {
        Self::from_bytes(&std::fs::read(path)?)
    }
}

fn ltecoex_read<T: Transport>(io: &mut T, offset: u16) -> Result<u32> {
    if !io.check_hw_ready(REG_LTECOEX_CTRL, LTECOEX_READY, 1)? {
        return Err(DriverError::Timeout("LTE coex read ready".into()));
    }
    io.write32(REG_LTECOEX_CTRL, 0x800F_0000 | offset as u32)?;
    io.read32(REG_LTECOEX_RDATA)
}

fn ltecoex_write<T: Transport>(io: &mut T, offset: u16, value: u32) -> Result<()> {
    if !io.check_hw_ready(REG_LTECOEX_CTRL, LTECOEX_READY, 1)? {
        return Err(DriverError::Timeout("LTE coex write ready".into()));
    }
    io.write32(REG_LTECOEX_WDATA, value)?;
    io.write32(REG_LTECOEX_CTRL, 0xC00F_0000 | offset as u32)
}

/// `rtw_coex_write_indirect_reg` (LTE coex 간접 레지스터 read-modify-write).
pub fn ltecoex_write_mask<T: Transport>(io: &mut T, offset: u16, mask: u32, value: u32) -> Result<()> {
    if mask == 0 {
        return Ok(());
    }
    let cur = ltecoex_read(io, offset)?;
    let v = (cur & !mask) | ((value << mask.trailing_zeros()) & mask);
    ltecoex_write(io, offset, v)
}

pub fn wlan_cpu_enable<T: Transport>(io: &mut T, enable: bool) -> Result<()> {
    if enable {
        io.write8_set(REG_RSV_CTRL + 1, BIT_WLMCU_IOIF)?;
        io.write8_set(REG_SYS_FUNC_EN + 1, BIT_FEN_CPUEN)
    } else {
        io.write8_clr(REG_SYS_FUNC_EN + 1, BIT_FEN_CPUEN)?;
        io.write8_clr(REG_RSV_CTRL + 1, BIT_WLMCU_IOIF)
    }
}

/// `rtw_fw_write_data_rsvd_page` (3081 경로).
fn write_data_rsvd_page<T: Transport>(io: &mut T, pg_addr: u16, buf: &[u8], rsvd_boundary: u16) -> Result<()> {
    let bcn_ctrl = io.read8(REG_BCN_CTRL)?;
    let cr1 = io.read8(REG_CR + 1)?;
    io.write16(
        REG_FIFOPAGE_CTRL_2,
        (pg_addr & BIT_MASK_BCN_HEAD_1_V1) | BIT_BCN_VALID_V1,
    )?;
    let result = (|| {
        io.write8(REG_CR + 1, cr1 | (BIT_ENSWBCN >> 8) as u8)?;
        io.write8(REG_BCN_CTRL, (bcn_ctrl & !BIT_EN_BCN_FUNCTION) | BIT_DIS_TSF_UDT)?;
        io.submit_tx_owned(QSEL_BEACON, build_rsvd_page_packet(buf))?;
        if !io.check_hw_ready(REG_FIFOPAGE_CTRL_2, BIT_BCN_VALID_V1 as u32, 1)? {
            return Err(DriverError::Timeout("rsvd page beacon valid".into()));
        }
        Ok(())
    })();
    result
        .and(io.write16(REG_FIFOPAGE_CTRL_2, rsvd_boundary | BIT_BCN_VALID_V1))
        .and(io.write8(REG_BCN_CTRL, bcn_ctrl))
        .and(io.write8(REG_CR + 1, cr1))
}

fn iddma_download<T: Transport>(io: &mut T, src: u32, dst: u32, len: u32, first: bool) -> Result<()> {
    if !io.check_hw_ready(REG_DDMA_CH0CTRL, BIT_DDMACH0_OWN, 0)? {
        return Err(DriverError::Timeout("DDMA CH0 idle".into()));
    }
    let mut ctrl = BIT_DDMACH0_CHKSUM_EN | BIT_DDMACH0_OWN | (len & BIT_MASK_DDMACH0_DLEN);
    if !first {
        ctrl |= BIT_DDMACH0_CHKSUM_CONT;
    }
    io.write32(REG_DDMA_CH0SA, src)?;
    io.write32(REG_DDMA_CH0DA, dst)?;
    io.write32(REG_DDMA_CH0CTRL, ctrl)?;
    if !io.check_hw_ready(REG_DDMA_CH0CTRL, BIT_DDMACH0_OWN, 0)? {
        return Err(DriverError::Timeout("DDMA CH0 transfer".into()));
    }
    Ok(())
}

fn check_fw_checksum<T: Transport>(io: &mut T, addr: u32) -> Result<()> {
    let mut fw_ctrl = io.read8(REG_MCUFW_CTRL)?;
    let bad = io.read32(REG_DDMA_CH0CTRL)? & BIT_DDMACH0_CHKSUM_STS != 0;
    let (dw_ok, ck_ok) = if addr < OCPBASE_DMEM_88XX {
        (BIT_IMEM_DW_OK, BIT_IMEM_CHKSUM_OK)
    } else {
        (BIT_DMEM_DW_OK, BIT_DMEM_CHKSUM_OK)
    };
    if bad {
        fw_ctrl = (fw_ctrl | dw_ok) & !ck_ok;
        io.write8(REG_MCUFW_CTRL, fw_ctrl)?;
        return Err(DriverError::Firmware(format!(
            "DDMA checksum error for section 0x{addr:08X}"
        )));
    }
    io.write8(REG_MCUFW_CTRL, fw_ctrl | dw_ok | ck_ok)
}

fn download_to_mem<T: Transport>(io: &mut T, data: &[u8], dst: u32, rsvd_boundary: u16) -> Result<()> {
    let v = io.read32(REG_DDMA_CH0CTRL)?;
    io.write32(REG_DDMA_CH0CTRL, v | BIT_DDMACH0_RESET_CHKSUM_STS)?;
    let mps = io.out_max_packet_size().max(1);
    let mut off = 0usize;
    let mut first = true;
    while off < data.len() {
        let len = (data.len() - off).min(DL_CHUNK as usize);
        // send_firmware_pkt(): USB 에서 (size + 48) 이 512 배수면 1바이트 늘려 ZLP 를 피한다.
        let mut chunk = data[off..off + len].to_vec();
        if (len + TX_DESC_SIZE).is_multiple_of(512) || (len + TX_DESC_SIZE).is_multiple_of(mps) {
            chunk.push(data.get(off + len).copied().unwrap_or(0));
        }
        write_data_rsvd_page(io, 0, &chunk, rsvd_boundary)?;
        iddma_download(
            io,
            OCPBASE_TXBUF_88XX + TX_DESC_SIZE as u32,
            dst + off as u32,
            len as u32,
            first,
        )?;
        first = false;
        off += len;
    }
    check_fw_checksum(io, dst)
}

/// `__rtw_download_firmware`. `rsvd_boundary` 는 복원용 예약 페이지 경계.
pub fn download_firmware<T: Transport>(io: &mut T, fw: &Firmware, rsvd_boundary: u16) -> Result<()> {
    // Firmware fields are public, so validate the current layout before touching the MCU.
    let sections = [
        (fw.dmem_addr, fw.dmem_size),
        (fw.imem_addr, fw.imem_size),
        (fw.emem_addr, fw.emem_size),
    ];
    let total = FW_HDR_SIZE as u64 + sections.iter().map(|&(_, size)| u64::from(size)).sum::<u64>();
    if total != fw.data.len() as u64 || fw.dmem_size < FW_HDR_CHKSUM_SIZE || fw.imem_size < FW_HDR_CHKSUM_SIZE {
        return Err(DriverError::Firmware("invalid firmware section lengths".into()));
    }
    for (addr, size) in sections {
        if size != 0 && (size < FW_HDR_CHKSUM_SIZE || addr.checked_add(size - 1).is_none()) {
            return Err(DriverError::Firmware(format!(
                "invalid section at 0x{addr:08X}, size {size}"
            )));
        }
    }
    let lte_bckp = ltecoex_read(io, 0x38)?;
    let pq_map1 = io.read8(REG_TXDMA_PQ_MAP + 1)?;
    let cr = io.read8(REG_CR)?;
    let fifo1 = io.read16(REG_FIFOPAGE_INFO_1)?;
    let rqpn2 = io.read32(REG_RQPN_CTRL_2)? | BIT_LD_RQPN;
    let bcn = io.read8(REG_BCN_CTRL)?;

    let result = (|| -> Result<()> {
        wlan_cpu_enable(io, false)?;
        io.write8(REG_TXDMA_PQ_MAP + 1, 3 << 6)?;
        io.write8(REG_CR, BIT_HCI_TXDMA_EN | BIT_TXDMA_EN)?;
        io.write32(REG_H2CQ_CSR, BIT_H2CQ_FULL)?;
        io.write16(REG_FIFOPAGE_INFO_1, 0x200)?;
        io.write32(REG_RQPN_CTRL_2, rqpn2)?;
        io.write8(REG_BCN_CTRL, (bcn & !BIT_EN_BCN_FUNCTION) | BIT_DIS_TSF_UDT)?;

        // download_firmware_reset_platform
        io.write8_clr(REG_CPU_DMEM_CON + 2, (BIT_WL_PLATFORM_RST >> 16) as u8)?;
        io.write8_clr(REG_SYS_CLK_CTRL + 1, (BIT_CPU_CLK_EN >> 8) as u8)?;
        io.write8_set(REG_CPU_DMEM_CON + 2, (BIT_WL_PLATFORM_RST >> 16) as u8)?;
        io.write8_set(REG_SYS_CLK_CTRL + 1, (BIT_CPU_CLK_EN >> 8) as u8)?;

        let val = (io.read16(REG_MCUFW_CTRL)? & 0x3800) | BIT_MCUFWDL_EN;
        io.write16(REG_MCUFW_CTRL, val)?;
        let mut offset = FW_HDR_SIZE;
        for (addr, size) in sections {
            if size != 0 {
                let end = offset + size as usize;
                download_to_mem(io, &fw.data[offset..end], addr, rsvd_boundary)?;
                offset = end;
            }
        }
        Ok(())
    })();
    let result = result
        .and(io.write8(REG_TXDMA_PQ_MAP + 1, pq_map1))
        .and(io.write8(REG_CR, cr))
        .and(io.write32(REG_H2CQ_CSR, BIT_H2CQ_FULL))
        .and(io.write16(REG_FIFOPAGE_INFO_1, fifo1))
        .and(io.write32(REG_RQPN_CTRL_2, rqpn2))
        .and(io.write8(REG_BCN_CTRL, bcn));
    if let Err(e) = result {
        let _ = io.write8_clr(REG_MCUFW_CTRL, BIT_MCUFWDL_EN as u8);
        let _ = io.write8_set(REG_SYS_FUNC_EN + 1, BIT_FEN_CPUEN);
        return Err(e);
    }

    // download_firmware_end_flow
    io.write32(REG_TXDMA_STATUS, BTI_PAGE_OVF)?;
    let fw_ctrl = io.read16(REG_MCUFW_CTRL)?;
    if fw_ctrl & BIT_CHECK_SUM_OK != BIT_CHECK_SUM_OK {
        io.write16(REG_MCUFW_CTRL, fw_ctrl & !BIT_MCUFWDL_EN)?;
        return Err(DriverError::Firmware(format!(
            "missing firmware checksum flags: MCUFW_CTRL=0x{fw_ctrl:04X}"
        )));
    }
    io.write16(REG_MCUFW_CTRL, (fw_ctrl | BIT_FW_DW_RDY) & !BIT_MCUFWDL_EN)?;
    wlan_cpu_enable(io, true)?;
    ltecoex_write(io, 0x38, lte_bckp)?;

    // download_firmware_validate
    if !io.check_hw_ready(REG_MCUFW_CTRL, FW_READY_MASK, FW_READY)? {
        let key = io.read32(REG_FW_DBG7)? & 0xFFFF_FF00;
        let ctrl = io.read32(REG_MCUFW_CTRL)?;
        let hint = if key == ILLEGAL_KEY_GROUP {
            " (invalid fw key)"
        } else {
            ""
        };
        return Err(DriverError::Firmware(format!(
            "firmware not ready: MCUFW_CTRL=0x{ctrl:08X}{hint}"
        )));
    }
    log::info!("firmware {}.{} running (MCUFW_CTRL ready)", fw.version, fw.subversion);
    Ok(())
}

/// First three firmware offload commands after a fresh download (rtw88 fw.c).
pub(crate) fn calibrate<T: Transport>(io: &mut T, cut: u8, rfe: u8) -> Result<()> {
    use crate::tx::{QSEL_H2C, TxPktInfo, fill_tx_desc};
    let fifo = crate::mac::fifo_conf();
    let boundary = fifo.txff_pg_num - RSVD_PG_FW_TXBUF_NUM - fifo.rsvd_boundary;
    let desc = fill_tx_desc(&TxPktInfo {
        qsel: QSEL_H2C,
        tx_pkt_size: 32,
        ls: true,
        ..Default::default()
    });
    // A warm chip can retain the completion signature from an earlier request.
    crate::phy::write_rf(io, 0x08, RFREG_MASK, 0)?;
    for (seq, (subcommand, length, argument)) in [
        (0x0d, 12, [0, 0, boundary as u8, 0]), // general information
        (0x11, 16, [rfe, 4, cut, 0x11]),       // 1T1R, TX/RX antenna A
        (0x0e, 9, [0; 4]),                     // IQK, no association
    ]
    .into_iter()
    .enumerate()
    {
        let mut packet = vec![0; TX_DESC_SIZE + 32];
        packet[..TX_DESC_SIZE].copy_from_slice(&desc);
        let cmd = &mut packet[TX_DESC_SIZE..];
        cmd[..8].copy_from_slice(&[1, 0xff, subcommand, 0, length, 0, seq as u8, 0]);
        cmd[8..12].copy_from_slice(&argument);
        io.submit_tx_owned(QSEL_H2C, packet)?;
    }
    for _ in 0..300 {
        if crate::phy::read_rf(io, 0x08, RFREG_MASK)? == 0xabcde {
            crate::phy::write_rf(io, 0x08, RFREG_MASK, 0)?;
            let failed = io.read8(0x1bf0)?;
            if failed != 0 {
                return Err(DriverError::Firmware(format!("IQK failure mask {failed:#04x}")));
            }
            return Ok(());
        }
        io.delay_us(20_000);
    }
    Err(DriverError::Timeout("firmware IQ calibration".into()))
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// dmem 0x80 바이트, imem 0x1000 바이트 (청크 경계 + ZLP 패딩 경로 검증용) 테스트 이미지.
    pub fn test_image() -> Vec<u8> {
        let mut d = vec![0u8; FW_HDR_SIZE];
        d[0..2].copy_from_slice(&FW_SIGNATURE_8821C.to_le_bytes());
        d[4] = 27;
        d[0x20..0x24].copy_from_slice(&(0x8020_0000u32).to_le_bytes());
        d[0x24..0x28].copy_from_slice(&0x80u32.to_le_bytes());
        d[0x30..0x34].copy_from_slice(&0x1000u32.to_le_bytes());
        d[0x3C..0x40].copy_from_slice(&(0x8003_0000u32).to_le_bytes());
        d.extend((0..(0x80 + 8 + 0x1000 + 8)).map(|i| i as u8));
        d
    }

    #[test]
    fn header_parse_and_size_check() {
        let fw = Firmware::from_bytes(&test_image()).unwrap();
        assert_eq!(
            (fw.dmem_addr, fw.dmem_size, fw.imem_addr, fw.imem_size),
            (0x0020_0000, 0x88, 0x0003_0000, 0x1008)
        );
        let mut bad = test_image();
        bad.push(0);
        assert!(Firmware::from_bytes(&bad).is_err());
        bad[0] = 0x92;
        assert!(Firmware::from_bytes(&bad).is_err());
    }

    #[test]
    fn bundled_firmware_header() {
        let path = concat!(env!("CARGO_MANIFEST_DIR"), "/../../assets/firmware/rtw8821c_fw.bin");
        let fw = Firmware::from_file(path).unwrap();
        assert_eq!(fw.data.len(), 139_472);
        assert!(fw.imem_size > 0 && fw.dmem_size > 0);
    }

    #[test]
    fn calibration_requires_firmware_completion() {
        use crate::io::mock::MockDevice;
        let mut io = MockDevice::new();
        assert!(matches!(calibrate(&mut io, 0, 0), Err(DriverError::Timeout(_))));
        // 300 polls of 20 ms, plus the 13 us settle time of the RF write that clears a stale signature.
        assert_eq!(io.delayed_us, 6_000_013);
        io.set32(RF_BASE_ADDR + 4 * 8, 0xabcde);
        io.set32(0x1bf0, 1);
        assert!(matches!(calibrate(&mut io, 0, 0), Err(DriverError::Firmware(_))));
    }

    #[test]
    fn section_lengths_include_checksum_without_wraparound() {
        let mut image = test_image();
        image[0x18] |= 0x10;
        image[0x34..0x38].copy_from_slice(&3u32.to_le_bytes());
        image.extend([0; 11]);
        assert_eq!(Firmware::from_bytes(&image).unwrap().emem_size, 11);
        for offset in [0x24, 0x30, 0x34] {
            let mut bad = image.clone();
            bad[offset..offset + 4].copy_from_slice(&u32::MAX.to_le_bytes());
            assert!(matches!(Firmware::from_bytes(&bad), Err(DriverError::Firmware(_))));
        }
        assert!(Firmware::from_bytes(&image[..FW_HDR_SIZE - 1]).is_err());
    }

    #[test]
    fn invalid_download_layout_and_empty_mask_do_no_io() {
        use crate::io::mock::MockDevice;
        let mut io = MockDevice::new();
        let mut fw = Firmware::from_bytes(&test_image()).unwrap();
        fw.imem_addr = u32::MAX;
        assert!(matches!(
            download_firmware(&mut io, &fw, 0),
            Err(DriverError::Firmware(_))
        ));
        fw.imem_addr = 0;
        fw.data.pop();
        assert!(matches!(
            download_firmware(&mut io, &fw, 0),
            Err(DriverError::Firmware(_))
        ));
        ltecoex_write_mask(&mut io, 0, 0, 1).unwrap();
        assert!(io.writes.is_empty());
    }

    #[test]
    fn dma_checksum_failure_restores_queue_registers() {
        use crate::io::mock::{MockDevice, put32};
        let mut io = MockDevice::new();
        io.set32(REG_LTECOEX_CTRL, LTECOEX_READY);
        io.set32(REG_CR, 0x125A);
        io.set32(REG_FIFOPAGE_INFO_1, 0xABCD);
        io.set32(REG_TXDMA_PQ_MAP, 0x3400);
        io.set32(REG_BCN_CTRL, 0x5A);
        io.hook = Some(Box::new(|mem, addr, data| {
            if addr == REG_DDMA_CH0CTRL && data[3] & 0x80 != 0 {
                put32(mem, addr, BIT_DDMACH0_CHKSUM_STS);
            }
        }));
        let fw = Firmware::from_bytes(&test_image()).unwrap();
        let err = download_firmware(&mut io, &fw, 7).unwrap_err();
        assert!(matches!(err, DriverError::Firmware(s) if s.contains("DDMA checksum")));
        assert_eq!(io.get16(REG_CR), 0x125A);
        assert_eq!(io.get16(REG_FIFOPAGE_INFO_1), 0xABCD);
        assert_eq!(io.get8(REG_TXDMA_PQ_MAP + 1), 0x34);
        assert_eq!(io.get8(REG_BCN_CTRL), 0x5A);
        assert_eq!(io.get16(REG_FIFOPAGE_CTRL_2), 7 | BIT_BCN_VALID_V1);
        assert_eq!(io.get16(REG_MCUFW_CTRL) & BIT_MCUFWDL_EN, 0);
    }
}
