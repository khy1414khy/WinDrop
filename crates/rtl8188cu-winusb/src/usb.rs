//! `nusb` (WinUSB) 기반 실제 USB 전송 계층.
//!
//! - 레지스터: 벤더 제어 요청 `0x05`, `wValue` = 레지스터 주소, `wIndex` = 0.
//! - RX: bulk IN 에 여러 전송을 미리 걸어두고 non-blocking 으로 회수한다.
//! - TX: 디스크립터 `QUEUE_SEL` 로 bulk OUT 엔드포인트를 고른다. 매핑은 초기화 테이블의
//!   `TRXDMA_CTRL`/`RQPN` 설정과 일치해야 한다(1 EP: 전부, 2 EP: 고우선/일반, 3 EP: 고/일반/저).

use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use nusb::descriptors::{InterfaceDescriptor, TransferType};
use nusb::transfer::{
    Buffer, Bulk, Completion, ControlIn, ControlOut, ControlType, EndpointDirection, In, Out, Recipient, TransferError,
};
use nusb::{Endpoint, Interface, MaybeFuture};

use crate::error::{DriverError, Result};
use crate::io::{BulkIo, RegIo};
use crate::tx::{TxQueue, packet_queue};

pub const RTL_VID: u16 = 0x0BDA;
pub const RTL8188CU_PID: u16 = 0x8176;

/// WinDrop의 RTL8188CU/CUS/RU 초기화 테이블을 사용하는 USB VID:PID 목록.
pub const RTL8188CU_USB_IDS: &[(u16, u16)] = &[
    (0x0BDA, 0x8176), // Realtek RTL8188CUS / ipTIME N100mini / generic 802.11n
    (0x0BDA, 0x8170), // Realtek RTL8188CE-VAU
    (0x0BDA, 0x8177), // Realtek RTL8188CU
    (0x0BDA, 0x817A), // Realtek RTL8188CU Slim Solo
    (0x0BDA, 0x817B), // Realtek RTL8188CU Slim Combo
    (0x0BDA, 0x817D), // Realtek RTL8188RU
    (0x0BDA, 0x817E), // Realtek RTL8188CE-VAU
    (0x0BDA, 0x817F), // Realtek RTL8188RU
    (0x0BDA, 0x818A), // Realtek RTL8188CUS-VL
    (0x0BDA, 0x8191), // Realtek RTL8188CU
    (0x7392, 0x7811), // Edimax EW-7811Un
    (0x0846, 0x9041), // Netgear WNA1000M
    (0x2001, 0x3308), // D-Link DWA-121
    (0x050D, 0x1102), // Belkin F7D1102 N150 Micro
    (0x050D, 0x11F2), // Belkin F7D1102
    (0x20F4, 0x648B), // TRENDnet TEW-648UBM
    (0x0DF6, 0x0052), // Sitecom WLA-1000
    (0x0DF6, 0x005C), // Sitecom WLA-2000
    (0x2019, 0xAB2A), // Planex GW-USNano2
    (0x2019, 0xED17), // Planex GW-USValue-EZ
    (0x04BB, 0x094C), // I-O Data WN-G150UM
    (0x07B8, 0x8189), // AboCom
    (0x13D3, 0x3357), // AzureWave
    (0x13D3, 0x3358), // AzureWave
    (0x13D3, 0x3359), // AzureWave
    (0x06F8, 0xE033), // Hercules HWNUp-150
    (0x4855, 0x0090), // Feixun
];

const REALTEK_USB_VENQT_CMD_REQ: u8 = 0x05;
/// 벤더 요청 1회 최대 데이터 길이.
const VENDOR_REQ_MAX: usize = 254;
const CTRL_TIMEOUT: Duration = Duration::from_millis(500);
const DRAIN_TIMEOUT: Duration = Duration::from_secs(2);
const TX_FULL_TIMEOUT: Duration = Duration::from_secs(2);

/// RX 버퍼 크기 (RX 집적 상한, max packet size 배수로 올림).
pub const RX_BUF_SIZE: usize = 16 * 1024;
pub const RX_QUEUE_DEPTH: usize = 8;
pub const TX_MAX_PENDING: usize = 16;

