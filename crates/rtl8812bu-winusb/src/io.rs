//! 레지스터/벌크 I/O 추상화. 실제 USB 전송(`usb::UsbTransport`)과 단위 테스트 mock 이 공유한다.

use crate::error::Result;

/// USB 버스 속도 (RX DMA burst 크기 선택용).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UsbSpeed {
    Full,
    High,
    Super,
}

fn shift_of(mask: u32) -> u32 {
    if mask == 0 { 0 } else { mask.trailing_zeros() }
}

/// 벤더 제어 요청(0x05) 기반 레지스터 접근. `*_mask` 는 rtw88 `rtw_read32_mask`/`rtw_write32_mask`
/// 와 같이 값을 mask 의 최하위 비트 위치로 shift 한다.
pub trait RegIo {
    fn read_block(&mut self, addr: u16, buf: &mut [u8]) -> Result<()>;
    fn write_block(&mut self, addr: u16, data: &[u8]) -> Result<()>;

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
    fn read32_mask(&mut self, addr: u16, mask: u32) -> Result<u32> {
        Ok((self.read32(addr)? & mask) >> shift_of(mask))
    }
    fn write32_mask(&mut self, addr: u16, mask: u32, value: u32) -> Result<()> {
        if mask == u32::MAX {
            return self.write32(addr, value);
        }
        let cur = self.read32(addr)?;
        self.write32(addr, (cur & !mask) | ((value << shift_of(mask)) & mask))
    }
    fn write8_mask(&mut self, addr: u16, mask: u8, value: u8) -> Result<()> {
        let cur = self.read8(addr)?;
        let s = shift_of(mask as u32);
        self.write8(addr, (cur & !mask) | ((value << s) & mask))
    }
    fn write8_set(&mut self, addr: u16, bits: u8) -> Result<()> {
        let v = self.read8(addr)?;
        self.write8(addr, v | bits)
    }
    fn write8_clr(&mut self, addr: u16, bits: u8) -> Result<()> {
        let v = self.read8(addr)?;
        self.write8(addr, v & !bits)
    }
    fn write16_set(&mut self, addr: u16, bits: u16) -> Result<()> {
        let v = self.read16(addr)?;
        self.write16(addr, v | bits)
    }
    fn write32_set(&mut self, addr: u16, bits: u32) -> Result<()> {
        let v = self.read32(addr)?;
        self.write32(addr, v | bits)
    }
    fn write32_clr(&mut self, addr: u16, bits: u32) -> Result<()> {
        let v = self.read32(addr)?;
        self.write32(addr, v & !bits)
    }
    /// 0xC00 과 0xE00 (path A/B 미러) 에 동시에 쓴다 (`rtw_write32s_mask`).
    fn write32s_mask(&mut self, addr: u16, mask: u32, value: u32) -> Result<()> {
        self.write32_mask(addr, mask, value)?;
        self.write32_mask(addr + 0x200, mask, value)
    }
    /// rtw88 `check_hw_ready()`: `read32_mask(addr, mask) == target` 을 최대 `tries` 회 폴링.
    fn check_hw_ready(&mut self, addr: u16, mask: u32, target: u32) -> Result<bool> {
        for _ in 0..1000 {
            if self.read32_mask(addr, mask)? == target {
                return Ok(true);
            }
            self.delay_us(10);
        }
        Ok(false)
    }
}

/// 벌크 IN/OUT 파이프 접근.
pub trait BulkIo {
    /// TX 패킷(48B 디스크립터 + payload)을 `qsel` 에 매핑된 bulk OUT 엔드포인트로 제출.
    fn submit_tx(&mut self, qsel: u8, packet: &[u8]) -> Result<()>;
    fn submit_tx_owned(&mut self, qsel: u8, packet: Vec<u8>) -> Result<()> {
        self.submit_tx(qsel, &packet)
    }
    /// 완료된 bulk IN 버퍼 하나를 non-blocking 으로 회수.
    fn poll_rx(&mut self) -> Result<Option<Vec<u8>>>;
    fn poll_rx_with<R>(&mut self, process: impl FnOnce(&[u8]) -> R) -> Result<Option<R>>
    where
        Self: Sized,
    {
        Ok(self.poll_rx()?.as_deref().map(process))
    }
    fn out_max_packet_size(&self) -> usize;
    /// Stop bulk transfers before the chip power-off sequence.
    fn shutdown_bulk(&mut self) {}
    fn bulk_out_count(&self) -> usize;
    fn usb_speed(&self) -> UsbSpeed {
        UsbSpeed::High
    }
}

