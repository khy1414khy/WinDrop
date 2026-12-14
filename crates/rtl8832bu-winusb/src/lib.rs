//! WinDrop userspace radio backend for RTL8832BU / RTL8852BU.
pub mod firmware;
mod ba;
mod calibration;
mod iqk;
mod txpower;
mod tssi;
mod mac;
mod phy;
mod power;
mod regs;
mod usb;
mod wire;
pub use usb::{RTL8832BU_USB_IDS,UsbSupportAbility};

/// Report the same WLAN alternate setting that the WinUSB transport will claim.
pub fn wlan_alt_setting(config: nusb::descriptors::ConfigurationDescriptor<'_>, interface: u8) -> Result<u8> {
    usb::select(config, Some(interface)).map(|pipes| pipes.alt)
}
pub use wire::Rate;
pub use radio_phy::{ChannelWidth,PhyError,RadioCapabilities,RadioPhy,RxFrame,TxRate};
use nusb::MaybeFuture;
use std::{collections::VecDeque,time::Instant};
use usb::{Io,Usb};
use phy::Channel;

// WinUSB can deliver a matching PPDU report more than 100 ms after the MPDU.
const PPDU_REPORT_TIMEOUT_US:u64=200_000;

pub type Result<T>=std::result::Result<T,PhyError>;
fn error(e:impl std::fmt::Display)->PhyError{PhyError::Transport(e.to_string())}

