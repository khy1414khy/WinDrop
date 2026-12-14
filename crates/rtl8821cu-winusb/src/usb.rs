//! `nusb` (WinUSB) 전송 계층 (rtw88 `usb.c`).
//!
//! - 레지스터: 벤더 요청 `0x05` (`RTW_USB_CMD_REQ`), `wValue` = 주소, `wIndex` = 0.
//!   8821C 는 on-section(0x00~0xFF, 0x1000~0x10FF) 접근 뒤 `0x4E0` 에 1바이트 dummy write
//!   (`rtw_usb_reg_sec`) 를 해야 한다.
//! - TX: `rtw_usb_parse()` 와 같이 디스크립터 순서의 bulk OUT 엔드포인트 목록과
//!   `rqpn_table_8821c[bulkout_num]` 으로 QSEL → EP 를 매핑한다.

use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::time::{Duration, Instant};

use nusb::descriptors::{ConfigurationDescriptor, InterfaceDescriptor, TransferType};
use nusb::transfer::{
    Buffer, Bulk, Completion, ControlIn, ControlOut, ControlType, EndpointDirection, In, Out, Recipient, TransferError,
};
use nusb::{Endpoint, Interface, MaybeFuture, Speed};

use crate::error::{DriverError, Result};
pub use crate::io::UsbSpeed;
use crate::io::{BulkIo, RegIo};
use crate::mac::{DmaMapping, rqpn_for};
use crate::regs::REG_USB_SEC_DUMMY;
use crate::tx::{QSEL_BEACON, QSEL_H2C, QSEL_HIGH, QSEL_MGMT};

pub const RTL_VID: u16 = 0x0BDA;
pub const RTL8821CU_PIDS: [u16; 10] = [
    0x2006, 0x8811, 0xB820, 0xB82B, 0xC80C, 0xC811, 0xC820, 0xC821, 0xC82A, 0xC82B,
];
pub const RTL8821CU_USB_IDS: &[(u16, u16)] = &[
    (RTL_VID, 0x2006),
    (RTL_VID, 0x8811),
    (RTL_VID, 0xB820),
    (RTL_VID, 0xB82B),
    (RTL_VID, 0xC80C),
    (RTL_VID, 0xC811),
    (RTL_VID, 0xC820),
    (RTL_VID, 0xC821),
    (RTL_VID, 0xC82A),
    (RTL_VID, 0xC82B),
    (0x2001, 0x331D),
    (0x7392, 0xC811),
    (0x7392, 0xD811),
    (0x2C4E, 0x0105),
];

const RTW_USB_CMD_REQ: u8 = 0x05;
const VENDOR_REQ_MAX: usize = 254;
const CTRL_TIMEOUT: Duration = Duration::from_millis(500);
const PIPE_TIMEOUT: Duration = Duration::from_secs(2);
/// `RTW_USB_MAX_RECVBUF_SZ`.
pub const RX_BUF_SIZE: usize = 32_768;
/// `RTW_USB_RXCB_NUM` 보다 넉넉하게 (80 MHz VHT A-MPDU 버스트 시 USB bulk IN 유휴 방지).
pub const RX_QUEUE_DEPTH: usize = 32;
pub const TX_MAX_PENDING: usize = 32;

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

fn dma_mapping_to_ep(m: DmaMapping) -> usize {
    match m {
        DmaMapping::High => 0,
        DmaMapping::Normal => 1,
        DmaMapping::Low => 2,
        DmaMapping::Extra => 3,
    }
}

/// `rtw_usb_parse()` 의 qsel_to_ep 테이블. `None` = 매핑 없음(TID8~15).
pub fn qsel_to_ep_table(bulkout_num: usize) -> Result<[Option<usize>; 20]> {
    let rq = rqpn_for(bulkout_num)?;
    let mut t = [None; 20];
    let ep = |m| Some(dma_mapping_to_ep(m).min(bulkout_num - 1));
    for (tid, m) in [
        (0, rq.be),
        (1, rq.bk),
        (2, rq.bk),
        (3, rq.be),
        (4, rq.vi),
        (5, rq.vi),
        (6, rq.vo),
        (7, rq.vo),
    ] {
        t[tid] = ep(m);
    }
    t[QSEL_BEACON as usize] = ep(rq.hi);
    t[QSEL_HIGH as usize] = ep(rq.hi);
    t[QSEL_MGMT as usize] = ep(rq.mg);
    t[QSEL_H2C as usize] = ep(rq.hi);
    Ok(t)
}