fn usb_err(e: nusb::Error) -> DriverError {
    match e.kind() {
        nusb::ErrorKind::Disconnected => DriverError::Disconnected,
        _ => DriverError::Usb(e.to_string()),
    }
}

fn xfer_err(e: TransferError) -> DriverError {
    match e {
        TransferError::Disconnected => DriverError::Disconnected,
        other => DriverError::Transfer(other.to_string()),
    }
}

pub struct UsbTransport {
    interface: Interface,
    bulk_in: BulkPipe<In>,
    bulk_out: Vec<TxPipe>,
    out_mps: usize,
    rx_buf_size: usize,
}

pub use radio_phy::select_wlan_interface_candidates;

fn check_usb_id(vid: u16, pid: u16) -> Result<()> {
    if RTL8188CU_USB_IDS.contains(&(vid, pid)) {
        Ok(())
    } else {
        Err(DriverError::Usb(format!("unsupported RTL8188CU USB ID {vid:04X}:{pid:04X}")))
    }
}

fn bulk_endpoints(desc: InterfaceDescriptor<'_>) -> Result<(u8, Vec<u8>)> {
    let number = desc.interface_number();
    if radio_phy::NON_WLAN_USB_CLASSES.contains(&desc.class()) {
        return Err(DriverError::Usb(format!("interface {number}: non-WLAN class {:02X}", desc.class())));
    }
    let mut input = None;
    let mut outs = Vec::new();
    for ep in desc.endpoints().filter(|ep| ep.transfer_type() == TransferType::Bulk) {
        let addr = ep.address();
        if addr & 0x0f == 0 || addr & 0x70 != 0 || !ep.max_packet_size().is_power_of_two() {
            return Err(DriverError::Usb(format!("interface {number}: invalid bulk endpoint {addr:02X}")));
        }
        if addr & 0x80 != 0 {
            input.get_or_insert(addr);
        } else {
            outs.push(addr);
        }
    }
    let input = input.ok_or_else(|| DriverError::Usb(format!("interface {number}: no bulk IN endpoint")))?;
    if !(1..=3).contains(&outs.len()) {
        return Err(DriverError::Usb(format!("interface {number}: expected 1..=3 bulk OUT endpoints, got {}", outs.len())));
    }
    outs.sort_unstable();
    Ok((input, outs))
}

impl UsbTransport {
    /// 지원 목록(`RTL8188CU_USB_IDS`) 중 첫 번째 RTL8188CU 장치를 연다.
    pub fn open() -> Result<Self> {
        let info = nusb::list_devices()
            .wait()
            .map_err(usb_err)?
            .find(|d| RTL8188CU_USB_IDS.contains(&(d.vendor_id(), d.product_id())))
            .ok_or(DriverError::DeviceNotFound)?;
        Self::open_info(info, None)
    }

    pub fn open_ids(vid: u16, pid: u16) -> Result<Self> {
        Self::open_ids_interface(vid, pid, None)
    }

    /// `interface`(복합 장치의 `MI_xx`)를 우선해 연다. `None`이면 WLAN 인터페이스를 자동 선택한다.
    pub fn open_ids_interface(vid: u16, pid: u16, interface: Option<u8>) -> Result<Self> {
        check_usb_id(vid, pid)?;
        let info = nusb::list_devices()
            .wait()
            .map_err(usb_err)?
            .find(|d| d.vendor_id() == vid && d.product_id() == pid)
            .ok_or(DriverError::DeviceNotFound)?;
        Self::open_info(info, interface)
    }

