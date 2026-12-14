//! Linux v6.19 rtw89/usb.c and rtw8852bu.c. Pipe indices follow descriptor order.
use crate::{Result, error};
use nusb::{Endpoint, Interface, MaybeFuture, Speed, descriptors::{ConfigurationDescriptor, TransferType}, transfer::{Buffer, Bulk, EndpointDirection, TransferError, ControlIn, ControlOut, ControlType, In, Out, Recipient}};
use std::time::{Duration, Instant};

pub const RTL8832BU_USB_IDS: &[(u16,u16)] = &[
    (0x0bda,0xb832),(0x0bda,0xb83a),(0x0bda,0xb852),(0x0bda,0xb85a),(0x0bda,0xa85b),
    (0x0586,0x3428),(0x0b05,0x1a62),(0x2001,0x3327),(0x3574,0x6121),(0x35bc,0x0100),
    (0x35bc,0x0108),(0x7392,0x6822)
];

#[derive(Debug,PartialEq)]
pub(crate) struct Pipes { pub number:u8, pub alt:u8, pub input:u8, pub outputs:Vec<u8> }

// Indices in the bulk OUT descriptor list, from rtw8852b_usb_info.bulkout_id.
pub(crate) const B0MG_PIPE:usize=0;
pub(crate) const H2C_PIPE:usize=2;
pub(crate) const ACH0_PIPE:usize=3;
pub(crate) const RX_QUEUE_DEPTH: usize = 32;
const TX_QUEUE_DEPTH: usize = 32;
const RX_BUFFER_SIZE: usize = 32_768;

pub(crate) fn select(config:ConfigurationDescriptor<'_>, preferred:Option<u8>)->Result<Pipes>{
    let mut choices=Vec::new();
    for d in config.interface_alt_settings() {
        let number=d.interface_number();
        if preferred.is_some_and(|n| n!=number) || (d.class(),d.subclass(),d.protocol())!=(255,255,255) {continue}
        let mut inputs=Vec::new();
        let mut outputs=Vec::new();
        if d.endpoints().count()!=usize::from(d.num_endpoints()){continue}
        for ep in d.endpoints().filter(|ep| ep.transfer_type()==TransferType::Bulk){
            let a=ep.address();
            let list=if a&128!=0 {&mut inputs} else {&mut outputs};
            if list.contains(&a) || a&15==0 || a&0x70!=0 || !matches!(ep.max_packet_size_raw(),8|16|32|64|512|1024) {return Err(error("invalid bulk endpoint descriptor"))}
            list.push(a);
        }
        if !inputs.is_empty() && outputs.len()>=2 {choices.push(Pipes{number,alt:d.alternate_setting(),input:inputs[0],outputs});}
    }
    choices.sort_by_key(|p|(p.outputs.len()<7,p.outputs.len()<=ACH0_PIPE,p.outputs.len()<=H2C_PIPE,p.alt));
    let first=choices.first().ok_or_else(||error("no matching FF/FF/FF WLAN interface"))?;
    if choices.iter().any(|p|p.number!=first.number){return Err(error("ambiguous WLAN interfaces: specify an interface number"))}
    Ok(choices.remove(0))
}

pub(crate) trait Io:Send {
    fn read(&mut self,addr:u32,width:usize)->Result<u32>;
    fn write(&mut self,addr:u32,width:usize,value:u32)->Result<()>;
    fn send(&mut self,pipe:usize,bytes:Vec<u8>)->Result<()>;
    fn flush_tx(&mut self)->Result<()>{Ok(())}
    fn receive(&mut self)->Result<Option<&[u8]>>;
    fn reset_rx(&mut self)->Result<()>;
    fn start_rx(&mut self)->Result<()>;
    fn shutdown_bulk(&mut self);
    fn delay(&self,us:u64){std::thread::sleep(Duration::from_micros(us))}
    fn update(&mut self,addr:u32,width:usize,mask:u32,bits:u32)->Result<()> {
        if mask == u32::MAX && width==4 {return self.write(addr,width,bits)}
        let old=self.read(addr,width)?;
        self.write(addr,width,(old & !mask)|(bits & mask))
    }
    fn field(&mut self,addr:u32,mask:u32,val:u32)->Result<()> {
        self.update(addr,4,mask,val<<mask.trailing_zeros())
    }
    fn poll(&mut self,addr:u32,mask:u32,want:u32,timeout_ms:u64)->Result<u32>{
        let start=Instant::now();
        loop {
            let value=self.read(addr,4)?;
            if value & mask==want {return Ok(value)}
            if start.elapsed()>=Duration::from_millis(timeout_ms){return Err(error(format!("register {addr:#x} timed out: read {value:#x}, mask {mask:#x}, expected {want:#x}")))}
            self.delay(10);
        }
    }
}