pub struct Rtl8832buPhy{
    ba_initialized: bool,
    ba: [Option<ba::Session>; 2], // RTL8852B static BA CAM entries
    /// Hardware RX BA opt-in (`WINDROP_RTL8832_HW_BA`), read once when the radio opens.
    hw_ba: bool,
    tuning_valid: bool,
    rx_rssi: bool,
    tssi:tssi::Tssi,
    io:Box<dyn Io>, channel:Option<Channel>, clock:Instant, seq:u8,
    pending:VecDeque<(wire::Ppdu,RxFrame)>, ready:VecDeque<RxFrame>, powered:bool, mac:[u8;6],
}
impl Rtl8832buPhy{
    pub fn open()->Result<Self>{
        let info=nusb::list_devices().wait().map_err(error)?.find(|d|RTL8832BU_USB_IDS.contains(&(d.vendor_id(),d.product_id()))).ok_or(PhyError::NotReady)?;
        Self::open_info(info,None)
    }
    pub fn open_ids(vid:u16,pid:u16)->Result<Self>{Self::open_device_interface(vid,pid,None)}
    pub fn open_device_interface(vid:u16,pid:u16,interface:Option<u8>)->Result<Self>{
        if !RTL8832BU_USB_IDS.contains(&(vid,pid)){return Err(error("unsupported RTL8832BU USB ID"))}
        let info=nusb::list_devices().wait().map_err(error)?.find(|d|(d.vendor_id(),d.product_id())==(vid,pid)).ok_or(PhyError::NotReady)?;
        Self::open_info(info,interface)
    }
    pub fn open_info(info:nusb::DeviceInfo,interface:Option<u8>)->Result<Self>{
        let (io,speed)=Usb::open(info,interface)?;
        Self::initialize(Box::new(io),speed,firmware::CURRENT)
    }
    fn initialize(io:Box<dyn Io>,speed:u8,blob:&[u8])->Result<Self>{
        let mut radio=Self{ba_initialized:false,ba:[None;2],hw_ba:std::env::var_os("WINDROP_RTL8832_HW_BA").is_some(),io,tssi:tssi::Tssi::default(),channel:None,clock:Instant::now(),seq:0,pending:VecDeque::new(),ready:VecDeque::new(),powered:false,mac:[0;6],rx_rssi:true,tuning_valid:false};
        let io=radio.io.as_mut();
        let sys=io.read(regs::R_AX_SYS_CFG1,4)?;
        if matches!(sys,0|u32::MAX|0xdeadbeef){return Err(PhyError::NotReady)}
        let cut=((sys>>12)&15) as u8;
        let fw=firmware::Firmware::parse(blob,cut)?;
        radio.powered=true;
        power::on(io)?;
        let mac::Board{rfe,xtal_k,addr,trims,tssi}=mac::board(io)?;
        #[cfg(test)]
        println!("RTL8852B cut={cut} efuse RFE={rfe} PA bias trims={:02x?}", trims.pa_bias);
        radio.tssi=tssi;
        if rfe==5{io.write(regs::R_AX_SPS_ANA_ON_CTRL2,2,0x4a82)?;}
        mac::boot(io,&fw)?;
        phy::enable(io)?;
        mac::monitor(io,speed)?;
        phy::initialize_tables(io,rfe,cut,&mut radio.seq)?;
        // Apply the board's oscillator trim before calibrating on the first channel.
        if xtal_k != 0xff {
            let cap = u32::from(xtal_k & 0x7f);
            for addr in [regs::XTAL_SI_XTAL_SC_XO, regs::XTAL_SI_XTAL_SC_XI] {
                power::xtal(io, addr, cap, 0xff)?;
            }
        }
        txpower::initialize(io,trims)?;
        mac::init_coex(io, rfe)?;
        mac::init_role(io,&mut radio.seq)?;
        radio.set_mac_addr(addr)?;
        mac::tx_paths(radio.io.as_mut(),radio.seq)?;
        radio.seq=radio.seq.wrapping_add(1);
        radio.set_channel(6)?;
        radio.health_check()?;
        Ok(radio)
    }
    /// Open a selected adapter with an explicitly chosen firmware bundle.
    pub fn open_info_with_firmware(info:nusb::DeviceInfo,interface:Option<u8>,blob:&[u8])->Result<Self>{
        let (io,speed)=Usb::open(info,interface)?;
        Self::initialize(Box::new(io),speed,blob)
    }
    pub fn mac_addr(&self) -> [u8; 6] { self.mac }
    /// Diagnostic: which USB generations the adapter is configured to support
    /// (`get_usb_support_ability_8852b()`). Read-only; it never starts a USB2/USB3 switch.
    pub fn usb_support_ability(&mut self)->Result<UsbSupportAbility>{
        usb::usb_support_ability(self.io.as_mut())
    }
    pub fn tx_rate(&mut self,frame:&[u8],rate:Rate)->Result<()>{
        let ch=self.channel.filter(|_| self.tuning_valid).ok_or(PhyError::NotReady)?;
        if matches!(rate, Rate::Cck1M) && ch.primary > 14 {
            return Err(error("CCK requires a 2.4 GHz channel"));
        }
        let (pipe,packet)=wire::tx(frame,rate,ch)?;
        self.io.send(pipe,packet)
    }
    fn flush_pending(&mut self){self.ready.extend(self.pending.drain(..).map(|(_,f)|f));}
    fn drain_tx(&mut self) -> Result<()> {
        self.io.flush_tx()?;
        if self.channel.is_some() {
            // WinUSB completion can precede on-air retries with the old channel and MAC.
            // rtw89_mac_flush_txq allows 200 ms for the hardware queues.
            self.io.poll(regs::R_AX_DLE_EMPTY0, regs::B_AX_B0_TX_EMPTY, regs::B_AX_B0_TX_EMPTY, 200)?;
            self.io.poll(regs::R_AX_PTCL_TX_CTN_SEL, regs::B_AX_PTCL_TX_ON_STAT, 0, 100)?;
        }
        Ok(())
    }
}
impl RadioPhy for Rtl8832buPhy {
    fn outbound_tcp_segment_limit(&self) -> Option<usize> {
        // Limit unacknowledged upload bytes to one NetStack burst. A completed
        // USB transfer can still be waiting in the MAC when the peer leaves.
        Some(16)
    }

