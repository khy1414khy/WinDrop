//! WinUSB transport for the Jaguar USB WLAN function.
use std::sync::mpsc::{self, Receiver, TryRecvError};
use std::time::{Duration, Instant};

use nusb::descriptors::{ConfigurationDescriptor, InterfaceDescriptor, TransferType};
use nusb::transfer::{
    Buffer, Bulk, Completion, ControlIn, ControlOut, ControlType, EndpointDirection, In, Out,
    Recipient, TransferError,
};
use nusb::{Endpoint, Interface, MaybeFuture, Speed};

use crate::chip::Chip;
use crate::error::{DriverError, Result};
pub use crate::io::UsbSpeed;
use crate::io::{BulkIo, RegIo};
use crate::mac::queues;

const RTW_USB_CMD_REQ: u8 = 0x05;
const VENDOR_REQ_MAX: usize = 254;
const CTRL_TIMEOUT: Duration = Duration::from_millis(500);
const PIPE_TIMEOUT: Duration = Duration::from_secs(2);
/// `RTW_USB_MAX_RECVBUF_SZ`.
pub const RX_BUF_SIZE: usize = 32_768;
/// `RTW_USB_RXCB_NUM` 보다 넉넉하게 (80 MHz VHT A-MPDU 버스트 시 USB bulk IN 유휴 방지).
pub const RX_QUEUE_DEPTH: usize = 32;
pub const TX_MAX_PENDING: usize = 32;
// Keep a short USB pipeline for BE. Completed URBs may still be queued in the MAC.
const BE_MAX_PENDING: usize = 8;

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

fn qsel_to_ep_table(n: usize) -> Result<[Option<usize>; 20]> {
    let [vo, vi, be, bk, mg, hi] = queues(n)?;
    let mut map = [None; 20];
    for (q, ep) in [be, bk, bk, be, vi, vi, vo, vo].into_iter().enumerate() {
        map[q] = Some(ep);
    }
    map[16..].copy_from_slice(&[Some(hi), Some(hi), Some(mg), Some(hi)]);
    Ok(map)
}

pub struct UsbTransport {
    pub(crate) chip: Chip,
    interface: Interface,
    bulk_in: BulkPipe<In>,
    bulk_out: Vec<BulkPipe<Out>>,
    qsel_to_ep: [Option<usize>; 20],
    speed: UsbSpeed,
    rx_buf_size: usize,
    // Retunes cancel the entire IN queue. Keep its storage for the next channel.
    rx_spares: Vec<Buffer>,
}

pub use radio_phy::select_wlan_interface_candidates;

fn check_usb_id(vid: u16, pid: u16) -> Result<()> {
    if (vid, pid) == (0x0bda, 0x1a2b) {
        return Err(DriverError::Unsupported(
            "Realtek CD-ROM mode; WLAN interface unavailable".into(),
        ));
    }
    if Chip::lookup(vid, pid).is_some() {
        Ok(())
    } else {
        Err(DriverError::Unsupported(format!(
            "RTL88xxAU USB ID {vid:04X}:{pid:04X}"
        )))
    }
}