/// Result of the vendor `get_usb_support_ability_8852b()` query (`_usb.h` values in the
/// discriminants): which USB generations the adapter's bootstrap/efuse configuration allows.
#[derive(Debug,Clone,Copy,PartialEq,Eq)]
pub enum UsbSupportAbility {
    /// `FORCEUSB2MODE`: the USB3 MAC is forced to high speed; the adapter never links at 5 Gb/s.
    ForceUsb2 = 0,
    /// `FORCEUSB3MODE`: no USB2<->USB3 transition is armed.
    ForceUsb3 = 1,
    /// `SWITCHMODE`: the adapter can re-enumerate between USB2 and USB3 (`u2u3_switch_8852b()`).
    Switch = 2,
}
/// Read-only port of `get_usb_support_ability_8852b()`. It reads two registers and never
/// writes `R_AX_PAD_CTRL2`, so it cannot trigger the U2/U3 re-enumeration.
pub(crate) fn usb_support_ability(io:&mut dyn Io)->Result<UsbSupportAbility>{
    let host=io.read(crate::regs::R_AX_USB_HOST_REQUEST_2,4)?;
    let pad=io.read(crate::regs::R_AX_PAD_CTRL2,4)?;
    if [host,pad].iter().any(|v|matches!(*v,u32::MAX|0xdead_beef)) {return Err(radio_phy::PhyError::NotReady)}
    Ok(if host & crate::regs::B_AX_R_FORCE_U3MAC_HS_MODE!=0 {UsbSupportAbility::ForceUsb2}
       else if pad & crate::regs::B_AX_USB3_USB2_TRANSITION!=0 {UsbSupportAbility::Switch}
       else {UsbSupportAbility::ForceUsb3})
}
pub(crate) struct Usb {
    iface: Interface,
    input: Endpoint<Bulk, In>,
    outputs: Vec<Endpoint<Bulk, Out>>,
    rx_buffer: Buffer,
    rx_pool: Vec<Buffer>,
}
// Reserve the frame and its terminating zero-length packet together. The
// radio thread also processes inbound ACKs, so never park it for queue space.
fn check_tx_space(pending: usize, zlp: bool) -> Result<()> {
    if pending >= TX_QUEUE_DEPTH - usize::from(zlp) {
        return Err(radio_phy::PhyError::Busy);
    }
    Ok(())
}

impl Usb{
    fn reap_tx(&mut self, drain: bool) -> Result<()> {
        let deadline = drain.then(|| Instant::now() + Duration::from_secs(2));
        for ep in &mut self.outputs {
            while ep.pending() != 0 {
                let timeout = deadline.map_or(Duration::ZERO, |end| end.saturating_duration_since(Instant::now()));
                let addr = ep.endpoint_address();
                let Some(c) = ep.wait_next_complete(timeout) else {
                    if !drain { break; }
                    return Err(error(format!("bulk OUT endpoint {addr:#04x} drain timeout ({} pending)", ep.pending())));
                };
                c.status.map_err(|e| error(format!("bulk OUT endpoint {addr:#04x}: {e}")))?;
                if c.actual_len != c.buffer.len() { return Err(error(format!("short bulk OUT on {addr:#04x}"))) }
            }
        }
        Ok(())
    }
    pub fn open(info:nusb::DeviceInfo,preferred:Option<u8>)->Result<(Self,u8)>{
        if !RTL8832BU_USB_IDS.contains(&(info.vendor_id(),info.product_id())){return Err(error("unsupported USB ID"))}
        let dev=info.open().wait().map_err(error)?;
        let p=select(dev.active_configuration().map_err(error)?,preferred)?;
        if p.outputs.len()<=ACH0_PIPE {return Err(error("WLAN interface lacks bulk OUT pipes for H2C and data support (indices 2 and 3)"))}
        let iface=dev.claim_interface(p.number).wait().map_err(error)?;
        if iface.get_alt_setting()!=p.alt {iface.set_alt_setting(p.alt).wait().map_err(error)?;}
        let mut input: Endpoint<Bulk, In> = iface.endpoint(p.input).map_err(error)?;
        let mut outputs: Vec<Endpoint<Bulk, Out>> = p.outputs.iter().map(|a|iface.endpoint(*a).map_err(error)).collect::<Result<_>>()?;
        input.clear_halt().wait().map_err(error)?;
        for ep in &mut outputs {
            ep.clear_halt().wait().map_err(error)?;
        }
        let speed=match info.speed(){Some(Speed::Super|Speed::SuperPlus)=>0,Some(Speed::High)=>1,_=>2};
        Ok((Self{iface,input,outputs,rx_buffer:Buffer::new(RX_BUFFER_SIZE),rx_pool:Vec::with_capacity(RX_QUEUE_DEPTH)},speed))
    }
    fn raw_read(&self,a:u32,n:usize)->Result<u32>{
        let data=self.iface.control_in(ControlIn{control_type:ControlType::Vendor,recipient:Recipient::Device,request:5,value:a as u16,index:(a>>16) as u16,length:n as u16},Duration::from_millis(500)).wait()
            .map_err(|e|error(format!("control IN register {a:#x} ({n} bytes): {e}")))?;
        if data.len()!=n {return Err(error("short register read"))}
        let mut b=[0;4]; b[..n].copy_from_slice(&data);Ok(u32::from_le_bytes(b))
    }
}
fn drain_cancelled<D: EndpointDirection>(
    ep: &mut Endpoint<Bulk, D>, deadline: Instant, mut recycle: impl FnMut(Buffer),
) -> Result<()> {
    let mut failure = None;
    while ep.pending() != 0 {
        let c = ep.wait_next_complete(deadline.saturating_duration_since(Instant::now()))
            .ok_or_else(|| error(format!("endpoint {:#04x} cancellation timeout", ep.endpoint_address())))?;
        if let Err(e) = c.status && e != TransferError::Cancelled {
            failure.get_or_insert(e);
        }
        recycle(c.buffer);
    }
    failure.map_or(Ok(()), |e| Err(error(e)))
}

