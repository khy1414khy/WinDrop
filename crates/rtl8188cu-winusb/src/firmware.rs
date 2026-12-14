//! 외부 펌웨어(`rtl8192cufw_*.bin`) 파싱 및 8051 MCU 다운로드.
//!
//! 절차: CPU enable → `MCUFWDL` 다운로드 enable → 4KiB 페이지 단위로 `0x82` 페이지 선택 후
//! `0x1000..0x1FFF` 윈도우에 블록 쓰기 → 다운로드 disable → `FWDL_CHKSUM_RPT` 폴링 →
//! `MCUFWDL_RDY` 설정 → `WINTINI_RDY` 폴링. 실패 시 전체 시퀀스를 재시도한다.

use thiserror::Error;

use crate::error::{DriverError, Result};
use crate::io::RegIo;
use crate::regs::*;

pub const FW_HEADER_LEN: usize = 32;
/// 제어 전송 1회당 블록 쓰기 크기.
pub const FW_BLOCK_SIZE: usize = 64;

#[derive(Debug, Error, PartialEq, Eq)]
pub enum FirmwareError {
    #[error("firmware image is empty")]
    Empty,
    #[error("firmware too large: {0} bytes (max {max})", max = FW_PAGE_SIZE * FW_MAX_PAGES)]
    TooLarge(usize),
    #[error("truncated firmware header ({0} bytes)")]
    TruncatedHeader(usize),
    #[error("firmware header declares {declared} bytes of RAM code, found {actual}")]
    CodeSize { declared: u16, actual: usize },
    #[error("firmware signature 0x{found:04X} does not match chip (expected 0x{expected:04X})")]
    SignatureMismatch { found: u16, expected: u16 },
    #[error("FWDL_CHKSUM_RPT not set after download (checksum failure)")]
    ChecksumTimeout,
    #[error("WINTINI_RDY not set: firmware did not start")]
    StartTimeout,
}

/// 32바이트 RTL92C 펌웨어 헤더.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FirmwareHeader {
    pub signature: u16,
    pub category: u8,
    pub function: u8,
    pub version: u16,
    pub subversion: u8,
    pub month: u8,
    pub date: u8,
    pub hour: u8,
    pub minute: u8,
    pub ram_code_size: u16,
    pub svn_index: u32,
}

impl FirmwareHeader {
    /// 헤더 존재 여부: `signature & 0xFFF0` 가 `0x88C0`/`0x92C0` (또는 8723A `0x2300`).
    pub fn is_known_signature(sig: u16) -> bool {
        matches!(sig & 0xFFF0, 0x88C0 | 0x92C0 | 0x2300)
    }

    pub fn parse(data: &[u8]) -> Option<Self> {
        if data.len() < FW_HEADER_LEN {
            return None;
        }
        let signature = u16::from_le_bytes([data[0], data[1]]);
        if !Self::is_known_signature(signature) {
            return None;
        }
        Some(Self {
            signature,
            category: data[2],
            function: data[3],
            version: u16::from_le_bytes([data[4], data[5]]),
            subversion: data[6],
            month: data[8],
            date: data[9],
            hour: data[10],
            minute: data[11],
            ram_code_size: u16::from_le_bytes([data[12], data[13]]),
            svn_index: u32::from_le_bytes([data[16], data[17], data[18], data[19]]),
        })
    }
}

/// 파싱된 펌웨어 이미지 (헤더 제거, 4바이트 정렬 패딩 적용).
#[derive(Debug, Clone)]
pub struct Firmware {
    pub header: Option<FirmwareHeader>,
    pub code: Vec<u8>,
}

impl Firmware {
    pub fn from_bytes(raw: &[u8]) -> std::result::Result<Self, FirmwareError> {
        let header = FirmwareHeader::parse(raw);
        if header.is_none()
            && let Some(sig) = raw.first_chunk::<2>()
            && FirmwareHeader::is_known_signature(u16::from_le_bytes(*sig))
        {
            return Err(FirmwareError::TruncatedHeader(raw.len()));
        }
        let body = if header.is_some() { &raw[FW_HEADER_LEN..] } else { raw };
        if body.is_empty() {
            return Err(FirmwareError::Empty);
        }
        if body.len() > FW_PAGE_SIZE * FW_MAX_PAGES {
            return Err(FirmwareError::TooLarge(body.len()));
        }
        if let Some(h) = header
            && usize::from(h.ram_code_size) != body.len()
        {
            return Err(FirmwareError::CodeSize { declared: h.ram_code_size, actual: body.len() });
        }
        let mut code = body.to_vec();
        // 92C normal chip: 4바이트 배수로 더미 패딩.
        code.resize(code.len().next_multiple_of(4), 0);
        Ok(Self { header, code })
    }