fn is_on_section(addr: u16) -> bool {
    addr <= 0xFF || (0x1000..=0x10FF).contains(&addr)
}

pub struct UsbTransport {
    interface: Interface,
    bulk_in: BulkPipe<In>,
    bulk_out: Vec<BulkPipe<Out>>,
    qsel_to_ep: [Option<usize>; 20],
    out_mps: usize,
    speed: UsbSpeed,
    rx_buf_size: usize,
}

pub use radio_phy::select_wlan_interface_candidates;

fn check_usb_id(vid: u16, pid: u16) -> Result<()> {
    if (vid, pid) == (RTL_VID, 0x1a2b) {
        return Err(DriverError::Unsupported(
            "Realtek CD-ROM mode; WLAN interface unavailable".into(),
        ));
    }
    if RTL8821CU_USB_IDS.contains(&(vid, pid)) {
        Ok(())
    } else {
        Err(DriverError::Unsupported(format!(
            "RTL8821CU USB ID {vid:04X}:{pid:04X}"
        )))
    }
}

/// rtw8821cu.c matches FF/FF/FF. Keep the descriptor's OUT order for the queue mapping.
fn bulk_endpoints(desc: &InterfaceDescriptor<'_>) -> Result<(u8, Vec<u8>)> {
    let number = desc.interface_number();
    if (desc.class(), desc.subclass(), desc.protocol(), desc.alternate_setting()) != (0xff, 0xff, 0xff, 0) {
        return Err(DriverError::Usb(format!(
            "interface {number}: not an RTL8821CU WLAN interface"
        )));
    }
    if desc.endpoints().count() != usize::from(desc.num_endpoints()) {
        return Err(DriverError::Usb(format!(
            "interface {number}: endpoint count differs from descriptor"
        )));
    }
    let mut input = None;
    let mut outs = Vec::new();
    let mut seen = [false; 256];
    for ep in desc.endpoints().filter(|ep| ep.transfer_type() == TransferType::Bulk) {
        let addr = ep.address();
        if addr & 0x0f == 0 || addr & 0x70 != 0 || !matches!(ep.max_packet_size_raw(), 8 | 16 | 32 | 64 | 512 | 1024) {
            return Err(DriverError::Usb(format!(
                "interface {number}: invalid bulk endpoint {addr:02X}"
            )));
        }
        if std::mem::replace(&mut seen[usize::from(addr)], true) {
            return Err(DriverError::Usb(format!(
                "interface {number}: duplicate endpoint {addr:02X}"
            )));
        }
        if addr & 0x80 != 0 {
            input.get_or_insert(addr);
        } else {
            outs.push(addr);
        }
    }
    let input = input.ok_or_else(|| DriverError::Usb(format!("interface {number}: no bulk IN endpoint")))?;
    if !(2..=6).contains(&outs.len()) {
        return Err(DriverError::Usb(format!(
            "interface {number}: expected 2..=6 bulk OUT endpoints, got {}",
            outs.len()
        )));
    }
    Ok((input, outs))
}

fn wlan_interface(config: ConfigurationDescriptor<'_>, preferred: Option<u8>) -> Result<u8> {
    let mut candidates = config
        .interface_alt_settings()
        .filter(|desc| preferred.is_none_or(|mi| desc.interface_number() == mi))
        .filter(|desc| bulk_endpoints(desc).is_ok());
    let desc = candidates.next().ok_or_else(|| {
        DriverError::Usb(format!(
            "no matching RTL8821CU WLAN interface (requested {preferred:?})"
        ))
    })?;
    if candidates.next().is_some() {
        return Err(DriverError::Usb(
            "multiple RTL8821CU WLAN interfaces; select an interface number".into(),
        ));
    }
    Ok(desc.interface_number())
}

