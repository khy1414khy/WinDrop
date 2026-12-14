//! `nusb` (WinUSB) 전송 계층 (Linux `mt76/usb.c`).
//!
//! `mt76u_set_endpoints` 와 같이 디스크립터 순서대로 bulk IN 2개(데이터 RX, MCU 응답)와
//! bulk OUT 6개(in-band 명령, AC BE/BK/VI/VO, HCCA)를 역할에 배정한다.
//! 레지스터 접근은 device recipient 벤더/클래스 제어 전송이다.

use std::time::{Duration, Instant};

use nusb::descriptors::{ConfigurationDescriptor, InterfaceDescriptor, TransferType};
use nusb::transfer::{Buffer, Bulk, Completion, ControlIn, ControlOut, ControlType, EndpointDirection, In, Out, Recipient, TransferError};
use nusb::{Endpoint, Interface, MaybeFuture};

use crate::error::{DriverError, Result};
use crate::io::{CtrlKind, TxEp, UsbIo};

pub const MEDIATEK_VID: u16 = 0x0E8D;

/// Linux `mt76x2u_device_table` 중 지원하는 MT7612U / MT7632U / MT7662U 동글.
pub const MT7612U_USB_IDS: &[(u16, u16)] = &[
    (0x0E8D, 0x7612), // MediaTek MT7612U reference
    (0x0E8D, 0x7632), // MediaTek MT7632U (HC-M7662BU1)
    (0x0E8D, 0x7662), // MediaTek MT7662U
    (0x0846, 0x9014), // Netgear WNDA3100v3
    (0x0846, 0x9053), // Netgear A6210
    (0x2357, 0x0137), // TP-Link TL-WDN6200
    (0x0B05, 0x17EB), // ASUS USB-AC55
    (0x0B05, 0x180B), // ASUS USB-N53 B1
    (0x0B05, 0x1833), // ASUS USB-AC54
];

/// `__MT_EP_IN_MAX` / `__MT_EP_OUT_MAX`.
pub const EP_IN_COUNT: usize = 2;
pub const EP_OUT_COUNT: usize = 6;
const CTRL_TIMEOUT: Duration = Duration::from_millis(500);
const CMD_TIMEOUT: Duration = Duration::from_secs(1);
const DRAIN_TIMEOUT: Duration = Duration::from_secs(2);
/// `MCU_RESP_URB_SIZE`.
const CMD_RESP_BUF_SIZE: usize = 1024;
/// 프레임 하나 (RX bulk aggregation 끔): DMA 헤더 + RXWI + 최대 MPDU + FCE info.
pub const RX_BUF_SIZE: usize = 16_384;
pub const RX_QUEUE_DEPTH: usize = 32;
pub const TX_MAX_PENDING: usize = 32;

pub fn is_supported(vid: u16, pid: u16) -> bool {
    MT7612U_USB_IDS.contains(&(vid, pid))
}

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

fn check_usb_id(vid: u16, pid: u16) -> Result<()> {
    if is_supported(vid, pid) {
        Ok(())
    } else {
        Err(DriverError::Unsupported(format!("MT7612U USB ID {vid:04X}:{pid:04X}")))
    }
}

/// 디스크립터 순서의 bulk 엔드포인트 (`mt76u_set_endpoints`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Pipes {
    pub interface: u8,
    /// `[MT_EP_IN_PKT_RX, MT_EP_IN_CMD_RESP]`.
    pub input: [u8; EP_IN_COUNT],
    /// `[INBAND_CMD, AC_BE, AC_BK, AC_VI, AC_VO, HCCA]`.
    pub output: [u8; EP_OUT_COUNT],
}