    pub fn from_file(path: impl AsRef<std::path::Path>) -> Result<Self> {
        let raw = std::fs::read(path)?;
        Ok(Self::from_bytes(&raw)?)
    }

    /// 칩 종류와 헤더 시그니처 일치 검사 (헤더 없는 이미지는 통과).
    pub fn check_signature(&self, expected: u16) -> std::result::Result<(), FirmwareError> {
        match self.header {
            // The bundled RTL8192CU USB firmware also carries the 88C family signature.
            Some(h) if h.signature & 0xFFF0 != expected & 0xFFF0
                && !(expected & 0xFFF0 == 0x92C0 && h.signature & 0xFFF0 == 0x88C0) => {
                Err(FirmwareError::SignatureMismatch { found: h.signature, expected })
            }
            _ => Ok(()),
        }
    }

    pub fn pages(&self) -> impl Iterator<Item = (u8, &[u8])> {
        self.code.chunks(FW_PAGE_SIZE).enumerate().map(|(i, c)| (i as u8, c))
    }
}

#[derive(Debug, Clone, Copy)]
pub struct FwDownloadConfig {
    pub checksum_timeout_us: u32,
    pub start_timeout_us: u32,
    pub poll_interval_us: u32,
    /// Maximum total attempts, including the first. Zero permits one attempt.
    pub retries: u32,
}

impl Default for FwDownloadConfig {
    fn default() -> Self {
        Self { checksum_timeout_us: 100_000, start_timeout_us: 500_000, poll_interval_us: 50, retries: 3 }
    }
}

/// 펌웨어를 다운로드하고 MCU 가 기동할 때까지 대기.
pub fn download_firmware<R: RegIo + ?Sized>(io: &mut R, fw: &Firmware, cfg: &FwDownloadConfig) -> Result<()> {
    if fw.code.is_empty() {
        return Err(FirmwareError::Empty.into());
    }
    if fw.code.len() > FW_PAGE_SIZE * FW_MAX_PAGES {
        return Err(FirmwareError::TooLarge(fw.code.len()).into());
    }
    let attempts = cfg.retries.max(1);
    let mut last_err = None;
    for attempt in 1..=attempts {
        match download_once(io, fw, cfg) {
            Ok(()) => {
                log::info!("firmware started (attempt {attempt}/{attempts}, {} bytes)", fw.code.len());
                return Ok(());
            }
            Err(e) => {
                if matches!(e, DriverError::Disconnected | DriverError::DeviceNotFound) {
                    return Err(e);
                }
                log::warn!("firmware download attempt {attempt}/{attempts} failed: {e}");
                last_err = Some(e);
            }
        }
    }
    Err(last_err.expect("at least one attempt"))
}

