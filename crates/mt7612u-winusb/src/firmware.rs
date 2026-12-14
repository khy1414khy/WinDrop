//! ROM patch / MCU 펌웨어 파싱과 다운로드 (Linux `mt76x2/usb_mcu.c`, `mt76x02_usb_mcu.c`).
//!
//! - ROM patch (`mt7662_rom_patch.bin`): 30바이트 `mt76x02_patch_header` 뒤의 본문을 `0x90000` 에 쓴다.
//! - 펌웨어 (`mt7662.bin`): 32바이트 `mt76x02_fw_header` 뒤에 ILM(`0x80000`)과
//!   DLM(`0x110000`, E3 이상은 `+0x800`)이 이어진다.
//!
//! 각 청크는 FCE DMA 주소/길이를 `MT_VEND_WRITE_FCE` 로 지정한 뒤 in-band 명령 엔드포인트로 보낸다.

use std::path::{Path, PathBuf};

use crate::error::{DriverError, Result};
use crate::io::{CtrlKind, Mt76Io, UsbIo};
use crate::mcu::{CPU_TX_PORT, MCU_MSG_TYPE_CMD, dma_packet};
use crate::regs::*;

pub const ROM_PATCH_FILE: &str = "mt7662_rom_patch.bin";
pub const FIRMWARE_FILE: &str = "mt7662.bin";
pub const PATCH_HEADER_LEN: usize = 30;
pub const FW_HEADER_LEN: usize = 32;
pub const ROM_PATCH_MAX_PAYLOAD: usize = 2048;
pub const FW_MAX_PAYLOAD: usize = 0x3900;
pub const ROM_PATCH_OFFSET: u32 = 0x90000;
pub const ILM_OFFSET: u32 = 0x80000;
pub const DLM_OFFSET: u32 = 0x110000;

/// 빌드 시 포함한 `assets/firmware` 이미지 (현재 디렉터리와 무관하게 동작).
pub const EMBEDDED_ROM_PATCH: &[u8] = include_bytes!("../../../assets/firmware/mt7662_rom_patch.bin");
pub const EMBEDDED_FIRMWARE: &[u8] = include_bytes!("../../../assets/firmware/mt7662.bin");