pub fn bulk_pipes(desc: &InterfaceDescriptor<'_>) -> Result<Pipes> {
    let number = desc.interface_number();
    if desc.alternate_setting() != 0 || desc.class() != 0xff {
        return Err(DriverError::Usb(format!("interface {number}: not a vendor-specific WLAN interface")));
    }
    if desc.endpoints().count() != usize::from(desc.num_endpoints()) {
        return Err(DriverError::Usb(format!("interface {number}: endpoint count differs from descriptor")));
    }
    let (mut input, mut output) = (Vec::new(), Vec::new());
    for ep in desc.endpoints().filter(|ep| ep.transfer_type() == TransferType::Bulk) {
        let addr = ep.address();
        if addr & 0x0f == 0 || addr & 0x70 != 0 || !matches!(ep.max_packet_size_raw(), 8 | 16 | 32 | 64 | 512 | 1024) {
            return Err(DriverError::Usb(format!("interface {number}: invalid bulk endpoint {addr:02X}")));
        }
        let list = if addr & 0x80 != 0 { &mut input } else { &mut output };
        if list.contains(&addr) {
            return Err(DriverError::Usb(format!("interface {number}: duplicate bulk endpoint {addr:02X}")));
        }
        list.push(addr);
    }
    if input.len() < EP_IN_COUNT || output.len() < EP_OUT_COUNT {
        return Err(DriverError::Usb(format!(
            "interface {number}: need {EP_IN_COUNT} bulk IN / {EP_OUT_COUNT} bulk OUT, got {} / {}",
            input.len(),
            output.len()
        )));
    }
    Ok(Pipes {
        interface: number,
        input: input[..EP_IN_COUNT].try_into().unwrap(),
        output: output[..EP_OUT_COUNT].try_into().unwrap(),
    })
}

pub fn wlan_interface(config: &ConfigurationDescriptor<'_>, preferred: Option<u8>) -> Result<Pipes> {
    let mut found = config
        .interface_alt_settings()
        .filter(|d| preferred.is_none_or(|mi| d.interface_number() == mi))
        .filter_map(|d| bulk_pipes(&d).ok());
    let pipes = found
        .next()
        .ok_or_else(|| DriverError::Usb(format!("no matching MT7612U WLAN interface (requested {preferred:?})")))?;
    if found.next().is_some() {
        return Err(DriverError::Usb("multiple MT7612U WLAN interfaces; select an interface number".into()));
    }
    Ok(pipes)
}