impl UsbTransport {
    /// 지원 목록(`RTL8821CU_USB_IDS`) 중 첫 번째 RTL8811CU/8821CU 동글을 연다.
    pub fn open() -> Result<Self> {
        let info = nusb::list_devices()
            .wait()
            .map_err(usb_err)?
            .find(|d| RTL8821CU_USB_IDS.contains(&(d.vendor_id(), d.product_id())))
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
        let speed = match info.speed() {
            Some(Speed::Super | Speed::SuperPlus) => UsbSpeed::Super,
            Some(Speed::Full | Speed::Low) => UsbSpeed::Full,
            _ => UsbSpeed::High,
        };
        let device = info.open().wait().map_err(usb_err)?;
        let config = device
            .active_configuration()
            .map_err(|e| DriverError::Usb(e.to_string()))?;
        let number = wlan_interface(config, preferred)?;
        let interface = device.claim_interface(number).wait().map_err(usb_err)?;
        let desc = interface
            .descriptor()
            .ok_or_else(|| DriverError::Usb(format!("interface {number}: no active descriptor")))?;
        let (in_addr, outs) = bulk_endpoints(&desc)?;
        log::info!(
            "claimed {:04X}:{:04X} WLAN interface {number} ({speed:?}): bulk IN {in_addr:02X}, bulk OUT {outs:02X?}",
            info.vendor_id(),
            info.product_id()
        );
        Self::from_interface(interface, in_addr, outs, speed)
    }

    fn from_interface(interface: Interface, in_addr: u8, outs: Vec<u8>, speed: UsbSpeed) -> Result<Self> {
        let qsel_to_ep = qsel_to_ep_table(outs.len())?;

        let mut bulk_in = interface.endpoint::<Bulk, In>(in_addr).map_err(usb_err)?;
        let mut bulk_out = outs
            .iter()
            .map(|&a| interface.endpoint::<Bulk, Out>(a).map_err(usb_err))
            .collect::<Result<Vec<_>>>()?;
        bulk_in.clear_halt().wait().map_err(usb_err)?;
        for ep in &mut bulk_out {
            ep.clear_halt().wait().map_err(usb_err)?;
        }
        // The packet builder uses this value for padding. submit_tx checks the actual pipe for a ZLP.
        let out_mps = bulk_out.iter().map(Endpoint::max_packet_size).min().unwrap();
        let rx_buf_size = RX_BUF_SIZE.next_multiple_of(bulk_in.max_packet_size());
        fill_rx_queue(&mut bulk_in, rx_buf_size);
        Ok(Self {
            interface,
            bulk_in: BulkPipe::Open(bulk_in),
            bulk_out: bulk_out.into_iter().map(BulkPipe::Open).collect(),
            qsel_to_ep,
            out_mps,
            speed,
            rx_buf_size,
        })
    }

    fn reg_sec(&mut self, addr: u16, first_byte: u8) -> Result<()> {
        if is_on_section(addr) {
            self.raw_write(REG_USB_SEC_DUMMY, &[first_byte])?;
        }
        Ok(())
    }

    fn raw_write(&mut self, addr: u16, data: &[u8]) -> Result<()> {
        let req = ControlOut {
            control_type: ControlType::Vendor,
            recipient: Recipient::Device,
            request: RTW_USB_CMD_REQ,
            value: addr,
            index: 0,
            data,
        };
        self.interface.control_out(req, CTRL_TIMEOUT).wait().map_err(xfer_err)
    }
}

fn check_register_range(addr: u16, len: usize) -> Result<()> {
    if len > usize::from(u16::MAX - addr) + 1 {
        return Err(DriverError::Transfer(format!(
            "register block at 0x{addr:04X} exceeds address space: {len} bytes"
        )));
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
                request: RTW_USB_CMD_REQ,
                value: a,
                index: 0,
                length: chunk.len() as u16,
            };
            let data = self.interface.control_in(req, CTRL_TIMEOUT).wait().map_err(xfer_err)?;
            if data.len() != chunk.len() {
                return Err(DriverError::Transfer(format!(
                    "short read at 0x{a:04X}: {} of {}",
                    data.len(),
                    chunk.len()
                )));
            }
            chunk.copy_from_slice(&data);
            self.reg_sec(a, chunk[0])?;
        }
        Ok(())
    }

    fn write_block(&mut self, addr: u16, data: &[u8]) -> Result<()> {
        check_register_range(addr, data.len())?;
        for (i, chunk) in data.chunks(VENDOR_REQ_MAX).enumerate() {
            let a = addr + (i * VENDOR_REQ_MAX) as u16;
            self.raw_write(a, chunk)?;
            self.reg_sec(a, chunk[0])?;
        }
        Ok(())
    }
}

