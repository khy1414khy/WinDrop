//! 레지스터/벌크 I/O 추상화. 실제 USB 전송(`usb::UsbTransport`)과 단위 테스트용 mock 이 공유한다.

use crate::error::Result;

/// 벤더 제어 요청(0x05) 기반 MAC/BB 레지스터 접근.
pub trait RegIo {
    fn read_block(&mut self, addr: u16, buf: &mut [u8]) -> Result<()>;
    fn write_block(&mut self, addr: u16, data: &[u8]) -> Result<()>;

    /// 마이크로초 지연. mock 에서는 가상 시간으로 대체된다.
    fn delay_us(&mut self, us: u32) {
        std::thread::sleep(std::time::Duration::from_micros(us as u64));
    }

    fn read8(&mut self, addr: u16) -> Result<u8> {
        let mut b = [0u8; 1];
        self.read_block(addr, &mut b)?;
        Ok(b[0])
    }
    fn read16(&mut self, addr: u16) -> Result<u16> {
        let mut b = [0u8; 2];
        self.read_block(addr, &mut b)?;
        Ok(u16::from_le_bytes(b))
    }
    fn read32(&mut self, addr: u16) -> Result<u32> {
        let mut b = [0u8; 4];
        self.read_block(addr, &mut b)?;
        Ok(u32::from_le_bytes(b))
    }
    fn write8(&mut self, addr: u16, v: u8) -> Result<()> {
        self.write_block(addr, &[v])
    }
    fn write16(&mut self, addr: u16, v: u16) -> Result<()> {
        self.write_block(addr, &v.to_le_bytes())
    }
    fn write32(&mut self, addr: u16, v: u32) -> Result<()> {
        self.write_block(addr, &v.to_le_bytes())
    }
    /// `(reg & !mask) | (value & mask)` read-modify-write.
    fn write32_mask(&mut self, addr: u16, mask: u32, value: u32) -> Result<()> {
        if mask == u32::MAX {
            return self.write32(addr, value);
        }
        let cur = self.read32(addr)?;
        self.write32(addr, (cur & !mask) | (value & mask))
    }

    /// `(read32(addr) & mask) == value` 가 될 때까지 폴링.
    fn poll32(&mut self, addr: u16, mask: u32, value: u32, timeout_us: u32, interval_us: u32) -> Result<bool> {
        poll_until(self, u64::from(timeout_us), interval_us, |io| Ok(io.read32(addr)? & mask == value))
    }
}

pub(crate) fn poll_until<R: RegIo + ?Sized>(
    io: &mut R,
    mut remaining_us: u64,
    interval_us: u32,
    mut ready: impl FnMut(&mut R) -> Result<bool>,
) -> Result<bool> {
    loop {
        if ready(io)? {
            return Ok(true);
        }
        if remaining_us == 0 {
            return Ok(false);
        }
        let delay = remaining_us.min(u64::from(interval_us.max(1))) as u32;
        io.delay_us(delay);
        remaining_us -= u64::from(delay);
    }
}

/// 벌크 IN/OUT 파이프 접근.
pub trait BulkIo {
    /// 완성된 TX 패킷(디스크립터 + payload)을 bulk OUT 큐에 제출.
    fn submit_tx(&mut self, packet: &[u8]) -> Result<()>;
    /// 완료된 bulk IN 버퍼 하나를 non-blocking 으로 가져온다.
    fn poll_rx(&mut self) -> Result<Option<Vec<u8>>>;
    fn poll_rx_with<R>(&mut self, process: impl FnOnce(&[u8]) -> R) -> Result<Option<R>> where Self: Sized {
        Ok(self.poll_rx()?.as_deref().map(process))
    }
    /// Bulk OUT 엔드포인트 max packet size (HS=512, FS=64). ZLP guard 계산에 사용.
    fn out_max_packet_size(&self) -> usize;
    /// Bulk OUT 엔드포인트 개수 (1..=3).
    fn bulk_out_count(&self) -> usize {
        2
    }
}