fn ascii(b: &[u8]) -> String {
    let end = b.iter().position(|&c| c == 0).unwrap_or(b.len());
    String::from_utf8_lossy(&b[..end]).trim_end().to_string()
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RomPatch {
    pub build_time: String,
    pub platform: String,
    pub hw_version: [u8; 4],
    pub patch_version: [u8; 4],
    payload: Vec<u8>,
}

impl RomPatch {
    pub fn parse(bytes: &[u8]) -> Result<Self> {
        if bytes.len() <= PATCH_HEADER_LEN {
            return Err(DriverError::Firmware(format!("ROM patch too short: {} bytes", bytes.len())));
        }
        Ok(Self {
            build_time: ascii(&bytes[..16]),
            platform: ascii(&bytes[16..20]),
            hw_version: bytes[20..24].try_into().unwrap(),
            patch_version: bytes[24..28].try_into().unwrap(),
            payload: bytes[PATCH_HEADER_LEN..].to_vec(),
        })
    }

    pub fn payload(&self) -> &[u8] {
        &self.payload
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct McuFirmware {
    pub ilm_len: u32,
    pub dlm_len: u32,
    pub build_ver: u16,
    pub fw_ver: u16,
    pub build_time: String,
    image: Vec<u8>,
}

impl McuFirmware {
    pub fn parse(bytes: &[u8]) -> Result<Self> {
        if bytes.len() < FW_HEADER_LEN {
            return Err(DriverError::Firmware(format!("firmware too short: {} bytes", bytes.len())));
        }
        let le32 = |o: usize| u32::from_le_bytes(bytes[o..o + 4].try_into().unwrap());
        let (ilm_len, dlm_len) = (le32(0), le32(4));
        let expected = FW_HEADER_LEN as u64 + u64::from(ilm_len) + u64::from(dlm_len);
        if ilm_len == 0 || expected != bytes.len() as u64 {
            return Err(DriverError::Firmware(format!(
                "firmware size {} does not match header (ILM {ilm_len} + DLM {dlm_len})",
                bytes.len()
            )));
        }
        Ok(Self {
            ilm_len,
            dlm_len,
            build_ver: u16::from_le_bytes([bytes[8], bytes[9]]),
            fw_ver: u16::from_le_bytes([bytes[10], bytes[11]]),
            build_time: ascii(&bytes[16..32]),
            image: bytes.to_vec(),
        })
    }

    pub fn ilm(&self) -> &[u8] {
        &self.image[FW_HEADER_LEN..FW_HEADER_LEN + self.ilm_len as usize]
    }

    pub fn dlm(&self) -> &[u8] {
        &self.image[FW_HEADER_LEN + self.ilm_len as usize..]
    }

    /// Linux 표기 `major.minor.patch`.
    pub fn version(&self) -> String {
        let v = self.fw_ver;
        format!("{}.{}.{:02}", (v >> 12) & 0xf, (v >> 8) & 0xf, v & 0xf)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FirmwareSet {
    pub rom_patch: RomPatch,
    pub firmware: McuFirmware,
}

impl FirmwareSet {
    pub fn from_bytes(rom_patch: &[u8], firmware: &[u8]) -> Result<Self> {
        Ok(Self { rom_patch: RomPatch::parse(rom_patch)?, firmware: McuFirmware::parse(firmware)? })
    }

    pub fn embedded() -> Result<Self> {
        Self::from_bytes(EMBEDDED_ROM_PATCH, EMBEDDED_FIRMWARE)
    }

    pub fn from_dir(dir: impl AsRef<Path>) -> Result<Self> {
        let dir = dir.as_ref();
        let read = |name: &str| {
            let path = dir.join(name);
            std::fs::read(&path).map_err(|e| DriverError::Firmware(format!("{}: {e}", path.display())))
        };
        Self::from_bytes(&read(ROM_PATCH_FILE)?, &read(FIRMWARE_FILE)?)
    }

    /// `WINDROP_FIRMWARE_DIR`, 실행 파일/현재 디렉터리 상위의 `assets/firmware` 순으로 찾는다.
    pub fn locate() -> Result<PathBuf> {
        let mut candidates: Vec<PathBuf> =
            std::env::var_os("WINDROP_FIRMWARE_DIR").map(PathBuf::from).into_iter().collect();
        if let Ok(exe) = std::env::current_exe() {
            candidates.extend(exe.ancestors().skip(1).take(4).map(|d| d.join("assets/firmware")));
        }
        if let Ok(cwd) = std::env::current_dir() {
            candidates.extend(cwd.ancestors().take(4).map(|d| d.join("assets/firmware")));
        }
        candidates
            .into_iter()
            .find(|d| d.join(ROM_PATCH_FILE).is_file() && d.join(FIRMWARE_FILE).is_file())
            .ok_or_else(|| DriverError::Firmware(format!("{ROM_PATCH_FILE} / {FIRMWARE_FILE} not found")))
    }
}

/// `__mt76x02u_mcu_fw_send_data` 의 USB 버퍼: TXINFO(len = 원래 길이) + 청크 + 4바이트 정렬 + 4바이트 0.
pub fn fw_chunk_packet(chunk: &[u8]) -> Vec<u8> {
    let mut packet = dma_packet(chunk, CPU_TX_PORT, MCU_MSG_TYPE_CMD);
    let info = (chunk.len() as u32 & 0xffff) | (CPU_TX_PORT << 27) | MCU_MSG_TYPE_CMD;
    packet[..4].copy_from_slice(&info.to_le_bytes());
    packet
}

/// `mt76x02u_mcu_fw_send_data`.
pub fn send_fw_data<I: UsbIo + ?Sized>(io: &mut I, data: &[u8], max_payload: usize, offset: u32) -> Result<()> {
    let max_len = max_payload - 8;
    for (i, chunk) in data.chunks(max_len).enumerate() {
        let dst = offset + (i * max_len) as u32;
        io.single_wr(VEND_WRITE_FCE, FCE_DMA_ADDR, dst)?;
        io.single_wr(VEND_WRITE_FCE, FCE_DMA_LEN, (chunk.len().next_multiple_of(4) as u32) << 16)?;
        io.send_cmd(&fw_chunk_packet(chunk))?;
        let idx = io.rr(TX_CPU_FROM_FCE_CPU_DESC_IDX)?;
        io.wr(TX_CPU_FROM_FCE_CPU_DESC_IDX, idx.wrapping_add(1))?;
        io.delay_us(5_000);
    }
    Ok(())
}

fn fw_reset<I: UsbIo + ?Sized>(io: &mut I) -> Result<()> {
    io.ctrl_out(CtrlKind::Vendor, VEND_DEV_MODE, DEV_MODE_FW_RESET, 0, &[])
}

fn enable_usb_dma<I: UsbIo + ?Sized>(io: &mut I) -> Result<()> {
    let val = USB_DMA_CFG_RX_BULK_EN | USB_DMA_CFG_TX_BULK_EN | (0x20 & USB_DMA_CFG_RX_BULK_AGG_TOUT);
    io.wr(cfg(USB_U3DMA_CFG), val)
}

fn setup_fce<I: UsbIo + ?Sized>(io: &mut I) -> Result<()> {
    io.wr(FCE_PSE_CTRL, 1)?;
    io.wr(TX_CPU_FROM_FCE_BASE_PTR, 0x400230)?;
    io.wr(TX_CPU_FROM_FCE_MAX_COUNT, 1)?;
    io.wr(FCE_PDMA_GLOBAL_CONF, 0x44)?;
    io.wr(FCE_SKIP_FS, 0x3)
}

const ENABLE_PATCH: [u8; 11] = [0x6f, 0xfc, 0x08, 0x01, 0x20, 0x04, 0x00, 0x00, 0x00, 0x09, 0x00];
const RESET_WMT: [u8; 8] = [0x6f, 0xfc, 0x05, 0x01, 0x07, 0x01, 0x00, 0x04];

/// `mt76x2u_mcu_load_rom_patch`. 이미 적용되어 있으면 `Ok(false)`.
/// MT7662U/MT7632U (`chip != 0x7612`)는 BT 와 공유하는 semaphore 를 잡는다.
pub fn load_rom_patch<I: UsbIo + ?Sized>(io: &mut I, patch: &RomPatch, chip: u16, rev: u16) -> Result<bool> {
    let rom_protect = chip != 0x7612;
    if rom_protect && !io.poll(MCU_SEMAPHORE_03, 1, 1, 600_000)? {
        return Err(DriverError::Timeout("hardware semaphore for ROM patch".into()));
    }
    let result = load_rom_patch_locked(io, patch, rev, rom_protect);
    if rom_protect {
        io.wr(MCU_SEMAPHORE_03, 1)?;
    }
    result
}

fn load_rom_patch_locked<I: UsbIo + ?Sized>(io: &mut I, patch: &RomPatch, rev: u16, rom_protect: bool) -> Result<bool> {
    let (reg, mask) = if rev >= REV_E3 { (MCU_CLOCK_CTL, 1) } else { (MCU_COM_REG0, 1 << 1) };
    if rom_protect && io.rr(reg)? & mask != 0 {
        log::info!("MT76x2U ROM patch already applied");
        return Ok(false);
    }
    log::info!("MT76x2U ROM patch build {} ({})", patch.build_time, patch.platform);
    enable_usb_dma(io)?;
    fw_reset(io)?;
    io.delay_us(5_000);
    setup_fce(io)?;
    send_fw_data(io, patch.payload(), ROM_PATCH_MAX_PAYLOAD, ROM_PATCH_OFFSET)?;
    io.ctrl_out(CtrlKind::Class, VEND_DEV_MODE, 0x12, 0, &ENABLE_PATCH)?;
    io.ctrl_out(CtrlKind::Class, VEND_DEV_MODE, 0x12, 0, &RESET_WMT)?;
    io.delay_us(20_000);
    if !io.poll(reg, mask, mask, 100_000)? {
        return Err(DriverError::Timeout("ROM patch download".into()));
    }
    Ok(true)
}

/// `mt76x2u_mcu_load_firmware`.
pub fn load_firmware<I: UsbIo + ?Sized>(io: &mut I, fw: &McuFirmware, rev: u16) -> Result<()> {
    log::info!("MT76x2U firmware {} build {:x} ({})", fw.version(), fw.build_ver, fw.build_time);
    fw_reset(io)?;
    io.delay_us(5_000);
    enable_usb_dma(io)?;
    setup_fce(io)?;
    send_fw_data(io, fw.ilm(), FW_MAX_PAYLOAD, ILM_OFFSET)?;
    let dlm_offset = if rev >= REV_E3 { DLM_OFFSET + 0x800 } else { DLM_OFFSET };
    send_fw_data(io, fw.dlm(), FW_MAX_PAYLOAD, dlm_offset)?;
    io.ctrl_out(CtrlKind::Vendor, VEND_DEV_MODE, DEV_MODE_LOAD_IVB, 0, &[])?;
    if !io.poll(MCU_COM_REG0, 1, 1, 100_000)? {
        return Err(DriverError::Timeout("firmware failed to start".into()));
    }
    io.set(MCU_COM_REG0, 1 << 1)?;
    io.wr(FCE_PSE_CTRL, 1)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::io::mock::MockUsb;

    pub const PATCH: &[u8] = EMBEDDED_ROM_PATCH;
    pub const FW: &[u8] = EMBEDDED_FIRMWARE;

    pub fn firmware_set() -> FirmwareSet {
        FirmwareSet::from_bytes(PATCH, FW).unwrap()
    }

    #[test]
    fn parses_real_rom_patch_header() {
        assert_eq!(PATCH.len(), 26_350);
        let p = RomPatch::parse(PATCH).unwrap();
        assert_eq!(p.build_time, "20141115060606a");
        assert_eq!(p.platform, "ALPS");
        assert_eq!(p.hw_version, [0x8a, 0x10, 0x8a, 0x10]);
        assert_eq!(p.payload().len(), 26_350 - PATCH_HEADER_LEN);
        assert_eq!(&p.payload()[..4], &[0xff; 4]);
        assert!(RomPatch::parse(&PATCH[..PATCH_HEADER_LEN]).is_err());
    }

    #[test]
    fn parses_real_firmware_header() {
        assert_eq!(FW.len(), 81_908);
        let fw = McuFirmware::parse(FW).unwrap();
        assert_eq!((fw.ilm_len, fw.dlm_len), (64_448, 17_428));
        assert_eq!((fw.build_ver, fw.fw_ver), (0x0001, 0x0000));
        assert_eq!(fw.version(), "0.0.00");
        assert_eq!(fw.build_time, "201507311614____");
        assert_eq!(fw.ilm().len() + fw.dlm().len() + FW_HEADER_LEN, FW.len());
        assert_eq!(&fw.ilm()[..4], &FW[32..36]);
        assert_eq!(fw.dlm().last(), FW.last());
        assert!(McuFirmware::parse(&FW[..FW.len() - 1]).is_err());
        assert!(McuFirmware::parse(&FW[..16]).is_err());
        let mut bad = FW.to_vec();
        bad[..4].copy_from_slice(&0u32.to_le_bytes());
        assert!(McuFirmware::parse(&bad).is_err());
    }

    #[test]
    fn loads_firmware_from_the_assets_directory() {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets/firmware");
        assert_eq!(FirmwareSet::from_dir(&dir).unwrap(), firmware_set());
        assert_eq!(FirmwareSet::embedded().unwrap(), firmware_set());
        assert!(FirmwareSet::from_dir(dir.join("missing")).is_err());
    }

    #[test]
    fn chunk_packet_layout() {
        let p = fw_chunk_packet(&[1, 2, 3, 4, 5]);
        assert_eq!(p.len(), 4 + 8 + 4);
        let info = u32::from_le_bytes(p[..4].try_into().unwrap());
        assert_eq!(info & 0xffff, 5);
        assert_eq!((info >> 27) & 7, CPU_TX_PORT);
        assert_eq!(info >> 30, 1);
        assert_eq!(&p[4..9], &[1, 2, 3, 4, 5]);
        assert!(p[9..].iter().all(|&b| b == 0));
    }

    #[test]
    fn rom_patch_download_chunks_and_semaphore() {
        let fw = firmware_set();
        let mut io = MockUsb::new();
        io.put(ASIC_VERSION, 0x7662_0044);
        io.put(MCU_SEMAPHORE_03, 1);
        assert!(load_rom_patch(&mut io, &fw.rom_patch, 0x7662, 0x0044).unwrap());
        let n = fw.rom_patch.payload().len().div_ceil(ROM_PATCH_MAX_PAYLOAD - 8);
        assert_eq!((io.cmds.len(), n), (13, 13));
        let addrs: Vec<_> = io.fce.iter().filter(|(o, _)| *o == FCE_DMA_ADDR).map(|&(_, v)| v).collect();
        assert_eq!(addrs[..3], [0x90000, 0x90000 + 2040, 0x90000 + 4080]);
        assert_eq!(io.get(TX_CPU_FROM_FCE_CPU_DESC_IDX), n as u32);
        let class: Vec<_> = io.ctrl.iter().filter(|c| c.kind == CtrlKind::Class).map(|c| c.data.clone()).collect();
        assert_eq!(class, [ENABLE_PATCH.to_vec(), RESET_WMT.to_vec()]);
        assert_eq!(io.writes_to(MCU_SEMAPHORE_03), [1]);
        let before = io.cmds.len();
        assert!(!load_rom_patch(&mut io, &fw.rom_patch, 0x7662, 0x0044).unwrap());
        assert_eq!(io.cmds.len(), before);
    }

    #[test]
    fn pre_e3_patch_uses_com_bit_one_independently_of_firmware_ready() {
        let fw = firmware_set();
        let mut io = MockUsb::new();
        io.put(ASIC_VERSION, 0x7662_0011);
        io.put(MCU_SEMAPHORE_03, 1);
        io.put(MCU_COM_REG0, 1);
        io.put(MCU_CLOCK_CTL, 1);
        assert!(load_rom_patch(&mut io, &fw.rom_patch, 0x7662, 0x11).unwrap());
        assert_eq!(io.get(MCU_COM_REG0), 2);
        assert!(!load_rom_patch(&mut io, &fw.rom_patch, 0x7662, 0x11).unwrap());
        assert_eq!(io.writes_to(MCU_SEMAPHORE_03), [1, 1]);
    }

    #[test]
    fn mt7612_skips_semaphore_and_semaphore_timeout_fails() {
        let fw = firmware_set();
        let mut io = MockUsb::new();
        io.put(ASIC_VERSION, 0x7612_0044);
        io.put(MCU_CLOCK_CTL, 1);
        assert!(load_rom_patch(&mut io, &fw.rom_patch, 0x7612, 0x0044).unwrap());
        assert!(io.writes_to(MCU_SEMAPHORE_03).is_empty());
        let mut io = MockUsb::new();
        assert!(matches!(load_rom_patch(&mut io, &fw.rom_patch, 0x7662, 0x0044), Err(DriverError::Timeout(_))));
        assert!(io.cmds.is_empty());
    }

    #[test]
    fn firmware_download_places_ilm_and_dlm() {
        let fw = firmware_set();
        for (rev, dlm) in [(0x0044, DLM_OFFSET + 0x800), (0x0011, DLM_OFFSET)] {
            let mut io = MockUsb::new();
            load_firmware(&mut io, &fw.firmware, rev).unwrap();
            let max = FW_MAX_PAYLOAD - 8;
            assert_eq!(io.cmds.len(), 64_448usize.div_ceil(max) + 17_428usize.div_ceil(max));
            let addrs: Vec<_> = io.fce.iter().filter(|(o, _)| *o == FCE_DMA_ADDR).map(|&(_, v)| v).collect();
            assert_eq!((addrs[0], addrs[5]), (ILM_OFFSET, dlm));
            let total: usize =
                io.cmds.iter().map(|c| (u32::from_le_bytes(c[..4].try_into().unwrap()) & 0xffff) as usize).sum();
            assert_eq!(total, 64_448 + 17_428);
            assert_eq!(&io.cmds[5][4..8], &fw.firmware.dlm()[..4]);
            assert_eq!(io.get(MCU_COM_REG0) & 3, 3);
        }
    }

    #[test]
    fn firmware_start_timeout_is_reported() {
        let mut io = MockUsb::new();
        io.ignore_ivb = true;
        let fw = firmware_set();
        assert!(matches!(load_firmware(&mut io, &fw.firmware, 0x44), Err(DriverError::Timeout(_))));
    }
}