    /// Open the enumerated physical device. A preferred MI restricts the claim to that interface.
    pub fn open_info(info: nusb::DeviceInfo, preferred: Option<u8>) -> Result<Self> {
        check_usb_id(info.vendor_id(), info.product_id())?;
        let ifaces: Vec<(u8, u8)> = info.interfaces().map(|i| (i.interface_number(), i.class())).collect();
        let candidates = select_wlan_interface_candidates(&ifaces, preferred);
        log::info!(
            "opening USB device {:04X}:{:04X} (speed {:?}, interfaces {ifaces:02X?}, WLAN candidates {candidates:?})",
            info.vendor_id(),
            info.product_id(),
            info.speed()
        );
        let device = info.open().wait().map_err(usb_err)?;
        let mut last_err = DriverError::Usb(format!("no WLAN interface among {ifaces:02X?}"));
        for number in candidates {
            match device.claim_interface(number).wait().map_err(usb_err).and_then(Self::from_interface) {
                Ok(transport) => return Ok(transport),
                Err(DriverError::Disconnected) => return Err(DriverError::Disconnected),
                Err(e) => {
                    log::warn!("opening USB interface {number} failed: {e}");
                    last_err = e;
                }
            }
        }
        Err(last_err)
    }

    fn from_interface(interface: Interface) -> Result<Self> {
        let number = interface.interface_number();
        let desc = interface.descriptor().ok_or_else(|| DriverError::Usb(format!("interface {number}: no descriptor")))?;
        let (in_addr, outs) = bulk_endpoints(desc)?;
        let mut bulk_in = interface.endpoint::<Bulk, In>(in_addr).map_err(usb_err)?;
        let mut bulk_out = outs
            .iter()
            .map(|&a| interface.endpoint::<Bulk, Out>(a).map_err(usb_err))
            .collect::<Result<Vec<_>>>()?;
        // 이전 세션의 USB 파이프 halt/락업 상태를 열고 시작 시점에 정리한다.
        bulk_in.clear_halt().wait().map_err(usb_err)?;
        for ep in &mut bulk_out {
            ep.clear_halt().wait().map_err(usb_err)?;
        }
        // USB 2.0 bulk packet sizes are powers of two. The smallest covers every OUT pipe's ZLP boundary.
        let out_mps = bulk_out.iter().map(Endpoint::max_packet_size).min().unwrap();
        let rx_buf_size = RX_BUF_SIZE.next_multiple_of(bulk_in.max_packet_size());
        log::info!("claimed WLAN interface {number}: bulk IN 0x{in_addr:02X}, bulk OUT {outs:02X?}");
        fill_rx_queue(&mut bulk_in, rx_buf_size);
        Ok(Self {
            interface,
            bulk_in: BulkPipe::Open(bulk_in),
            bulk_out: bulk_out.into_iter().map(|ep| TxPipe { pipe: BulkPipe::Open(ep), full_since: None }).collect(),
            out_mps,
            rx_buf_size,
        })
    }

    pub fn bulk_out_count(&self) -> usize {
        self.bulk_out.len()
    }

    fn out_index(&self, queue: Option<TxQueue>) -> usize {
        match self.bulk_out.len() {
            1 => 0,
            2 => match queue {
                Some(TxQueue::Be | TxQueue::Bk) => 1,
                _ => 0,
            },
            _ => match queue {
                Some(TxQueue::Vi) => 1,
                Some(TxQueue::Be | TxQueue::Bk) => 2,
                _ => 0,
            },
        }
    }
}

fn check_register_range(addr: u16, len: usize) -> Result<()> {
    if len > usize::from(u16::MAX - addr) + 1 {
        return Err(DriverError::Transfer(format!("register block at 0x{addr:04X} exceeds address space: {len} bytes")));
    }
    Ok(())
}

impl RegIo for UsbTransport {
    fn read_block(&mut self, addr: u16, buf: &mut [u8]) -> Result<()> {
        check_register_range(addr, buf.len())?;
        for (i, chunk) in buf.chunks_mut(VENDOR_REQ_MAX).enumerate() {
            let a = addr + (i * VENDOR_REQ_MAX) as u16;
            let req = ControlIn {
                control_type: ControlType::Vendor,
                recipient: Recipient::Device,
                request: REALTEK_USB_VENQT_CMD_REQ,
                value: a,
                index: 0,
                length: chunk.len() as u16,
            };
            let data = self.interface.control_in(req, CTRL_TIMEOUT).wait().map_err(xfer_err)?;
            if data.len() != chunk.len() {
                return Err(DriverError::Transfer(format!(
                    "short register read at 0x{a:04X}: {} of {} bytes",
                    data.len(),
                    chunk.len()
                )));
            }
            chunk.copy_from_slice(&data);
        }
        Ok(())
    }