/// 완료된 bulk OUT 전송을 거둔 결과.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TxReap {
    /// 완료된 전송에서 오류가 발견되지 않았다.
    Ready,
    /// 완료된 전송이 STALL로 끝났다. 파이프를 복구(`clear_halt`)하기 전에는 보낼 수 없다.
    Stalled,
}

/// 이미 끝난 bulk OUT 전송을 거둔다. STALL을 만나면 즉시 멈추고 [`TxReap::Stalled`]를 돌려주며,
/// 남은 완료는 호출 측의 복구 단계(`cancel_all` + drain)에서 정리한다.
fn reap_tx_completions(mut pending: usize, mut poll: impl FnMut() -> Option<Completion>) -> Result<TxReap> {
    let mut failure = None;
    while pending > 0 {
        let Some(c) = poll() else { break };
        pending -= 1;
        match c.status {
            Err(TransferError::Disconnected) => return Err(DriverError::Disconnected),
            Err(TransferError::Stall) => return Ok(TxReap::Stalled),
            Err(e) => {
                failure.get_or_insert_with(|| xfer_err(e));
            }
            Ok(()) if c.actual_len != c.buffer.len() => {
                failure.get_or_insert_with(|| {
                    DriverError::Transfer(format!("short bulk OUT: {} of {} bytes", c.actual_len, c.buffer.len()))
                });
            }
            Ok(()) => {}
        }
    }
    if let Some(e) = failure {
        return Err(e);
    }
    Ok(TxReap::Ready)
}

fn poll_tx_pipes(pipes: &mut [BulkPipe<Out>]) -> Result<()> {
    for pipe in pipes {
        let Some(ep) = pipe.poll_open()? else { continue };
        if reap_tx_completions(ep.pending(), || ep.wait_next_complete(Duration::ZERO))? == TxReap::Stalled {
            pipe.recover()?;
            return Err(DriverError::Transfer("bulk OUT stalled; recovering pipe".into()));
        }
    }
    Ok(())
}

fn tx_needs_zlp(pending: usize, len: usize, mps: usize) -> Result<bool> {
    let zlp = len != 0 && len.is_multiple_of(mps);
    if pending >= TX_MAX_PENDING - usize::from(zlp) {
        return Err(DriverError::TxQueueFull);
    }
    Ok(zlp)
}

fn fill_rx_queue(ep: &mut Endpoint<Bulk, In>, buf_size: usize) {
    while ep.pending() < RX_QUEUE_DEPTH {
        ep.submit(Buffer::new(buf_size));
    }
}

fn drain_cancelled<D: EndpointDirection>(ep: &mut Endpoint<Bulk, D>, deadline: Instant) -> Result<()> {
    while ep.pending() > 0 {
        match ep.wait_next_complete(deadline.saturating_duration_since(Instant::now())) {
            Some(c) if c.status == Err(TransferError::Disconnected) => return Err(DriverError::Disconnected),
            Some(_) => {}
            None => {
                log::warn!("timed out draining USB endpoint {:02X}", ep.endpoint_address());
                return Err(DriverError::Disconnected);
            }
        }
    }
    Ok(())
}

enum BulkPipe<D> {
    Open(Endpoint<Bulk, D>),
    Recovering(Receiver<Result<Endpoint<Bulk, D>>>, Instant),
    Closed,
}