impl Io for Usb {
    fn read(&mut self,a:u32,n:usize)->Result<u32>{
        if (0xc000..=0xffff).contains(&a) {
            for _ in 0..5 {
                let v=self.raw_read(a & !3,4)?;
                if v!=0xdead_beef {return Ok((v >> ((a&3)*8)) & (u32::MAX >> ((4-n)*8)))}
                self.write(crate::regs::R_AX_CK_EN,4,crate::regs::B_AX_CMAC_ALLCKEN)?;
            }
            return Err(error("CMAC clock unavailable"))
        }
        self.raw_read(a,n)
    }
    fn write(&mut self,a:u32,n:usize,v:u32)->Result<()>{
        self.iface.control_out(ControlOut{control_type:ControlType::Vendor,recipient:Recipient::Device,request:5,value:a as u16,index:(a>>16) as u16,data:&v.to_le_bytes()[..n]},Duration::from_millis(500)).wait()
            .map_err(|e|error(format!("control OUT register {a:#x} ({n} bytes): {e}")))
    }
    fn send(&mut self,pipe:usize,b:Vec<u8>)->Result<()>{
        self.reap_tx(false)?;
        let ep=self.outputs.get_mut(pipe).ok_or_else(||error("missing bulk OUT pipe"))?;
        let zlp=b.len().is_multiple_of(ep.max_packet_size());
        // Firmware download and H2C ordering depend on synchronous completion.
        if pipe!=H2C_PIPE {
            check_tx_space(ep.pending(), zlp)?;
            ep.submit(Buffer::from(b));
            if zlp {ep.submit(Buffer::new(0));}
            return Ok(())
        }
        for packet in std::iter::once(b).chain(zlp.then(Vec::new)){
            let len = packet.len();
            let c=ep.transfer_blocking(Buffer::from(packet),Duration::from_secs(2));
            c.status.map_err(|e|error(format!("bulk OUT endpoint {:#04x} ({len} bytes): {e}",ep.endpoint_address())))?;
            if c.actual_len!=len{return Err(error("short bulk OUT"))}
        }
        Ok(())
    }
    fn flush_tx(&mut self)->Result<()> {self.reap_tx(true)}
    fn receive(&mut self)->Result<Option<&[u8]>> {
        self.reap_tx(false)?;
        let Some(c)=self.input.wait_next_complete(Duration::ZERO) else{return Ok(None)};
        if c.status == Err(nusb::transfer::TransferError::Disconnected) {
            return Err(radio_phy::PhyError::NotReady);
        }
        // Keep a read posted while the caller parses this completion in place.
        self.rx_buffer.clear();
        self.input.submit(std::mem::replace(&mut self.rx_buffer, c.buffer));
        c.status.map_err(error)?;
        Ok(Some(&self.rx_buffer[..c.actual_len]))
    }
    fn reset_rx(&mut self)->Result<()>{
        self.input.cancel_all();
        drain_cancelled(&mut self.input, Instant::now() + Duration::from_secs(1), |b| self.rx_pool.push(b))
    }

    fn start_rx(&mut self)->Result<()> {
        while self.input.pending() < RX_QUEUE_DEPTH {
            let mut buffer = self.rx_pool.pop().unwrap_or_else(|| Buffer::new(RX_BUFFER_SIZE));
            buffer.clear();
            self.input.submit(buffer);
        }
        Ok(())
    }

    fn shutdown_bulk(&mut self) {
        let deadline = Instant::now() + Duration::from_secs(1);
        self.input.cancel_all();
        for ep in &mut self.outputs { ep.cancel_all(); }
        let _ = drain_cancelled(&mut self.input, deadline, |_| {});
        for ep in &mut self.outputs { let _ = drain_cancelled(ep, deadline, |_| {}); }
    }
}

#[test]
fn full_tx_queue_returns_busy_before_either_usb_submission() {
    use radio_phy::PhyError;
    assert!(check_tx_space(30, true).is_ok());
    assert!(check_tx_space(31, false).is_ok());
    assert!(matches!(check_tx_space(31, true), Err(PhyError::Busy)));
    assert!(matches!(check_tx_space(32, false), Err(PhyError::Busy)));
    assert!(matches!(check_tx_space(32, true), Err(PhyError::Busy)));
}