    fn write_block(&mut self, addr: u16, data: &[u8]) -> Result<()> {
        check_register_range(addr, data.len())?;
        for (i, chunk) in data.chunks(VENDOR_REQ_MAX).enumerate() {
            let req = ControlOut {
                control_type: ControlType::Vendor,
                recipient: Recipient::Device,
                request: REALTEK_USB_VENQT_CMD_REQ,
                value: addr + (i * VENDOR_REQ_MAX) as u16,
                index: 0,
                data: chunk,
            };
            self.interface.control_out(req, CTRL_TIMEOUT).wait().map_err(xfer_err)?;
        }
        Ok(())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TxReap {
    Ready,
    Stalled,
    TimedOut,
}

struct TxPipe {
    pipe: BulkPipe<Out>,
    full_since: Option<Instant>,
}

fn reap_tx_completions(
    mut pending: usize,
    full_since: &mut Option<Instant>,
    now: Instant,
    mut poll: impl FnMut() -> Option<Completion>,
) -> Result<TxReap> {
    let mut failure = None;
    while pending > 0 {
        let Some(c) = poll() else { break };
        pending -= 1;
        *full_since = None;
        match c.status {
            Err(TransferError::Disconnected) => return Err(DriverError::Disconnected),
            Err(TransferError::Stall) => return Ok(TxReap::Stalled),
            Err(e) => { failure.get_or_insert_with(|| xfer_err(e)); }
            Ok(()) if c.actual_len != c.buffer.len() => {
                failure.get_or_insert_with(|| DriverError::Transfer(format!(
                    "short bulk OUT: {} of {} bytes", c.actual_len, c.buffer.len()
                )));
            }
            Ok(()) => {}
        }
    }
    if let Some(e) = failure {
        return Err(e);
    }
    if pending >= TX_MAX_PENDING {
        if now.duration_since(*full_since.get_or_insert(now)) >= TX_FULL_TIMEOUT {
            *full_since = None;
            return Ok(TxReap::TimedOut);
        }
        return Err(DriverError::TxQueueFull);
    }
    Ok(TxReap::Ready)
}

fn fill_rx_queue(ep: &mut Endpoint<Bulk, In>, buf_size: usize) {
    while ep.pending() < RX_QUEUE_DEPTH {
        ep.submit(Buffer::new(buf_size));
    }
}

/// 취소된 전송이 모두 반환된 뒤에만 파이프를 리셋한다. 호출 스레드는 완료를 기다리지 않는다.
fn poll_drain(
    pending: usize,
    deadline: Instant,
    mut poll: impl FnMut() -> Option<std::result::Result<(), TransferError>>,
) -> Result<bool> {
    for _ in 0..pending {
        match poll() {
            Some(Err(TransferError::Disconnected)) => return Err(DriverError::Disconnected),
            Some(_) => {}
            None if Instant::now() >= deadline => {
                log::warn!("timed out draining cancelled USB transfers");
                return Err(DriverError::Disconnected);
            }
            None => return Ok(false),
        }
    }
    Ok(true)
}

enum BulkPipe<D> {
    Open(Endpoint<Bulk, D>),
    Draining(Endpoint<Bulk, D>, Instant),
    Resetting(JoinHandle<Result<Endpoint<Bulk, D>>>, Instant),
    Closed,
}

impl<D: EndpointDirection + 'static> BulkPipe<D> {
    fn start_recovery(&mut self) {
        let Self::Open(mut ep) = std::mem::replace(self, Self::Closed) else { unreachable!() };
        ep.cancel_all();
        *self = Self::Draining(ep, Instant::now() + DRAIN_TIMEOUT);
    }

    fn poll_open(&mut self) -> Result<Option<&mut Endpoint<Bulk, D>>> {
        if let Self::Draining(ep, deadline) = self {
            if !poll_drain(ep.pending(), *deadline, || ep.wait_next_complete(Duration::ZERO).map(|c| c.status))? {
                return Ok(None);
            }
            let Self::Draining(mut ep, _) = std::mem::replace(self, Self::Closed) else { unreachable!() };
            // WinUsb_ResetPipe is synchronous even after all transfers have been reaped.
            let task = std::thread::Builder::new().spawn(move || {
                ep.clear_halt().wait().map_err(usb_err)?;
                Ok(ep)
            })?;
            *self = Self::Resetting(task, Instant::now() + DRAIN_TIMEOUT);
        }
        if let Self::Resetting(task, deadline) = self {
            if !task.is_finished() {
                if Instant::now() >= *deadline {
                    log::warn!("USB pipe reset timed out");
                    return Err(DriverError::Disconnected);
                }
                return Ok(None);
            }
            let Self::Resetting(task, _) = std::mem::replace(self, Self::Closed) else { unreachable!() };
            *self = Self::Open(task.join().map_err(|_| DriverError::Disconnected)??);
        }
        match self {
            Self::Open(ep) => Ok(Some(ep)),
            _ => Err(DriverError::Disconnected),
        }
    }

    fn cancel_all(&mut self) {
        if let Self::Open(ep) | Self::Draining(ep, _) = self {
            ep.cancel_all();
        }
    }

    fn finish(&mut self, deadline: Instant) {
        match std::mem::replace(self, Self::Closed) {
            Self::Open(mut ep) | Self::Draining(mut ep, _) => {
                while ep.pending() > 0 {
                    if ep.wait_next_complete(deadline.saturating_duration_since(Instant::now())).is_none() {
                        log::warn!("USB cancellation timed out on endpoint {:02X}", ep.endpoint_address());
                        break;
                    }
                }
            }
            Self::Resetting(task, _) if task.is_finished() => { let _ = task.join(); }
            Self::Resetting(_, _) => {} // The worker owns its endpoint until reset completes.
            Self::Closed => {}
        }
    }
}

// A cancelled nusb transfer retains its interface until the completion is reaped.
impl Drop for UsbTransport {
    fn drop(&mut self) {
        let deadline = Instant::now() + DRAIN_TIMEOUT;
        self.bulk_in.cancel_all();
        for out in &mut self.bulk_out { out.pipe.cancel_all(); }
        self.bulk_in.finish(deadline);
        for out in &mut self.bulk_out {
            out.pipe.finish(deadline);
        }
    }
}

impl BulkIo for UsbTransport {
    fn submit_tx(&mut self, packet: &[u8]) -> Result<()> {
        let idx = self.out_index(packet_queue(packet));
        let out = &mut self.bulk_out[idx];
        let ep = out.pipe.poll_open()?.ok_or(DriverError::TxQueueFull)?;
        let reaped = reap_tx_completions(ep.pending(), &mut out.full_since, Instant::now(), || {
            ep.wait_next_complete(Duration::ZERO)
        })?;
        match reaped {
            TxReap::Ready => {
                ep.submit(Buffer::from(packet.to_vec()));
                Ok(())
            }
            TxReap::Stalled => {
                out.pipe.start_recovery();
                Err(DriverError::Transfer("bulk OUT stalled; recovering pipe".into()))
            }
            TxReap::TimedOut => {
                out.pipe.start_recovery();
                Err(DriverError::Timeout("full bulk OUT queue made no progress"))
            }
        }
    }