/// 레지스터 I/O + 벌크 I/O 를 모두 제공하는 전송 계층.
pub trait Transport: RegIo + BulkIo + Send {}
impl<T: RegIo + BulkIo + Send> Transport for T {}

#[cfg(test)]
pub(crate) mod mock {
    use super::*;
    use std::collections::{HashMap, VecDeque};

    pub type Hook = Box<dyn FnMut(&mut HashMap<u16, u8>, u16, &[u8]) + Send>;

    /// 바이트 단위 레지스터 메모리 + 쓰기 기록 + 쓰기 훅을 갖는 mock 디바이스.
    #[derive(Default)]
    pub struct MockDevice {
        pub mem: HashMap<u16, u8>,
        pub writes: Vec<(u16, Vec<u8>)>,
        pub delayed_us: u64,
        pub fail_write: Option<u16>,
        pub hook: Option<Hook>,
        pub tx: Vec<Vec<u8>>,
        pub rx: VecDeque<Vec<u8>>,
        pub max_packet: usize,
    }

    impl MockDevice {
        pub fn new() -> Self {
            Self { max_packet: 512, ..Default::default() }
        }
        pub fn set32(&mut self, addr: u16, v: u32) {
            for (i, b) in v.to_le_bytes().iter().enumerate() {
                self.mem.insert(addr + i as u16, *b);
            }
        }
        pub fn get32(&self, addr: u16) -> u32 {
            let mut b = [0u8; 4];
            for (i, x) in b.iter_mut().enumerate() {
                *x = *self.mem.get(&(addr + i as u16)).unwrap_or(&0);
            }
            u32::from_le_bytes(b)
        }
        pub fn get8(&self, addr: u16) -> u8 {
            *self.mem.get(&addr).unwrap_or(&0)
        }
        pub fn writes_to(&self, addr: u16) -> Vec<Vec<u8>> {
            self.writes.iter().filter(|(a, _)| *a == addr).map(|(_, d)| d.clone()).collect()
        }
    }

    impl RegIo for MockDevice {
        fn read_block(&mut self, addr: u16, buf: &mut [u8]) -> Result<()> {
            for (i, b) in buf.iter_mut().enumerate() {
                *b = *self.mem.get(&(addr.wrapping_add(i as u16))).unwrap_or(&0);
            }
            Ok(())
        }
        fn write_block(&mut self, addr: u16, data: &[u8]) -> Result<()> {
            if self.fail_write == Some(addr) {
                return Err(crate::error::DriverError::Disconnected);
            }
            let checksum = self.get8(crate::regs::REG_MCUFWDL) & crate::regs::FWDL_CHKSUM_RPT as u8;
            self.writes.push((addr, data.to_vec()));
            for (i, b) in data.iter().enumerate() {
                self.mem.insert(addr.wrapping_add(i as u16), *b);
            }
            // FWDL_CHKSUM_RPT 는 write-1-to-clear.
            if addr == crate::regs::REG_MCUFWDL {
                let fwdl = self.mem.entry(addr).or_default();
                *fwdl = (*fwdl & !(crate::regs::FWDL_CHKSUM_RPT as u8)) | (checksum & !data[0]);
            }
            // LLT 쓰기는 즉시 완료된 것으로 처리 (op 비트 클리어).
            if addr == crate::regs::REG_LLT_INIT && data.len() == 4 {
                *self.mem.entry(addr + 3).or_default() &= 0x3F;
            }
            if let Some(mut h) = self.hook.take() {
                h(&mut self.mem, addr, data);
                self.hook = Some(h);
            }
            Ok(())
        }
        fn delay_us(&mut self, us: u32) {
            self.delayed_us += us as u64;
        }
    }

    impl BulkIo for MockDevice {
        fn submit_tx(&mut self, packet: &[u8]) -> Result<()> {
            self.tx.push(packet.to_vec());
            Ok(())
        }
        fn poll_rx(&mut self) -> Result<Option<Vec<u8>>> {
            Ok(self.rx.pop_front())
        }
        fn out_max_packet_size(&self) -> usize {
            self.max_packet
        }
    }
}