pub trait Transport: RegIo + BulkIo + Send {}
impl<T: RegIo + BulkIo + Send> Transport for T {}

#[cfg(test)]
pub(crate) mod mock {
    use super::*;
    use std::collections::{HashMap, VecDeque};

    pub type Hook = Box<dyn FnMut(&mut HashMap<u16, u8>, u16, &[u8]) + Send>;
    pub type TxHook = Box<dyn FnMut(&mut HashMap<u16, u8>, u8, &[u8]) + Send>;

    #[derive(Default)]
    pub struct MockDevice {
        pub mem: HashMap<u16, u8>,
        pub scripted_reads32: VecDeque<(u16, Result<u32>)>,
        pub writes: Vec<(u16, Vec<u8>)>,
        pub delayed_us: u64,
        pub hook: Option<Hook>,
        pub tx_hook: Option<TxHook>,
        pub tx: Vec<(u8, Vec<u8>)>,
        pub rx: VecDeque<Vec<u8>>,
        pub max_packet: usize,
        pub out_eps: usize,
    }

    pub fn put32(mem: &mut HashMap<u16, u8>, addr: u16, v: u32) {
        for (i, b) in v.to_le_bytes().iter().enumerate() {
            mem.insert(addr + i as u16, *b);
        }
    }
    pub fn get32m(mem: &HashMap<u16, u8>, addr: u16) -> u32 {
        let mut b = [0u8; 4];
        for (i, x) in b.iter_mut().enumerate() {
            *x = *mem.get(&(addr + i as u16)).unwrap_or(&0);
        }
        u32::from_le_bytes(b)
    }

    impl MockDevice {
        pub fn new() -> Self {
            Self { max_packet: 512, out_eps: 4, ..Default::default() }
        }
        pub fn set32(&mut self, addr: u16, v: u32) {
            put32(&mut self.mem, addr, v);
        }
        pub fn get32(&self, addr: u16) -> u32 {
            get32m(&self.mem, addr)
        }
        pub fn get16(&self, addr: u16) -> u16 {
            self.get32(addr) as u16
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
            if let Some((expected_addr, result)) = self.scripted_reads32.pop_front() {
                assert_eq!(addr, expected_addr);
                buf.copy_from_slice(&result?.to_le_bytes());
                return Ok(());
            }
            for (i, b) in buf.iter_mut().enumerate() {
                *b = *self.mem.get(&(addr.wrapping_add(i as u16))).unwrap_or(&0);
            }
            Ok(())
        }
        fn write_block(&mut self, addr: u16, data: &[u8]) -> Result<()> {
            self.writes.push((addr, data.to_vec()));
            for (i, b) in data.iter().enumerate() {
                self.mem.insert(addr.wrapping_add(i as u16), *b);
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
        fn submit_tx(&mut self, qsel: u8, packet: &[u8]) -> Result<()> {
            if let Some(mut h) = self.tx_hook.take() {
                h(&mut self.mem, qsel, packet);
                self.tx_hook = Some(h);
            }
            self.tx.push((qsel, packet.to_vec()));
            Ok(())
        }
        fn poll_rx(&mut self) -> Result<Option<Vec<u8>>> {
            Ok(self.rx.pop_front())
        }
        fn out_max_packet_size(&self) -> usize {
            self.max_packet
        }
        fn bulk_out_count(&self) -> usize {
            self.out_eps
        }
    }
}