    fn poll_rx(&mut self) -> Result<Option<Vec<u8>>> {
        self.poll_rx_with(<[u8]>::to_vec)
    }

    fn poll_rx_with<R>(&mut self, process: impl FnOnce(&[u8]) -> R) -> Result<Option<R>> {
        let Some(ep) = self.bulk_in.poll_open()? else { return Ok(None) };
        fill_rx_queue(ep, self.rx_buf_size);
        let Some(c) = ep.wait_next_complete(Duration::ZERO) else {
            return Ok(None);
        };
        let packet = match c.status {
            Ok(()) if c.actual_len > 0 => Some(process(&c.buffer)),
            Ok(()) | Err(TransferError::Cancelled) => None,
            Err(TransferError::Stall) => {
                self.bulk_in.start_recovery();
                return Ok(None);
            }
            Err(e) => return Err(xfer_err(e)),
        };
        let mut buffer = c.buffer;
        buffer.clear();
        ep.submit(buffer);
        Ok(packet)
    }

    fn out_max_packet_size(&self) -> usize {
        self.out_mps
    }

    fn bulk_out_count(&self) -> usize {
        self.bulk_out.len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use nusb::descriptors::ConfigurationDescriptor;
    use radio_phy::PhyError;

    fn completion(actual_len: usize, status: std::result::Result<(), TransferError>) -> Completion {
        Completion { buffer: Buffer::from(vec![0u8; 16]), actual_len, status }
    }

    #[test]
    fn full_tx_queue_can_retry_after_completion() {
        let now = Instant::now();
        let mut full_since = None;
        let full = reap_tx_completions(TX_MAX_PENDING, &mut full_since, now, || None).unwrap_err();
        assert!(matches!(full, DriverError::TxQueueFull));
        assert!(matches!(PhyError::from(full), PhyError::Busy));
        let mut ready = Some(completion(16, Ok(())));
        let reaped = reap_tx_completions(TX_MAX_PENDING, &mut full_since, now + TX_FULL_TIMEOUT, || ready.take());
        assert_eq!(reaped.unwrap(), TxReap::Ready);
        assert!(full_since.is_none());
        assert_eq!(reap_tx_completions(TX_MAX_PENDING - 1, &mut full_since, now, || None).unwrap(), TxReap::Ready);
    }

    #[test]
    fn full_tx_queue_recovers_only_after_continuous_backpressure() {
        let now = Instant::now();
        let mut full_since = None;
        for t in [now, now + TX_FULL_TIMEOUT / 2] {
            let reaped = reap_tx_completions(TX_MAX_PENDING, &mut full_since, t, || None);
            assert!(matches!(reaped, Err(DriverError::TxQueueFull)));
        }
        let reaped = reap_tx_completions(TX_MAX_PENDING, &mut full_since, now + TX_FULL_TIMEOUT, || None);
        assert_eq!(reaped.unwrap(), TxReap::TimedOut);
        assert!(full_since.is_none());
    }

    #[test]
    fn tx_drain_reports_disconnect_even_after_reclaiming_space() {
        let mut ready = [completion(16, Ok(())), completion(0, Err(TransferError::Disconnected))].into_iter();
        let reaped = reap_tx_completions(TX_MAX_PENDING, &mut None, Instant::now(), || ready.next());
        assert!(matches!(reaped, Err(DriverError::Disconnected)));
    }

    #[test]
    fn tx_reports_partial_bulk_writes_and_transfer_faults() {
        for c in [completion(15, Ok(())), completion(0, Err(TransferError::Fault))] {
            let mut ready = Some(c);
            let reaped = reap_tx_completions(1, &mut None, Instant::now(), || ready.take());
            assert!(matches!(reaped, Err(DriverError::Transfer(_))));
        }
        let mut stalled = Some(completion(5, Err(TransferError::Stall)));
        assert_eq!(reap_tx_completions(1, &mut None, Instant::now(), || stalled.take()).unwrap(), TxReap::Stalled);
    }

    #[test]
    fn stall_waits_across_polls_and_stops_on_disconnect_or_timeout() {
        let future = Instant::now() + DRAIN_TIMEOUT;
        let mut partial = [Some(Err(TransferError::Cancelled)), None].into_iter();
        assert!(!poll_drain(2, future, || partial.next().unwrap()).unwrap());
        assert!(poll_drain(1, future, || Some(Err(TransferError::Cancelled))).unwrap());
        assert!(matches!(poll_drain(1, future, || Some(Err(TransferError::Disconnected))), Err(DriverError::Disconnected)));
        assert!(matches!(poll_drain(1, Instant::now(), || None), Err(DriverError::Disconnected)));
        assert!(poll_drain(0, Instant::now(), || panic!("empty pipe")).unwrap());
    }

    #[test]
    fn pending_reset_yields_until_deadline_and_allows_shutdown_while_blocked() {
        let (release, blocked) = std::sync::mpsc::channel();
        let task = std::thread::spawn(move || {
            blocked.recv().unwrap();
            Err(DriverError::Disconnected)
        });
        let mut pipe = BulkPipe::<In>::Resetting(task, Instant::now() + DRAIN_TIMEOUT);
        assert!(pipe.poll_open().unwrap().is_none());
        let BulkPipe::Resetting(_, deadline) = &mut pipe else { panic!("reset task was detached") };
        *deadline = Instant::now();
        assert!(matches!(pipe.poll_open(), Err(DriverError::Disconnected)));
        pipe.finish(Instant::now());
        release.send(()).unwrap();
        assert!(matches!(pipe, BulkPipe::Closed));
    }

    #[test]
    fn register_block_must_fit_before_the_first_chunk_is_submitted() {
        for (addr, len) in [(0xffff, 0), (0xffff, 1), (0, 65_536), (0xff01, 255)] {
            assert!(check_register_range(addr, len).is_ok());
        }
        for (addr, len) in [(0xffff, 2), (0, 65_537), (0xff01, 256), (1, usize::MAX)] {
            assert!(check_register_range(addr, len).is_err());
        }
    }

    #[test]
    fn active_descriptor_filters_usb_class_and_invalid_endpoints() {
        let mut raw = [
            9, 2, 39, 0, 1, 1, 0, 0x80, 50, // Configuration
            9, 4, 2, 0, 3, 0xff, 0, 0, 0,   // Interface 2
            7, 5, 0x81, 2, 0, 2, 0,          // Bulk IN
            7, 5, 0x03, 2, 0, 2, 0,          // Bulk OUT
            7, 5, 0x02, 2, 0, 2, 0,          // Bulk OUT
        ];
        let parse = |raw: &[u8]| {
            let cfg = ConfigurationDescriptor::new(raw).unwrap();
            bulk_endpoints(cfg.interface_alt_settings().next().unwrap())
        };
        assert_eq!(parse(&raw).unwrap(), (0x81, vec![2, 3]));
        raw[14] = 0x08;
        assert!(parse(&raw).is_err(), "mass storage can also have bulk IN and OUT");
        raw[14] = 0xff;
        raw[23] = 0;
        assert!(parse(&raw).is_err(), "zero max packet size");
        raw[23] = 2;
        raw[20] = 0x80;
        assert!(parse(&raw).is_err(), "endpoint zero");
    }

    #[test]
    fn usb_id_filter_rejects_incompatible_2t_eu_and_ralink_aliases() {
        for (vid, pid) in [
            (0x0b05, 0x17ab), (0x2001, 0x330d), (0x050d, 0x2102), (0x050d, 0x2103),
            (0x0586, 0x341f), (0x07aa, 0x0056), (0x0e66, 0x0019), (0x2001, 0x330f),
            (0x2001, 0x3310), (0x0df6, 0x0076), (0x0411, 0x01ee), (0xffff, 0xffff),
        ] {
            assert!(check_usb_id(vid, pid).is_err(), "{vid:04X}:{pid:04X}");
        }
        assert!(check_usb_id(RTL_VID, RTL8188CU_PID).is_ok());
        assert!(check_usb_id(0x7392, 0x7811).is_ok());
    }

    #[test]
    fn wlan_interface_selection_rejects_non_wlan_and_prefers_vendor_specific() {
        let combo = [(0, 0xE0), (1, 0xE0), (2, 0xFF)];
        assert_eq!(select_wlan_interface_candidates(&combo, None), [2]);
        assert!(select_wlan_interface_candidates(&combo, Some(0)).is_empty());
        assert_eq!(select_wlan_interface_candidates(&combo, Some(2)), [2]);
        assert_eq!(select_wlan_interface_candidates(&[(0, 0x00), (1, 0xFF), (3, 0xFF)], None), [1, 3, 0]);
        assert_eq!(select_wlan_interface_candidates(&[(0, 0xFF), (1, 0x00), (2, 0xFF)], Some(1)), [1]);
        assert!(select_wlan_interface_candidates(&[(0, 0xFF)], Some(7)).is_empty());
        for class in radio_phy::NON_WLAN_USB_CLASSES {
            assert!(select_wlan_interface_candidates(&[(0, class)], Some(0)).is_empty());
        }
        assert_eq!(select_wlan_interface_candidates(&[], None), [0]);
        assert_eq!(select_wlan_interface_candidates(&[], Some(2)), [2]);
    }
}