/// 완료된 bulk OUT 전송을 거둔다. STALL 이면 `Ok(true)`.
fn reap_tx(mut pending: usize, mut poll: impl FnMut() -> Option<Completion>) -> Result<bool> {
    let mut failure = None;
    while pending > 0 {
        let Some(c) = poll() else { break };
        pending -= 1;
        match c.status {
            Err(TransferError::Disconnected) => return Err(DriverError::Disconnected),
            Err(TransferError::Stall) => return Ok(true),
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
    failure.map_or(Ok(false), Err)
}

fn check_tx_room(pending: usize) -> Result<()> {
    if pending >= TX_MAX_PENDING { Err(DriverError::TxQueueFull) } else { Ok(()) }
}

fn drain<D: EndpointDirection>(ep: &mut Endpoint<Bulk, D>, deadline: Instant) -> Result<()> {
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

/// STALL 복구: 남은 전송을 취소하고 halt 를 해제한다.
fn recover<D: EndpointDirection>(ep: &mut Endpoint<Bulk, D>) -> Result<()> {
    ep.cancel_all();
    drain(ep, Instant::now() + DRAIN_TIMEOUT)?;
    ep.clear_halt().wait().map_err(usb_err)
}

pub struct UsbTransport {
    interface: Interface,
    data_in: Endpoint<Bulk, In>,
    resp_in: Endpoint<Bulk, In>,
    /// Descriptor order, with the in-band command pipe at index zero.
    out: Vec<Endpoint<Bulk, Out>>,
    best_effort_pipe: TxEp,
    rx_buf_size: usize,
    resp_buf_size: usize,
}

impl UsbTransport {
    /// 지원 목록의 첫 번째 동글을 연다.
    pub fn open() -> Result<Self> {
        let info = nusb::list_devices()
            .wait()
            .map_err(usb_err)?
            .find(|d| is_supported(d.vendor_id(), d.product_id()))
            .ok_or(DriverError::DeviceNotFound)?;
        Self::open_info(info, None)
    }

    /// `interface`(복합 장치의 `MI_xx`)를 우선해 연다. `None` 이면 WLAN 인터페이스를 자동 선택한다.
    pub fn open_ids_interface(vid: u16, pid: u16, interface: Option<u8>) -> Result<Self> {
        check_usb_id(vid, pid)?;
        let info = nusb::list_devices()
            .wait()
            .map_err(usb_err)?
            .find(|d| (d.vendor_id(), d.product_id()) == (vid, pid))
            .ok_or(DriverError::DeviceNotFound)?;
        Self::open_info(info, interface)
    }

    pub fn open_info(info: nusb::DeviceInfo, preferred: Option<u8>) -> Result<Self> {
        check_usb_id(info.vendor_id(), info.product_id())?;
        let device = info.open().wait().map_err(usb_err)?;
        let config = device.active_configuration().map_err(|e| DriverError::Usb(e.to_string()))?;
        let pipes = wlan_interface(&config, preferred)?;
        let interface = device.claim_interface(pipes.interface).wait().map_err(usb_err)?;
        log::info!(
            "claimed {:04X}:{:04X} interface {}: bulk IN {:02X?}, bulk OUT {:02X?}",
            info.vendor_id(),
            info.product_id(),
            pipes.interface,
            pipes.input,
            pipes.output
        );
        let mut data_in = interface.endpoint::<Bulk, In>(pipes.input[0]).map_err(usb_err)?;
        let mut resp_in = interface.endpoint::<Bulk, In>(pipes.input[1]).map_err(usb_err)?;
        let mut out = pipes
            .output
            .iter()
            .map(|&a| interface.endpoint::<Bulk, Out>(a).map_err(usb_err))
            .collect::<Result<Vec<_>>>()?;
        data_in.clear_halt().wait().map_err(usb_err)?;
        resp_in.clear_halt().wait().map_err(usb_err)?;
        for ep in &mut out {
            ep.clear_halt().wait().map_err(usb_err)?;
        }
        // On this SuperSpeed WinUSB layout EP04 stalls during monitor RX.
        // Configure EP05's contention parameters for the BE traffic it carries.
        let best_effort_pipe = if cfg!(windows)
            && (info.vendor_id(), info.product_id()) == (0x0e8d, 0x7612)
            && info.speed() == Some(nusb::Speed::Super)
            && pipes.input[0] == 0x84 && pipes.output[1..3] == [0x04, 0x05]
        {
            TxEp::AcBk
        } else {
            TxEp::AcBe
        };
        let rx_buf_size = RX_BUF_SIZE.next_multiple_of(data_in.max_packet_size());
        let resp_buf_size = CMD_RESP_BUF_SIZE.next_multiple_of(resp_in.max_packet_size());
        let mut t = Self { interface, data_in, resp_in, out, best_effort_pipe, rx_buf_size, resp_buf_size };
        t.fill_rx();
        Ok(t)
    }

    fn fill_rx(&mut self) {
        while self.data_in.pending() < RX_QUEUE_DEPTH {
            self.data_in.submit(Buffer::new(self.rx_buf_size));
        }
    }

    fn poll_tx_pipes(&mut self) -> Result<()> {
        for ep in &mut self.out[1..] {
            if reap_tx(ep.pending(), || ep.wait_next_complete(Duration::ZERO))? {
                recover(ep)?;
                return Err(DriverError::Transfer("bulk OUT stalled; pipe recovered".into()));
            }
        }
        Ok(())
    }
}

impl UsbIo for UsbTransport {
    fn best_effort_pipe(&self) -> TxEp {
        self.best_effort_pipe
    }

    fn ctrl_out(&mut self, kind: CtrlKind, request: u8, value: u16, index: u16, data: &[u8]) -> Result<()> {
        let control_type = match kind {
            CtrlKind::Vendor => ControlType::Vendor,
            CtrlKind::Class => ControlType::Class,
        };
        let req = ControlOut { control_type, recipient: Recipient::Device, request, value, index, data };
        self.interface.control_out(req, CTRL_TIMEOUT).wait().inspect_err(|e| {
            log::warn!("control OUT {kind:?} req={request:#04x} value={value:#06x} index={index:#06x}: {e}");
        }).map_err(xfer_err)
    }

    fn ctrl_in(&mut self, request: u8, value: u16, index: u16, buf: &mut [u8]) -> Result<()> {
        let req = ControlIn {
            control_type: ControlType::Vendor,
            recipient: Recipient::Device,
            request,
            value,
            index,
            length: buf.len() as u16,
        };
        let data = self.interface.control_in(req, CTRL_TIMEOUT).wait().inspect_err(|e| {
            log::warn!("control IN req={request:#04x} value={value:#06x} index={index:#06x}: {e}");
        }).map_err(xfer_err)?;
        if data.len() != buf.len() {
            return Err(DriverError::Transfer(format!(
                "short control read (req {request:#04x}, {value:04X}:{index:04X}): {} of {}",
                data.len(),
                buf.len()
            )));
        }
        buf.copy_from_slice(&data);
        Ok(())
    }

    fn send_cmd(&mut self, packet: &[u8]) -> Result<()> {
        let ep = &mut self.out[0];
        if ep.pending() > 0 {
            drain(ep, Instant::now() + DRAIN_TIMEOUT)?;
        }
        let c = ep.transfer_blocking(Buffer::from(packet.to_vec()), CMD_TIMEOUT);
        match c.status {
            Err(TransferError::Stall) => {
                ep.clear_halt().wait().map_err(usb_err)?;
                Err(DriverError::Transfer("in-band command endpoint stalled".into()))
            }
            Err(TransferError::Cancelled) => Err(DriverError::Timeout("in-band command bulk OUT".into())),
            Err(e) => Err(xfer_err(e)),
            Ok(()) if c.actual_len != packet.len() => Err(DriverError::Transfer(format!(
                "short command bulk OUT: {} of {} bytes",
                c.actual_len,
                packet.len()
            ))),
            Ok(()) => Ok(()),
        }
    }

    fn recv_cmd_resp(&mut self, timeout: Duration) -> Result<Option<Vec<u8>>> {
        // A timed-out read stays queued and is returned by the next call.
        if self.resp_in.pending() == 0 {
            self.resp_in.submit(Buffer::new(self.resp_buf_size));
        }
        let Some(c) = self.resp_in.wait_next_complete(timeout) else { return Ok(None) };
        match c.status {
            Err(TransferError::Stall) => {
                self.resp_in.clear_halt().wait().map_err(usb_err)?;
                Ok(None)
            }
            _ => Ok(Some(c.into_result().map_err(xfer_err)?.into_vec())),
        }
    }

    fn submit_tx(&mut self, ep: TxEp, packet: &[u8]) -> Result<()> {
        self.submit_tx_owned(ep, packet.to_vec())
    }

    fn submit_tx_owned(&mut self, ep: TxEp, packet: Vec<u8>) -> Result<()> {
        self.poll_tx_pipes()?;
        let ep = if ep == TxEp::AcBe { self.best_effort_pipe } else { ep };
        let out = &mut self.out[ep.index()];
        check_tx_room(out.pending())?;
        out.submit(Buffer::from(packet));
        Ok(())
    }

    fn poll_rx(&mut self) -> Result<Option<Vec<u8>>> {
        self.poll_rx_with(<[u8]>::to_vec)
    }

    fn poll_rx_with<T>(&mut self, process: impl FnOnce(&[u8]) -> T) -> Result<Option<T>> {
        self.poll_tx_pipes()?;
        self.fill_rx();
        let Some(c) = self.data_in.wait_next_complete(Duration::ZERO) else { return Ok(None) };
        if c.status == Err(TransferError::Stall) {
            recover(&mut self.data_in)?;
            self.fill_rx();
            return Ok(None);
        }
        let mut buffer = c.into_result().map_err(xfer_err)?;
        let result = process(&buffer);
        buffer.clear();
        self.data_in.submit(buffer);
        Ok(Some(result))
    }
}

// nusb frees outstanding transfers after the endpoint is dropped; cancel and drain first.
impl Drop for UsbTransport {
    fn drop(&mut self) {
        let deadline = Instant::now() + DRAIN_TIMEOUT;
        self.data_in.cancel_all();
        self.resp_in.cancel_all();
        for ep in &mut self.out {
            ep.cancel_all();
        }
        let _ = drain(&mut self.data_in, deadline);
        let _ = drain(&mut self.resp_in, deadline);
        for ep in &mut self.out {
            let _ = drain(ep, deadline);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use radio_phy::PhyError;

    #[test]
    fn usb_id_table_matches_supported_dongles() {
        assert_eq!(MT7612U_USB_IDS.len(), 9);
        for id in [(0x0e8d, 0x7612), (0x0e8d, 0x7632), (0x0e8d, 0x7662), (0x0846, 0x9053), (0x0b05, 0x1833)] {
            assert!(is_supported(id.0, id.1));
        }
        for (vid, pid) in [(0x0e8d, 0x7610), (0x0e8d, 0x7961), (0x0bda, 0xb812), (0xffff, 0xffff)] {
            assert!(!is_supported(vid, pid));
            assert!(matches!(UsbTransport::open_ids_interface(vid, pid, None), Err(DriverError::Unsupported(_))));
        }
    }

    /// Interface 0 = vendor WLAN (2 IN + 6 OUT bulk), interface 1 = Bluetooth (0xE0).
    fn config_bytes() -> Vec<u8> {
        let mut raw = vec![9, 2, 0, 0, 2, 1, 0, 0x80, 250];
        raw.extend([9, 4, 0, 0, 8, 0xff, 0xff, 0xff, 0]);
        for addr in [0x84, 0x85, 0x08, 0x04, 0x05, 0x06, 0x07, 0x09] {
            raw.extend([7, 5, addr, 2, 0, 2, 0]);
        }
        raw.extend([9, 4, 1, 0, 1, 0xe0, 1, 1, 0]);
        raw.extend([7, 5, 0x81, 3, 16, 0, 1]);
        raw[2] = raw.len() as u8;
        raw
    }

    #[test]
    fn endpoints_follow_descriptor_order() {
        let raw = config_bytes();
        let config = ConfigurationDescriptor::new(&raw).unwrap();
        let pipes = wlan_interface(&config, None).unwrap();
        assert_eq!(pipes, Pipes { interface: 0, input: [0x84, 0x85], output: [0x08, 0x04, 0x05, 0x06, 0x07, 0x09] });
        assert_eq!(wlan_interface(&config, Some(0)).unwrap(), pipes);
        assert!(wlan_interface(&config, Some(1)).is_err());
        assert!(wlan_interface(&config, Some(5)).is_err());
    }

    #[test]
    fn rejects_incomplete_or_invalid_interfaces() {
        let raw = config_bytes();
        // Endpoint 0x08 starts at offset 32. Interface class, a missing OUT (turned into
        // interrupt), a duplicate address and a bad max packet size.
        for (index, value) in [(14, 0x00), (35, 3), (34, 0x04), (36, 7)] {
            let mut bad = raw.clone();
            bad[index] = value;
            let config = ConfigurationDescriptor::new(&bad).unwrap();
            assert!(wlan_interface(&config, None).is_err(), "index {index}");
        }
    }

    fn completion(actual_len: usize, status: std::result::Result<(), TransferError>) -> Completion {
        Completion { buffer: Buffer::from(vec![0u8; 16]), actual_len, status }
    }

    #[test]
    fn tx_queue_limit_and_completion_reaping() {
        assert!(matches!(PhyError::from(check_tx_room(TX_MAX_PENDING).unwrap_err()), PhyError::Busy));
        check_tx_room(TX_MAX_PENDING - 1).unwrap();
        assert!(!reap_tx(TX_MAX_PENDING, || None).unwrap());
        let mut done = [completion(16, Ok(())), completion(0, Err(TransferError::Stall)), completion(16, Ok(()))].into_iter();
        assert!(reap_tx(3, || done.next()).unwrap());
        assert_eq!(done.len(), 1);
        for c in [completion(15, Ok(())), completion(0, Err(TransferError::Fault))] {
            let mut one = Some(c);
            assert!(matches!(reap_tx(1, || one.take()), Err(DriverError::Transfer(_))));
        }
        let mut gone = Some(completion(0, Err(TransferError::Disconnected)));
        assert!(matches!(reap_tx(1, || gone.take()), Err(DriverError::Disconnected)));
    }
}