impl<D: EndpointDirection + 'static> BulkPipe<D> {
    fn recover(&mut self) -> Result<()> {
        let Self::Open(mut ep) = std::mem::replace(self, Self::Closed) else {
            unreachable!()
        };
        let deadline = Instant::now() + PIPE_TIMEOUT;
        let (send, result) = mpsc::channel();
        // WinUsb_ResetPipe is synchronous. The worker owns the pipe until reset completes.
        std::thread::Builder::new().spawn(move || {
            ep.cancel_all();
            let result = drain_cancelled(&mut ep, deadline).and_then(|()| {
                ep.clear_halt().wait().map_err(usb_err)?;
                Ok(ep)
            });
            let _ = send.send(result);
        })?;
        *self = Self::Recovering(result, deadline);
        Ok(())
    }

    fn poll_open(&mut self) -> Result<Option<&mut Endpoint<Bulk, D>>> {
        if let Self::Recovering(result, deadline) = self {
            match result.try_recv() {
                Ok(Ok(ep)) => *self = Self::Open(ep),
                Ok(Err(e)) => {
                    *self = Self::Closed;
                    return Err(e);
                }
                Err(TryRecvError::Empty) if Instant::now() < *deadline => return Ok(None),
                Err(_) => {
                    *self = Self::Closed;
                    return Err(DriverError::Disconnected);
                }
            }
        }
        match self {
            Self::Open(ep) => Ok(Some(ep)),
            _ => Err(DriverError::Disconnected),
        }
    }

    fn start_shutdown(&mut self) {
        // Use the same bounded cancel/drain/reset sequence as STALL recovery.
        if matches!(self, Self::Open(_)) && let Err(e) = self.recover() {
            log::warn!("could not start USB pipe shutdown: {e}");
        }
    }

    fn finish(&mut self, deadline: Instant) {
        match std::mem::replace(self, Self::Closed) {
            Self::Open(mut ep) => {
                let _ = drain_cancelled(&mut ep, deadline);
            }
            Self::Recovering(result, _) => {
                match result.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
                    Ok(Ok(_)) => {}
                    Ok(Err(e)) => log::warn!("USB pipe shutdown failed: {e}"),
                    Err(e) => log::warn!("USB pipe shutdown did not complete: {e}"),
                }
            }
            Self::Closed => {}
        }
    }
}

// nusb frees outstanding transfers in its completion handler after the endpoint is dropped.
impl Drop for UsbTransport {
    fn drop(&mut self) {
        self.shutdown_bulk();
    }
}

impl BulkIo for UsbTransport {
    fn shutdown_bulk(&mut self) {
        let deadline = Instant::now() + PIPE_TIMEOUT;
        self.bulk_in.start_shutdown();
        for out in &mut self.bulk_out {
            out.start_shutdown();
        }
        self.bulk_in.finish(deadline);
        for out in &mut self.bulk_out {
            out.finish(deadline);
        }
    }

    fn submit_tx(&mut self, qsel: u8, packet: &[u8]) -> Result<()> {
        self.submit_tx_owned(qsel, packet.to_vec())
    }

    fn submit_tx_owned(&mut self, qsel: u8, packet: Vec<u8>) -> Result<()> {
        let idx = self
            .qsel_to_ep
            .get(qsel as usize)
            .copied()
            .flatten()
            .ok_or_else(|| DriverError::Unsupported(format!("no bulk OUT endpoint for qsel {qsel}")))?;
        poll_tx_pipes(&mut self.bulk_out)?;
        let BulkPipe::Open(ep) = &mut self.bulk_out[idx] else {
            return Err(DriverError::TxQueueFull);
        };
        let zlp = tx_needs_zlp(ep.pending(), packet.len(), ep.max_packet_size())?;
        ep.submit(Buffer::from(packet));
        if zlp {
            ep.submit(Buffer::new(0));
        }
        Ok(())
    }

    fn poll_rx(&mut self) -> Result<Option<Vec<u8>>> {
        self.poll_rx_with(<[u8]>::to_vec)
    }

