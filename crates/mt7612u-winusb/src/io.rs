//! mt76u 벤더 요청 기반 레지스터 접근과 bulk 파이프 추상화. 실제 USB(`usb::UsbTransport`)와
//! 단위 테스트 mock 이 공유한다.

use std::time::Duration;

use crate::error::Result;
use crate::regs::*;

/// USB 제어 요청 타입 (`USB_TYPE_VENDOR` / `USB_TYPE_CLASS`), recipient 는 항상 device.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CtrlKind {
    Vendor,
    Class,
}

/// 데이터 bulk OUT 엔드포인트 (`enum mt76u_out_ep`; 인덱스 0 은 in-band 명령).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TxEp {
    AcBe = 1,
    AcBk = 2,
    AcVi = 3,
    AcVo = 4,
}

impl TxEp {
    /// 디스크립터 순서의 bulk OUT 목록에서의 인덱스.
    pub fn index(self) -> usize {
        self as usize
    }
}

pub trait UsbIo: Send {
    fn best_effort_pipe(&self) -> TxEp {
        TxEp::AcBe
    }
    fn ctrl_out(&mut self, kind: CtrlKind, request: u8, value: u16, index: u16, data: &[u8]) -> Result<()>;
    /// 벤더 IN 요청. `buf` 길이만큼 정확히 읽어야 한다.
    fn ctrl_in(&mut self, request: u8, value: u16, index: u16, buf: &mut [u8]) -> Result<()>;
    /// In-band 명령 엔드포인트(OUT[0])로 동기 전송 (펌웨어 청크, MCU 명령).
    fn send_cmd(&mut self, packet: &[u8]) -> Result<()>;
    /// MCU 응답 엔드포인트(IN[1])에서 하나를 기다린다. 시간 초과면 `None`.
    fn recv_cmd_resp(&mut self, timeout: Duration) -> Result<Option<Vec<u8>>>;
    /// 데이터 프레임을 비동기로 제출한다.
    fn submit_tx(&mut self, ep: TxEp, packet: &[u8]) -> Result<()>;
    fn submit_tx_owned(&mut self, ep: TxEp, packet: Vec<u8>) -> Result<()> {
        self.submit_tx(ep, &packet)
    }
    /// 완료된 데이터 bulk IN(IN[0]) 버퍼 하나를 non-blocking 으로 회수한다.
    fn poll_rx(&mut self) -> Result<Option<Vec<u8>>>;
    /// Consume the received bytes before the transport recycles its read buffer.
    fn poll_rx_with<T>(&mut self, process: impl FnOnce(&[u8]) -> T) -> Result<Option<T>>
    where
        Self: Sized,
    {
        Ok(self.poll_rx()?.as_deref().map(process))
    }
    fn delay_us(&mut self, us: u32) {
        std::thread::sleep(Duration::from_micros(u64::from(us)));
    }
}

/// `mt76u_rr`/`mt76u_wr` 등 레지스터 헬퍼.
pub trait Mt76Io: UsbIo {
    fn rr(&mut self, addr: u32) -> Result<u32> {
        let request = match addr & VEND_TYPE_MASK {
            VEND_TYPE_EEPROM => VEND_READ_EEPROM,
            VEND_TYPE_CFG => VEND_READ_CFG,
            _ => VEND_MULTI_READ,
        };
        let a = addr & !VEND_TYPE_MASK;
        let mut b = [0u8; 4];
        self.ctrl_in(request, (a >> 16) as u16, a as u16, &mut b)?;
        Ok(u32::from_le_bytes(b))
    }

    fn wr(&mut self, addr: u32, val: u32) -> Result<()> {
        let request = if addr & VEND_TYPE_MASK == VEND_TYPE_CFG { VEND_WRITE_CFG } else { VEND_MULTI_WRITE };
        let a = addr & !VEND_TYPE_MASK;
        self.ctrl_out(CtrlKind::Vendor, request, (a >> 16) as u16, a as u16, &val.to_le_bytes())
    }