fn download_once<R: RegIo + ?Sized>(io: &mut R, fw: &Firmware, cfg: &FwDownloadConfig) -> Result<()> {
    // 이미 RAM 코드로 실행 중이면 MCU 상태 초기화.
    if io.read8(REG_MCUFWDL)? as u32 & RAM_DL_SEL != 0 {
        io.write8(REG_MCUFWDL, 0x00)?;
    }

    // 8051 CPU enable.
    let v = io.read8(REG_SYS_FUNC_EN + 1)?;
    io.write8(REG_SYS_FUNC_EN + 1, v | FEN_CPUEN)?;

    // 다운로드 enable + 이전 checksum 보고 비트 클리어(W1C).
    let v = io.read8(REG_MCUFWDL)?;
    let v = v & !((MCUFWDL_RDY | WINTINI_RDY) as u8);
    io.write8(REG_MCUFWDL, v | MCUFWDL_EN as u8 | FWDL_CHKSUM_RPT as u8)?;
    let transfer = (|| -> Result<()> {
        let v = io.read8(REG_MCUFWDL_PAGE)?;
        io.write8(REG_MCUFWDL_PAGE, v & !MCUFWDL_PAGE_ROM_DLEN)?;
        for (page, data) in fw.pages() {
            let v = io.read8(REG_MCUFWDL_PAGE)?;
            io.write8(REG_MCUFWDL_PAGE, (v & 0xF8) | page)?;
            for (i, chunk) in data.chunks(FW_BLOCK_SIZE).enumerate() {
                io.write_block(FW_START_ADDRESS + (i * FW_BLOCK_SIZE) as u16, chunk)?;
            }
        }
        Ok(())
    })();
    if matches!(transfer, Err(DriverError::Disconnected | DriverError::DeviceNotFound)) {
        return transfer;
    }

    // Acknowledge the W1C checksum only at the start of an attempt.
    let disable = io.read8(REG_MCUFWDL).and_then(|v| io.write8(REG_MCUFWDL, v & !((MCUFWDL_EN | FWDL_CHKSUM_RPT) as u8)));
    transfer.and(disable).and(io.write8(REG_MCUFWDL + 1, 0x00))?;

    if !io.poll32(REG_MCUFWDL, FWDL_CHKSUM_RPT, FWDL_CHKSUM_RPT, cfg.checksum_timeout_us, cfg.poll_interval_us)? {
        return Err(DriverError::Firmware(FirmwareError::ChecksumTimeout));
    }

    let v = io.read32(REG_MCUFWDL)?;
    io.write32(REG_MCUFWDL, (v | MCUFWDL_RDY) & !WINTINI_RDY)?;

    if !io.poll32(REG_MCUFWDL, WINTINI_RDY, WINTINI_RDY, cfg.start_timeout_us, cfg.poll_interval_us)? {
        return Err(DriverError::Firmware(FirmwareError::StartTimeout));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::io::mock::MockDevice;

    fn image(sig: u16, body_len: usize) -> Vec<u8> {
        let mut v = vec![0u8; FW_HEADER_LEN];
        v[0..2].copy_from_slice(&sig.to_le_bytes());
        v[4..6].copy_from_slice(&0x0050u16.to_le_bytes()); // version 80
        v[6] = 1;
        v[8] = 11; // month
        v[9] = 18; // date
        v[12..14].copy_from_slice(&(body_len as u16).to_le_bytes());
        v.extend((0..body_len).map(|i| (i % 251) as u8));
        v
    }

    #[test]
    fn header_parse_88c_and_92c() {
        let h = FirmwareHeader::parse(&image(0x88C1, 16)).unwrap();
        assert_eq!(h.signature, 0x88C1);
        assert_eq!(h.version, 0x50);
        assert_eq!(h.subversion, 1);
        assert_eq!((h.month, h.date), (11, 18));
        assert_eq!(h.ram_code_size, 16);
        assert!(FirmwareHeader::parse(&image(0x92C3, 16)).is_some());
        // 알 수 없는 시그니처 / 짧은 입력
        assert!(FirmwareHeader::parse(&image(0x1234, 16)).is_none());
        assert!(FirmwareHeader::parse(&[0xC0, 0x88]).is_none());
    }

    #[test]
    fn header_is_skipped_and_padded() {
        let fw = Firmware::from_bytes(&image(0x88C0, 10)).unwrap();
        assert!(fw.header.is_some());
        assert_eq!(fw.code.len(), 12); // 10 → 4바이트 정렬
        assert_eq!(&fw.code[..10], &(0..10u8).collect::<Vec<_>>()[..]);
        assert_eq!(&fw.code[10..], &[0, 0]);
    }

    #[test]
    fn headerless_image_kept_verbatim() {
        let raw: Vec<u8> = (1..=40).collect();
        let fw = Firmware::from_bytes(&raw).unwrap();
        assert!(fw.header.is_none());
        assert_eq!(fw.code, raw);
    }

    #[test]
    fn rejects_empty_and_oversized() {
        assert_eq!(Firmware::from_bytes(&image(0x92C0, 0)).unwrap_err(), FirmwareError::Empty);
        let big = image(0x92C0, FW_PAGE_SIZE * FW_MAX_PAGES + 1);
        assert!(matches!(Firmware::from_bytes(&big), Err(FirmwareError::TooLarge(_))));
    }

    #[test]
    fn rejects_truncated_recognized_headers_and_wrong_unpadded_size() {
        let raw = image(0x88C1, 5);
        for len in 2..FW_HEADER_LEN {
            assert_eq!(Firmware::from_bytes(&raw[..len]).unwrap_err(), FirmwareError::TruncatedHeader(len));
        }
        for actual in [4, 6, 8] {
            let mut bad = raw.clone();
            bad.resize(FW_HEADER_LEN + actual, 0);
            assert_eq!(Firmware::from_bytes(&bad).unwrap_err(), FirmwareError::CodeSize { declared: 5, actual });
        }
    }

    #[test]
    fn last_firmware_page_fits_and_mutated_images_cannot_wrap_page_selection() {
        let max = FW_MAX_PAGES * FW_PAGE_SIZE;
        let mut fw = Firmware::from_bytes(&image(0x88C0, max - 1)).unwrap();
        assert_eq!(fw.pages().last().unwrap(), (7, &fw.code[max - FW_PAGE_SIZE..]));
        assert_eq!(fw.code.len(), max);
        let mut io = healthy_mcu();
        fw.code.push(0);
        assert!(matches!(download_firmware(&mut io, &fw, &Default::default()),
            Err(DriverError::Firmware(FirmwareError::TooLarge(_)))));
        fw.code.clear();
        assert!(matches!(download_firmware(&mut io, &fw, &Default::default()),
            Err(DriverError::Firmware(FirmwareError::Empty))));
        assert!(io.writes.is_empty());
    }

    #[test]
    fn checksum_report_before_download_disable_survives_w1c_write() {
        let fw = Firmware::from_bytes(&image(0x88C0, 32)).unwrap();
        let mut dev = MockDevice::new();
        dev.hook = Some(Box::new(|mem, addr, data| {
            if addr == FW_START_ADDRESS {
                *mem.entry(REG_MCUFWDL).or_default() |= FWDL_CHKSUM_RPT as u8;
            }
            if addr == REG_MCUFWDL && data.len() == 4 && data[0] & MCUFWDL_RDY as u8 != 0 {
                *mem.entry(addr).or_default() |= WINTINI_RDY as u8;
            }
        }));
        download_firmware(&mut dev, &fw, &FwDownloadConfig { retries: 0, ..Default::default() }).unwrap();
        assert_eq!(dev.writes_to(FW_START_ADDRESS).len(), 1);
    }

    #[test]
    fn disconnect_is_not_retried() {
        #[derive(Default)]
        struct Removed(usize);
        impl RegIo for Removed {
            fn read_block(&mut self, _: u16, _: &mut [u8]) -> Result<()> {
                self.0 += 1;
                Err(DriverError::Disconnected)
            }
            fn write_block(&mut self, _: u16, _: &[u8]) -> Result<()> {
                panic!("write after disconnect")
            }
        }
        let mut io = Removed::default();
        let fw = Firmware::from_bytes(&[1]).unwrap();
        assert!(matches!(download_firmware(&mut io, &fw, &Default::default()), Err(DriverError::Disconnected)));
        assert_eq!(io.0, 1);
    }

    #[test]
    fn signature_check() {
        let fw = Firmware::from_bytes(&image(0x92C1, 8)).unwrap();
        assert!(fw.check_signature(0x92C0).is_ok());
        assert_eq!(
            fw.check_signature(0x88C0),
            Err(FirmwareError::SignatureMismatch { found: 0x92C1, expected: 0x88C0 })
        );
    }

    /// 다운로드 완료(EN 클리어) 시 checksum OK, MCUFWDL_RDY 설정 시 WINTINI_RDY 를 세우는 mock.
    fn healthy_mcu() -> MockDevice {
        let mut dev = MockDevice::new();
        dev.hook = Some(Box::new(|mem, addr, data| {
            if addr == REG_MCUFWDL && data.len() == 1 && data[0] & MCUFWDL_EN as u8 == 0 {
                *mem.entry(REG_MCUFWDL).or_default() |= FWDL_CHKSUM_RPT as u8;
            }
            if addr == REG_MCUFWDL && data.len() == 4 && data[0] & MCUFWDL_RDY as u8 != 0 {
                *mem.entry(REG_MCUFWDL).or_default() |= WINTINI_RDY as u8;
            }
        }));
        dev
    }

    #[test]
    fn download_writes_pages_into_window() {
        let fw = Firmware::from_bytes(&image(0x88C0, FW_PAGE_SIZE + 100)).unwrap();
        let mut dev = healthy_mcu();
        download_firmware(&mut dev, &fw, &FwDownloadConfig::default()).unwrap();

        // 페이지 선택 0, 1 순서로 기록
        let pages: Vec<u8> = dev.writes_to(REG_MCUFWDL_PAGE).iter().map(|d| d[0] & 7).collect();
        assert_eq!(&pages[pages.len() - 2..], &[0, 1]);

        // 모든 블록 쓰기는 0x1000..0x1FFF 윈도우 안
        let blocks: Vec<_> = dev.writes.iter().filter(|(a, _)| *a >= FW_START_ADDRESS).collect();
        assert!(blocks.iter().all(|(a, d)| *a as usize + d.len() <= 0x2000));
        let total: usize = blocks.iter().map(|(_, d)| d.len()).sum();
        assert_eq!(total, fw.code.len());
        // 두 번째 페이지 첫 블록 = code[4096..]
        let second = blocks.iter().filter(|(a, _)| *a == FW_START_ADDRESS).nth(1).unwrap();
        assert_eq!(&second.1[..], &fw.code[FW_PAGE_SIZE..FW_PAGE_SIZE + FW_BLOCK_SIZE]);

        assert_ne!(dev.get8(REG_SYS_FUNC_EN + 1) & FEN_CPUEN, 0);
        let fwdl = dev.get32(REG_MCUFWDL);
        assert_ne!(fwdl & MCUFWDL_RDY, 0);
        assert_ne!(fwdl & WINTINI_RDY, 0);
        assert_eq!(fwdl & MCUFWDL_EN, 0);
    }

    #[test]
    fn checksum_timeout_retries_then_fails() {
        let fw = Firmware::from_bytes(&image(0x88C0, 64)).unwrap();
        let mut dev = MockDevice::new(); // checksum 비트를 절대 세우지 않음
        let cfg = FwDownloadConfig { checksum_timeout_us: 1000, poll_interval_us: 100, retries: 3, ..Default::default() };
        let err = download_firmware(&mut dev, &fw, &cfg).unwrap_err();
        assert!(matches!(err, DriverError::Firmware(FirmwareError::ChecksumTimeout)));
        assert_eq!(dev.delayed_us, 3 * 1000);
        let block_writes = dev.writes.iter().filter(|(a, _)| *a == FW_START_ADDRESS).count();
        assert_eq!(block_writes, 3);
    }

    #[test]
    fn start_timeout_reported() {
        let fw = Firmware::from_bytes(&image(0x88C0, 64)).unwrap();
        let mut dev = MockDevice::new();
        dev.hook = Some(Box::new(|mem, addr, data| {
            if addr == REG_MCUFWDL && data.len() == 1 && data[0] & 1 == 0 {
                *mem.entry(REG_MCUFWDL).or_default() |= FWDL_CHKSUM_RPT as u8;
            }
        }));
        let cfg = FwDownloadConfig { start_timeout_us: 500, poll_interval_us: 100, retries: 1, ..Default::default() };
        let err = download_firmware(&mut dev, &fw, &cfg).unwrap_err();
        assert!(matches!(err, DriverError::Firmware(FirmwareError::StartTimeout)));
    }

    #[test]
    fn retry_succeeds_on_second_attempt() {
        let fw = Firmware::from_bytes(&image(0x88C0, 64)).unwrap();
        let mut dev = MockDevice::new();
        let mut downloads = 0;
        dev.hook = Some(Box::new(move |mem, addr, data| {
            if addr == REG_MCUFWDL && data.len() == 1 && data[0] & 1 == 0 {
                downloads += 1;
                if downloads >= 2 {
                    *mem.entry(REG_MCUFWDL).or_default() |= FWDL_CHKSUM_RPT as u8;
                }
            }
            if addr == REG_MCUFWDL && data.len() == 4 && data[0] & MCUFWDL_RDY as u8 != 0 {
                *mem.entry(REG_MCUFWDL).or_default() |= WINTINI_RDY as u8;
            }
        }));
        let cfg = FwDownloadConfig { checksum_timeout_us: 200, poll_interval_us: 100, ..Default::default() };
        download_firmware(&mut dev, &fw, &cfg).unwrap();
    }
}