    fn poll_rx_with<R>(&mut self, process: impl FnOnce(&[u8]) -> R) -> Result<Option<R>> {
        poll_tx_pipes(&mut self.bulk_out)?;
        let Some(ep) = self.bulk_in.poll_open()? else {
            return Ok(None);
        };
        fill_rx_queue(ep, self.rx_buf_size);
        let Some(c) = ep.wait_next_complete(Duration::ZERO) else {
            return Ok(None);
        };
        if c.status == Err(TransferError::Stall) {
            self.bulk_in.recover()?;
            return Ok(None);
        }
        // A zero-length completion still consumes one entry in the channel-switch drain.
        let mut buffer = c.into_result().map_err(xfer_err)?;
        let result = process(&buffer);
        buffer.clear();
        ep.submit(buffer);
        Ok(Some(result))
    }

    fn out_max_packet_size(&self) -> usize {
        self.out_mps
    }

    fn bulk_out_count(&self) -> usize {
        self.bulk_out.len()
    }

    fn usb_speed(&self) -> UsbSpeed {
        self.speed
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use radio_phy::PhyError;

    #[test]
    fn qsel_mapping_matches_rtw88_rqpn_tables() {
        // 4 EP: vo/vi→NORMAL(1), be/bk→LOW(2), mg→EXTRA(3), hi→HIGH(0)
        let t = qsel_to_ep_table(4).unwrap();
        assert_eq!((t[0], t[1], t[4], t[6]), (Some(2), Some(2), Some(1), Some(1)));
        assert_eq!((t[16], t[18], t[19], t[8]), (Some(0), Some(3), Some(0), None));
        // 3 EP: mg→HIGH(0)
        let t = qsel_to_ep_table(3).unwrap();
        assert_eq!((t[0], t[6], t[18]), (Some(2), Some(1), Some(0)));
        // 2 EP: vo/vi/be→NORMAL(1), bk/mg/hi→HIGH(0)
        let t = qsel_to_ep_table(2).unwrap();
        assert_eq!((t[0], t[1], t[18], t[16]), (Some(1), Some(0), Some(0), Some(0)));
        assert!(qsel_to_ep_table(1).is_err());
    }

    #[test]
    fn on_section_detection() {
        assert!(is_on_section(0x00F0) && is_on_section(0x1080));
        assert!(!is_on_section(0x0100) && !is_on_section(0x1200));
    }

    #[test]
    fn full_tx_queue_can_retry_after_completion() {
        let full = tx_needs_zlp(TX_MAX_PENDING, 17, 512).unwrap_err();
        assert!(matches!(PhyError::from(full), PhyError::Busy));
        assert_eq!(reap_tx_completions(TX_MAX_PENDING, || None).unwrap(), TxReap::Ready);
        assert!(!tx_needs_zlp(TX_MAX_PENDING - 1, 17, 512).unwrap());
        for mps in [8, 64, 512, 1024] {
            assert!(matches!(
                tx_needs_zlp(TX_MAX_PENDING - 1, 2 * mps, mps),
                Err(DriverError::TxQueueFull)
            ));
            assert!(tx_needs_zlp(TX_MAX_PENDING - 2, 2 * mps, mps).unwrap());
            assert!(!tx_needs_zlp(TX_MAX_PENDING - 1, 0, mps).unwrap());
        }
    }

    fn completion(actual_len: usize, status: std::result::Result<(), TransferError>) -> Completion {
        Completion {
            buffer: Buffer::from(vec![0u8; 16]),
            actual_len,
            status,
        }
    }

    #[test]
    fn stalled_bulk_out_completion_is_surfaced() {
        let mut statuses = [
            completion(16, Ok(())),
            completion(0, Err(TransferError::Stall)),
            completion(16, Ok(())),
        ]
        .into_iter();
        assert_eq!(reap_tx_completions(3, || statuses.next()).unwrap(), TxReap::Stalled);
        assert_eq!(statuses.len(), 1, "스톨 뒤의 완료는 복구 단계에서 정리하도록 남겨 둔다");
        // 큐가 가득 찬 상태여도 스톨 보고가 우선한다
        let mut stalled = Some(completion(5, Err(TransferError::Stall)));
        assert_eq!(
            reap_tx_completions(TX_MAX_PENDING, || stalled.take()).unwrap(),
            TxReap::Stalled
        );
        // 정상 완료와 분리(Disconnected)는 기존 동작 그대로
        assert_eq!(
            reap_tx_completions(1, || Some(completion(16, Ok(())))).unwrap(),
            TxReap::Ready
        );
        let mut gone = [completion(4, Ok(())), completion(0, Err(TransferError::Disconnected))].into_iter();
        assert!(matches!(
            reap_tx_completions(2, || gone.next()),
            Err(DriverError::Disconnected)
        ));
    }

    #[test]
    fn short_bulk_out_and_faults_fail_the_reap() {
        for c in [completion(15, Ok(())), completion(0, Err(TransferError::Fault))] {
            let mut ready = Some(c);
            assert!(matches!(
                reap_tx_completions(1, || ready.take()),
                Err(DriverError::Transfer(_))
            ));
        }
    }

    #[test]
    fn polling_all_tx_pipes_skips_pending_recovery_and_surfaces_a_sibling_error() {
        let (_busy, busy_result) = mpsc::channel();
        let (failed, failed_result) = mpsc::channel();
        let deadline = Instant::now() + PIPE_TIMEOUT;
        let mut pipes = [
            BulkPipe::Recovering(busy_result, deadline),
            BulkPipe::Recovering(failed_result, deadline),
        ];
        assert!(poll_tx_pipes(&mut pipes).is_ok());
        failed.send(Err(DriverError::Disconnected)).unwrap();
        assert!(matches!(poll_tx_pipes(&mut pipes), Err(DriverError::Disconnected)));
    }

    #[test]
    fn recovery_yields_and_never_reopens_after_failure_or_timeout() {
        let (send, result) = mpsc::channel();
        let mut pipe = BulkPipe::<In>::Recovering(result, Instant::now() + PIPE_TIMEOUT);
        assert!(pipe.poll_open().unwrap().is_none());
        send.send(Err(DriverError::Usb("failed to reset".into()))).unwrap();
        assert!(matches!(pipe.poll_open(), Err(DriverError::Usb(_))));
        assert!(matches!(pipe.poll_open(), Err(DriverError::Disconnected)));

        let (send, result) = mpsc::channel();
        let mut pipe = BulkPipe::<In>::Recovering(result, Instant::now());
        assert!(matches!(pipe.poll_open(), Err(DriverError::Disconnected)));
        assert!(send.send(Err(DriverError::Disconnected)).is_err());

        let (send, result) = mpsc::channel();
        let mut pipe = BulkPipe::<In>::Recovering(result, Instant::now() + PIPE_TIMEOUT);
        pipe.finish(Instant::now());
        assert!(send.send(Err(DriverError::Disconnected)).is_err());
    }

    #[test]
    fn usb_ids_exclude_other_chipsets_and_match_realtek_subset() {
        for (vid, pid) in [(0x0bda, 0xb812), (0x0bda, 0x1a2b), (0x13b1, 0x0043), (0xffff, 0xffff)] {
            assert!(matches!(
                UsbTransport::open_ids(vid, pid),
                Err(DriverError::Unsupported(_))
            ));
            assert!(!RTL8821CU_USB_IDS.contains(&(vid, pid)));
        }
        assert_eq!(RTL8821CU_USB_IDS.len(), 14);
        for id in [(0x2001, 0x331d), (0x7392, 0xc811), (0x7392, 0xd811), (0x2c4e, 0x0105)] {
            check_usb_id(id.0, id.1).unwrap();
        }
        let realtek: Vec<_> = RTL8821CU_USB_IDS
            .iter()
            .filter_map(|&(vid, pid)| (vid == RTL_VID).then_some(pid))
            .collect();
        assert_eq!(realtek, RTL8821CU_PIDS);
    }

    #[test]
    fn descriptor_accepts_two_through_six_outputs_and_multiple_inputs() {
        for n in 1..=7 {
            let num_eps = n + 2;
            let mut raw = vec![
                9,
                2,
                18 + 7 * num_eps,
                0,
                1,
                1,
                0,
                0x80,
                50,
                9,
                4,
                0,
                0,
                num_eps,
                255,
                255,
                255,
                0,
            ];
            for address in [0x82, 0x81].into_iter().chain(1..=n) {
                raw.extend([7, 5, address, 2, 0, 2, 0]);
            }
            let cfg = ConfigurationDescriptor::new(&raw).unwrap();
            let desc = cfg.interface_alt_settings().next().unwrap();
            if (2..=6).contains(&n) {
                assert_eq!(bulk_endpoints(&desc).unwrap(), (0x82, (1..=n).collect()));
                assert!(
                    qsel_to_ep_table(n.into())
                        .unwrap()
                        .iter()
                        .flatten()
                        .all(|ep| *ep < usize::from(n.min(4)))
                );
            } else {
                assert!(bulk_endpoints(&desc).is_err());
                assert!(qsel_to_ep_table(n.into()).is_err());
            }
        }
    }

    #[test]
    fn descriptor_selects_only_the_matching_wlan_function() {
        let mut raw = [
            9, 2, 48, 0, 2, 1, 0, 0x80, 50, 9, 4, 0, 0, 0, 0xe0, 1, 1, 0, // Bluetooth MI_00
            9, 4, 2, 0, 3, 0xff, 0xff, 0xff, 0, // WLAN MI_02
            7, 5, 0x81, 2, 0, 2, 0, 7, 5, 0x03, 2, 0, 2, 0, 7, 5, 0x02, 2, 0, 2, 0,
        ];
        let config = ConfigurationDescriptor::new(&raw).unwrap();
        assert_eq!(wlan_interface(config.clone(), None).unwrap(), 2);
        assert!(wlan_interface(config.clone(), Some(0)).is_err());
        assert_eq!(wlan_interface(config.clone(), Some(2)).unwrap(), 2);
        assert_eq!(
            bulk_endpoints(&config.interface_alt_settings().nth(1).unwrap()).unwrap(),
            (0x81, vec![3, 2])
        );
        for (index, invalid) in [(24, 0x42), (21, 1), (22, 1), (29, 0x80), (32, 0), (36, 0x82), (43, 3)] {
            let saved = raw[index];
            raw[index] = invalid;
            assert!(
                wlan_interface(ConfigurationDescriptor::new(&raw).unwrap(), None).is_err(),
                "index {index}"
            );
            raw[index] = saved;
        }
        let mut ambiguous = raw.to_vec();
        ambiguous.extend_from_slice(&raw[18..]);
        ambiguous[50] = 3;
        ambiguous[2] = ambiguous.len() as u8;
        ambiguous[4] = 3;
        let config = ConfigurationDescriptor::new(&ambiguous).unwrap();
        assert!(wlan_interface(config.clone(), None).is_err());
        assert_eq!(wlan_interface(config, Some(3)).unwrap(), 3);
    }

    #[test]
    fn register_blocks_must_fit_before_the_first_transfer() {
        assert!(check_register_range(0, 65_536).is_ok());
        assert!(check_register_range(0xffff, 0).is_ok());
        assert!(check_register_range(0xffff, 1).is_ok());
        assert!(check_register_range(0xffff, 2).is_err());
        assert!(check_register_range(1, usize::MAX).is_err());
    }

    #[test]
    fn wlan_interface_selection_rejects_non_wlan_and_prefers_vendor_specific() {
        let combo = [(0, 0xE0), (1, 0xE0), (2, 0xFF)];
        assert_eq!(select_wlan_interface_candidates(&combo, None), [2]);
        assert!(select_wlan_interface_candidates(&combo, Some(0)).is_empty());
        assert_eq!(select_wlan_interface_candidates(&combo, Some(2)), [2]);
        assert_eq!(
            select_wlan_interface_candidates(&[(0, 0x00), (1, 0xFF), (3, 0xFF)], None),
            [1, 3, 0]
        );
        assert_eq!(
            select_wlan_interface_candidates(&[(0, 0xFF), (1, 0x00), (2, 0xFF)], Some(1)),
            [1]
        );
        assert!(select_wlan_interface_candidates(&[(0, 0xFF)], Some(7)).is_empty());
        for class in radio_phy::NON_WLAN_USB_CLASSES {
            assert!(select_wlan_interface_candidates(&[(0, class)], Some(0)).is_empty());
        }
        assert_eq!(select_wlan_interface_candidates(&[], None), [0]);
        assert_eq!(select_wlan_interface_candidates(&[], Some(2)), [2]);
    }
}