    fn rmw(&mut self, addr: u32, mask: u32, val: u32) -> Result<u32> {
        let new = (self.rr(addr)? & !mask) | val;
        self.wr(addr, new)?;
        Ok(new)
    }

    fn rmw_field(&mut self, addr: u32, mask: u32, val: u32) -> Result<u32> {
        self.rmw(addr, mask, (val << mask.trailing_zeros()) & mask)
    }

    fn set(&mut self, addr: u32, bits: u32) -> Result<u32> {
        self.rmw(addr, 0, bits)
    }

    fn clear(&mut self, addr: u32, bits: u32) -> Result<u32> {
        self.rmw(addr, bits, 0)
    }

    /// `mt76_poll`/`mt76_poll_msec`: `(rr(addr) & mask) == val` 을 최대 `timeout_us` 동안 기다린다.
    fn poll(&mut self, addr: u32, mask: u32, val: u32, timeout_us: u32) -> Result<bool> {
        let step = if timeout_us >= 10_000 { 1_000 } else { 10 };
        let mut waited = 0;
        loop {
            if self.rr(addr)? & mask == val {
                return Ok(true);
            }
            if waited >= timeout_us {
                return Ok(false);
            }
            self.delay_us(step);
            waited += step;
        }
    }

    /// `mt76u_single_wr`: 32비트 값을 wValue 로 16비트씩 두 번 보낸다 (FCE 등).
    fn single_wr(&mut self, request: u8, offset: u16, val: u32) -> Result<()> {
        self.ctrl_out(CtrlKind::Vendor, request, val as u16, offset, &[])?;
        self.ctrl_out(CtrlKind::Vendor, request, (val >> 16) as u16, offset + 2, &[])
    }

    /// `mt76u_copy`: MULTI_WRITE burst (wValue = 0, wIndex = 주소).
    fn copy(&mut self, addr: u32, data: &[u8]) -> Result<()> {
        for (i, chunk) in data.chunks(64).enumerate() {
            let a = addr + (i * 64) as u32;
            self.ctrl_out(CtrlKind::Vendor, VEND_MULTI_WRITE, 0, a as u16, chunk)?;
        }
        Ok(())
    }
}

impl<T: UsbIo + ?Sized> Mt76Io for T {}

#[cfg(test)]
pub(crate) mod mock {
    use super::*;
    use crate::error::DriverError;
    use std::collections::{HashMap, VecDeque};

    #[derive(Debug, Clone, PartialEq, Eq)]
    pub struct Ctrl {
        pub kind: CtrlKind,
        pub request: u8,
        pub value: u16,
        pub index: u16,
        pub data: Vec<u8>,
    }

    /// 레지스터 공간과 MCU/WMT 동작을 흉내 내는 MT7612U.
    pub struct MockUsb {
        pub regs: HashMap<u32, u32>,
        pub ctrl: Vec<Ctrl>,
        pub writes: Vec<(u32, u32)>,
        pub fce: Vec<(u16, u32)>,
        pending_fce: Option<(u16, u16)>,
        pub cmds: Vec<Vec<u8>>,
        pub resp: VecDeque<Vec<u8>>,
        pub auto_resp: bool,
        pub tx: Vec<(TxEp, Vec<u8>)>,
        pub tx_full: bool,
        pub rx: VecDeque<Vec<u8>>,
        pub delayed_us: u64,
        pub tsf_step: u32,
        pub disconnected: bool,
        pub ignore_ivb: bool,
    }

    impl MockUsb {
        pub fn new() -> Self {
            Self {
                regs: HashMap::new(),
                ctrl: Vec::new(),
                writes: Vec::new(),
                fce: Vec::new(),
                pending_fce: None,
                cmds: Vec::new(),
                resp: VecDeque::new(),
                auto_resp: true,
                tx: Vec::new(),
                tx_full: false,
                rx: VecDeque::new(),
                delayed_us: 0,
                tsf_step: 1_000,
                disconnected: false,
                ignore_ivb: false,
            }
        }