    fn capabilities(&self)->RadioCapabilities{
        RadioCapabilities { supports_5ghz: true, max_width: ChannelWidth::Bw80, supports_hw_ba: self.hw_ba, max_tx_rate: None }
    }
    fn mac_addr(&self) -> [u8; 6] { self.mac }
    fn start_rx_ba(&mut self, peer: [u8;6], tid: u8, ssn: u16, window: u16, _amsdu: bool) -> Result<()> {
        // Never install an agreement the pipeline was told this radio cannot serve.
        if !self.hw_ba {
            return Err(PhyError::Unsupported);
        }
        self.start_ba(peer, tid, ssn, window)
    }
    fn stop_rx_ba(&mut self, peer: [u8;6], tid: u8) -> Result<()> {
        if let Some(slot) = self.ba.iter().position(|s| s.is_some_and(|s| s.peer == peer && s.tid == tid)) {
            self.release_ba(slot)?;
        }
        Ok(())
    }
    fn health_check(&mut self)->Result<()>{
        self.channel.filter(|_| self.tuning_valid).ok_or(PhyError::NotReady)?;
        mac::health(self.io.as_mut())
    }
    fn set_mac_addr(&mut self,mac:[u8;6])->Result<()>{
        if mac != self.mac && self.ba.iter().any(Option::is_some) {
            return Err(error("stop RX BA before changing the local MAC address"));
        }
        self.drain_tx()?;
        mac::address(self.io.as_mut(),self.seq,mac)?;
        self.mac=mac;
        self.seq=self.seq.wrapping_add(1);Ok(())
    }
    fn tx(&mut self,frame:&[u8],rate:TxRate)->Result<()>{self.tx_rate(frame,Rate::Standard(rate))}
    fn set_rx_rssi(&mut self, enabled: bool) -> Result<()> {
        if self.rx_rssi != enabled {
            self.io.field(regs::R_AX_PPDU_STAT, regs::B_AX_PPDU_STAT_RPT_EN, u32::from(enabled))?;
            self.rx_rssi = enabled;
            self.flush_pending();
        }
        Ok(())
    }
    fn set_channel(&mut self,primary:u8)->Result<()>{self.set_channel_width(primary,ChannelWidth::Bw20)}
    fn set_channel_width(&mut self,primary:u8,width:ChannelWidth)->Result<()>{
        let next=Channel::new(primary,width)?;
        if self.tuning_valid && self.channel.is_some_and(|ch|ch.primary==primary && ch.width==width){return Ok(())}
        let first = !self.tuning_valid;
        self.tuning_valid = false;
        self.drain_tx()?;
        self.flush_pending();
        self.io.reset_rx()?;
        phy::tune(self.io.as_mut(),next,&self.tssi,first,self.rx_rssi)?;
        self.io.start_rx()?;
        self.channel=Some(next);
        self.tuning_valid = true;
        Ok(())
    }
    fn rx(&mut self)->Result<Option<RxFrame>>{
        let channel=self.channel.filter(|_| self.tuning_valid).ok_or(PhyError::NotReady)?.primary;
        if let Some(f)=self.ready.pop_front(){return Ok(Some(f))}
        for _ in 0..usb::RX_QUEUE_DEPTH {
            let now=self.clock.elapsed().as_micros() as u64;
            let Some(b)=self.io.receive()? else{
                if self.pending.front().is_some_and(|(_,f)|now.saturating_sub(f.host_us)>=PPDU_REPORT_TIMEOUT_US){self.flush_pending();}
                break
            };
            match wire::rx(b,channel,now)?{
                wire::Rx::Frame(_,frame) if !self.rx_rssi => return Ok(Some(frame)),
                wire::Rx::Frame(id,frame)=>{
                    if self.pending.front().is_some_and(|(k,_)|*k!=id) || self.pending.len()>=64{self.flush_pending();}
                    self.pending.push_back((id,frame));
                }
                wire::Rx::Report(id,rssi)=>{
                    if self.pending.front().is_some_and(|(k,_)|*k==id){
                        for (_,f) in &mut self.pending{f.rssi_dbm=rssi;}
                        self.flush_pending();
                    }
                }
                wire::Rx::Other=>{}
            }
            if !self.ready.is_empty(){break}
        }
        Ok(self.ready.pop_front())
    }
}
impl Drop for Rtl8832buPhy{
    fn drop(&mut self){
        for slot in 0..self.ba.len() { let _ = self.release_ba(slot); }
        self.io.shutdown_bulk();
        if self.powered { let _ = power::off(self.io.as_mut()); }
    }
}

#[cfg(test)]
mod tests;