/// rtw8812au.c / rtw8821au.c matches FF/FF/FF. Keep the descriptor's OUT order for the queue mapping.
fn bulk_endpoints(desc: &InterfaceDescriptor<'_>) -> Result<(u8, Vec<u8>)> {
    let number = desc.interface_number();
    if (
        desc.class(),
        desc.subclass(),
        desc.protocol(),
        desc.alternate_setting(),
    ) != (0xff, 0xff, 0xff, 0)
    {
        return Err(DriverError::Usb(format!(
            "interface {number}: not an RTL88xxAU WLAN interface"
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
    for ep in desc
        .endpoints()
        .filter(|ep| ep.transfer_type() == TransferType::Bulk)
    {
        let addr = ep.address();
        if addr & 0x0f == 0
            || addr & 0x70 != 0
            || !matches!(ep.max_packet_size_raw(), 8 | 16 | 32 | 64 | 512 | 1024)
        {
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
    let input = input
        .ok_or_else(|| DriverError::Usb(format!("interface {number}: no bulk IN endpoint")))?;
    if !(2..=4).contains(&outs.len()) {
        return Err(DriverError::Usb(format!(
            "interface {number}: expected 2..=4 bulk OUT endpoints, got {}",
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
            "no matching RTL88xxAU WLAN interface (requested {preferred:?})"
        ))
    })?;
    if candidates.next().is_some() {
        return Err(DriverError::Usb(
            "multiple RTL88xxAU WLAN interfaces; select an interface number".into(),
        ));
    }
    Ok(desc.interface_number())
}

impl UsbTransport {
    pub fn open() -> Result<Self> {
        let info = nusb::list_devices()
            .wait()
            .map_err(usb_err)?
            .find(|d| Chip::lookup(d.vendor_id(), d.product_id()).is_some())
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
        Self::from_interface(
            Chip::lookup(info.vendor_id(), info.product_id()).ok_or(DriverError::DeviceNotFound)?,
            interface,
            in_addr,
            outs,
            speed,
        )
    }

    fn from_interface(
        chip: Chip,
        interface: Interface,
        in_addr: u8,
        outs: Vec<u8>,
        speed: UsbSpeed,
    ) -> Result<Self> {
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
        let rx_buf_size = RX_BUF_SIZE.next_multiple_of(bulk_in.max_packet_size());
        Ok(Self {
            chip,
            interface,
            bulk_in: BulkPipe::Open(bulk_in),
            bulk_out: bulk_out.into_iter().map(BulkPipe::Open).collect(),
            qsel_to_ep,
            speed,
            rx_buf_size,
            rx_spares: Vec::with_capacity(RX_QUEUE_DEPTH),
        })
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
        self.interface
            .control_out(req, CTRL_TIMEOUT)
            .wait()
            .map_err(xfer_err)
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
            let data = self
                .interface
                .control_in(req, CTRL_TIMEOUT)
                .wait()
                .map_err(xfer_err)?;
            if data.len() != chunk.len() {
                return Err(DriverError::Transfer(format!(
                    "short read at 0x{a:04X}: {} of {}",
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
            let a = addr + (i * VENDOR_REQ_MAX) as u16;
            self.raw_write(a, chunk)?;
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
fn reap_tx_completions(
    mut pending: usize,
    mut poll: impl FnMut() -> Option<Completion>,
) -> Result<TxReap> {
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
                    DriverError::Transfer(format!(
                        "short bulk OUT: {} of {} bytes",
                        c.actual_len,
                        c.buffer.len()
                    ))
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
        let Some(ep) = pipe.poll_open()? else {
            continue;
        };
        if reap_tx_completions(ep.pending(), || ep.wait_next_complete(Duration::ZERO))?
            == TxReap::Stalled
        {
            pipe.recover()?;
            return Err(DriverError::Transfer(
                "bulk OUT stalled; recovering pipe".into(),
            ));
        }
    }
    Ok(())
}

fn tx_needs_zlp(chip: Chip, qsel: u8, pending: usize, len: usize, mps: usize) -> Result<bool> {
    let limit = if chip == Chip::Rtl8812au && matches!(qsel, 0 | 3) {
        BE_MAX_PENDING
    } else {
        TX_MAX_PENDING
    };
    let zlp = len != 0 && len.is_multiple_of(mps);
    if pending >= limit - usize::from(zlp) {
        return Err(DriverError::TxQueueFull);
    }
    Ok(zlp)
}

fn fill_rx_queue(ep: &mut Endpoint<Bulk, In>, buf_size: usize, spares: &mut Vec<Buffer>) {
    while ep.pending() < RX_QUEUE_DEPTH {
        ep.submit(spares.pop().unwrap_or_else(|| Buffer::new(buf_size)));
    }
}

fn drain_cancelled<D: EndpointDirection>(
    ep: &mut Endpoint<Bulk, D>,
    deadline: Instant,
    mut recycle: impl FnMut(Buffer),
) -> Result<()> {
    while ep.pending() > 0 {
        match ep.wait_next_complete(deadline.saturating_duration_since(Instant::now())) {
            Some(c) if c.status == Err(TransferError::Disconnected) => {
                return Err(DriverError::Disconnected);
            }
            Some(c) => recycle(c.buffer),
            None => {
                log::warn!(
                    "timed out draining USB endpoint {:02X}",
                    ep.endpoint_address()
                );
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
            let result = drain_cancelled(&mut ep, deadline, drop).and_then(|()| {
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

    fn cancel_all(&mut self) {
        if let Self::Open(ep) = self {
            ep.cancel_all();
        }
    }

    fn finish(&mut self, deadline: Instant) {
        match std::mem::replace(self, Self::Closed) {
            Self::Open(mut ep) => {
                let _ = drain_cancelled(&mut ep, deadline, drop);
            }
            Self::Recovering(result, _) => {
                let _ = result.recv_timeout(deadline.saturating_duration_since(Instant::now()));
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
        self.bulk_in.cancel_all();
        for out in &mut self.bulk_out {
            out.cancel_all();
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
        let zlp = tx_needs_zlp(self.chip, qsel, ep.pending(), packet.len(), ep.max_packet_size())?;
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
        fill_rx_queue(ep, self.rx_buf_size, &mut self.rx_spares);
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

    fn prepare_retune(&mut self) -> Result<()> {
        // Complete writes on the old channel before changing RF. Cancel every old IN request.
        let deadline = Instant::now() + PIPE_TIMEOUT;
        for pipe in &mut self.bulk_out {
            let ep = pipe.poll_open()?.ok_or(DriverError::TxQueueFull)?;
            while ep.pending() > 0 {
                let c = ep
                    .wait_next_complete(deadline.saturating_duration_since(Instant::now()))
                    .ok_or_else(|| DriverError::Timeout("pending bulk OUT before retune".into()))?;
                if c.status == Err(TransferError::Stall) {
                    pipe.recover()?;
                    return Err(DriverError::Transfer(
                        "bulk OUT stalled before retune".into(),
                    ));
                }
                c.status.map_err(xfer_err)?;
                if c.actual_len != c.buffer.len() {
                    return Err(DriverError::Transfer("short bulk OUT before retune".into()));
                }
            }
        }
        let ep = self
            .bulk_in
            .poll_open()?
            .ok_or_else(||DriverError::Transfer("RX pipe recovering".into()))?;
        ep.cancel_all();
        drain_cancelled(ep, deadline, |mut buffer| {
            buffer.clear();
            self.rx_spares.push(buffer);
        })
    }

    fn bulk_out_count(&self) -> usize {
        self.bulk_out.len()
    }

    fn bulk_out_pending(&self) -> Vec<Option<usize>> {
        self.bulk_out
            .iter()
            .map(|pipe| match pipe {
                BulkPipe::Open(ep) => Some(ep.pending()),
                _ => None,
            })
            .collect()
    }

    fn usb_speed(&self) -> UsbSpeed {
        self.speed
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn be_pending_limit_reserves_space_for_the_entire_transfer() {
        use Chip::{Rtl8812au, Rtl8821au};
        for (chip, qsel, limit) in [
            (Rtl8812au, 0, 8), (Rtl8812au, 3, 8), (Rtl8812au, 1, 32),
            (Rtl8812au, 6, 32), (Rtl8812au, 18, 32), (Rtl8821au, 0, 32),
        ] {
            for mps in [64, 512, 1024] {
                let check = |pending, len| tx_needs_zlp(chip, qsel, pending, len, mps);
                assert!(!check(limit - 1, mps + 8).unwrap());
                assert!(check(limit - 2, mps * 2).unwrap());
                assert!(matches!(check(limit - 1, mps), Err(DriverError::TxQueueFull)));
                assert!(matches!(check(limit, mps + 1), Err(DriverError::TxQueueFull)));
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
        for (index, invalid) in [
            (24, 0x42),
            (21, 1),
            (22, 1),
            (29, 0x80),
            (32, 0),
            (36, 0x82),
            (43, 3),
        ] {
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