        pub fn get(&self, addr: u32) -> u32 {
            self.regs.get(&addr).copied().unwrap_or(0)
        }

        pub fn put(&mut self, addr: u32, val: u32) {
            self.regs.insert(addr, val);
        }

        pub fn writes_to(&self, addr: u32) -> Vec<u32> {
            self.writes.iter().filter(|(a, _)| *a == addr).map(|&(_, v)| v).collect()
        }

        /// 전송된 MCU 명령 (cmd id, seq, payload). 펌웨어 청크(cmd 0)는 제외.
        pub fn mcu_cmds(&self) -> Vec<(u8, u8, Vec<u8>)> {
            self.cmds
                .iter()
                .filter_map(|p| {
                    let info = u32::from_le_bytes(p[..4].try_into().unwrap());
                    let cmd = ((info >> 20) & 0x7f) as u8;
                    let seq = ((info >> 16) & 0xf) as u8;
                    let len = (info & 0xffff) as usize;
                    (cmd != 0).then(|| (cmd, seq, p[4..4 + len].to_vec()))
                })
                .collect()
        }

        fn store(&mut self, addr: u32, val: u32) {
            self.writes.push((addr, val));
            self.regs.insert(addr, val);
        }

        fn update_com_reg0(&mut self, set: bool) {
            let v = self.get(MCU_COM_REG0);
            self.put(MCU_COM_REG0, if set { v | 1 } else { v & !1 });
        }
    }

    impl UsbIo for MockUsb {
        fn ctrl_out(&mut self, kind: CtrlKind, request: u8, value: u16, index: u16, data: &[u8]) -> Result<()> {
            if self.disconnected {
                return Err(DriverError::Disconnected);
            }
            self.ctrl.push(Ctrl { kind, request, value, index, data: data.to_vec() });
            let base = (u32::from(value) << 16) | u32::from(index);
            match (kind, request) {
                (CtrlKind::Vendor, VEND_MULTI_WRITE) => {
                    for (i, w) in data.chunks(4).enumerate() {
                        let mut b = [0u8; 4];
                        b[..w.len()].copy_from_slice(w);
                        self.store(base + 4 * i as u32, u32::from_le_bytes(b));
                    }
                }
                (CtrlKind::Vendor, VEND_WRITE_CFG) => {
                    self.store(cfg(base), u32::from_le_bytes(data.try_into().unwrap()));
                }
                (CtrlKind::Vendor, VEND_WRITE_FCE) => match self.pending_fce.take() {
                    Some((off, lo)) if off + 2 == index => {
                        self.fce.push((off, (u32::from(value) << 16) | u32::from(lo)));
                    }
                    _ => self.pending_fce = Some((index, value)),
                },
                (CtrlKind::Vendor, VEND_DEV_MODE) if value == DEV_MODE_FW_RESET => self.update_com_reg0(false),
                (CtrlKind::Vendor, VEND_DEV_MODE) if value == DEV_MODE_LOAD_IVB && !self.ignore_ivb => {
                    self.update_com_reg0(true)
                }
                // WMT reset after the ROM patch: the patch is active.
                (CtrlKind::Class, VEND_DEV_MODE) if data.get(2) == Some(&0x05) => {
                    if self.get(ASIC_VERSION) as u16 >= REV_E3 {
                        self.put(MCU_CLOCK_CTL, self.get(MCU_CLOCK_CTL) | 1);
                    } else {
                        self.put(MCU_COM_REG0, self.get(MCU_COM_REG0) | 2);
                    }
                }
                _ => {}
            }
            Ok(())
        }

        fn ctrl_in(&mut self, request: u8, value: u16, index: u16, buf: &mut [u8]) -> Result<()> {
            if self.disconnected {
                return Err(DriverError::Disconnected);
            }
            let a = (u32::from(value) << 16) | u32::from(index);
            let addr = match request {
                VEND_READ_CFG => cfg(a),
                VEND_READ_EEPROM => eeprom(a),
                _ => a,
            };
            if addr == TSF_TIMER_DW0 {
                let v = self.get(addr).wrapping_add(self.tsf_step);
                self.put(addr, v);
            }
            let n = buf.len();
            buf.copy_from_slice(&self.get(addr).to_le_bytes()[..n]);
            Ok(())
        }

        fn send_cmd(&mut self, packet: &[u8]) -> Result<()> {
            if self.disconnected {
                return Err(DriverError::Disconnected);
            }
            let info = u32::from_le_bytes(packet[..4].try_into().unwrap());
            let seq = (info >> 16) & 0xf;
            if self.auto_resp && seq != 0 {
                let mut r = (seq << 16).to_le_bytes().to_vec();
                r.extend([0; 4]);
                self.resp.push_back(r);
            }
            self.cmds.push(packet.to_vec());
            Ok(())
        }

        fn recv_cmd_resp(&mut self, _timeout: Duration) -> Result<Option<Vec<u8>>> {
            Ok(self.resp.pop_front())
        }

        fn submit_tx(&mut self, ep: TxEp, packet: &[u8]) -> Result<()> {
            if self.tx_full {
                return Err(DriverError::TxQueueFull);
            }
            self.tx.push((ep, packet.to_vec()));
            Ok(())
        }

        fn poll_rx(&mut self) -> Result<Option<Vec<u8>>> {
            if self.disconnected {
                return Err(DriverError::Disconnected);
            }
            Ok(self.rx.pop_front())
        }

        fn delay_us(&mut self, us: u32) {
            self.delayed_us += u64::from(us);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::mock::MockUsb;
    use super::*;

    #[test]
    fn register_space_selects_vendor_request() {
        let mut io = MockUsb::new();
        io.put(eeprom(0x04), 0x1122_3344);
        io.put(cfg(USB_U3DMA_CFG), 7);
        io.put(MAC_CSR0, 0x7612_0044);
        assert_eq!(io.rr(eeprom(0x04)).unwrap(), 0x1122_3344);
        assert_eq!(io.rr(cfg(USB_U3DMA_CFG)).unwrap(), 7);
        assert_eq!(io.rr(MAC_CSR0).unwrap(), 0x7612_0044);
        io.wr(cfg(0x148), 0xabcd).unwrap();
        io.wr(0x1_2345, 5).unwrap();
        let reqs: Vec<_> = io.ctrl.iter().map(|c| (c.request, c.value, c.index)).collect();
        assert_eq!(reqs, [(VEND_WRITE_CFG, 0, 0x148), (VEND_MULTI_WRITE, 1, 0x2345)]);
        assert_eq!(io.get(cfg(0x148)), 0xabcd);
    }

    #[test]
    fn rmw_helpers_and_poll() {
        let mut io = MockUsb::new();
        io.put(0x100, 0xf0f0);
        io.set(0x100, 1).unwrap();
        io.clear(0x100, 0xf000).unwrap();
        io.rmw_field(0x100, 0x0f00, 0x5).unwrap();
        assert_eq!(io.get(0x100), 0x05f1);
        assert!(io.poll(0x100, 1, 1, 100).unwrap());
        assert!(!io.poll(0x100, 2, 2, 50_000).unwrap());
        assert!(io.delayed_us >= 50_000);
    }

    #[test]
    fn single_write_splits_into_halves_and_copy_bursts() {
        let mut io = MockUsb::new();
        io.single_wr(VEND_WRITE_FCE, FCE_DMA_ADDR, 0x0009_0010).unwrap();
        assert_eq!(io.fce, [(FCE_DMA_ADDR, 0x0009_0010)]);
        io.copy(WCID_ADDR_BASE, &[0u8; 130]).unwrap();
        let lens: Vec<_> = io.ctrl[2..].iter().map(|c| (c.index, c.data.len())).collect();
        assert_eq!(lens, [(0x1800, 64), (0x1840, 64), (0x1880, 2)]);
    }
}
