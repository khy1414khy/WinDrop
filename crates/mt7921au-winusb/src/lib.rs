//! Userspace WinUSB radio for MT7921AU (MT7961). Firmware is embedded from assets/firmware.
//! Wire layouts and bring-up follow Linux v6.14 drivers/net/wireless/mediatek/mt76.
mod ba;
mod firmware;
mod mcu;
mod regs;
#[cfg(test)]
mod tests;
mod usb;
#[cfg(windows)]
mod windows;
mod wire;

use mcu::{Bus, Cmd};
use radio_phy::{ChannelWidth, PhyError, RadioCapabilities, RadioPhy, RxFrame, TxRate};
use std::fmt::Display;
pub use usb::MT7921AU_USB_IDS;
use usb::{Io, Out};

pub type Result<T> = std::result::Result<T, PhyError>;
fn error(message: impl Display) -> PhyError {
    PhyError::Transport(message.to_string())
}
fn word(b: &[u8], at: usize) -> u32 {
    u32::from_le_bytes(b[at..at + 4].try_into().unwrap())
}
fn put(b: &mut [u8], at: usize, v: u32) {
    b[at..at + 4].copy_from_slice(&v.to_le_bytes());
}

pub struct Mt7921auPhy {
    bus: Bus,
    mac: [u8; 6],
    width: ChannelWidth,
    channel: u8,
    ready: bool,
    /// Unicast peers with hardware RX block-ack sessions, by WCID.
    peers: ba::PeerTable,
    /// Hardware RX BA opt-in (`WINDROP_MT7921_HW_BA`), read once when the radio opens.
    hw_ba: bool,
}

impl Mt7921auPhy {
    pub fn open() -> Result<Self> {
        use nusb::MaybeFuture;
        let info = nusb::list_devices()
            .wait()
            .map_err(error)?
            .find(|d| MT7921AU_USB_IDS.contains(&(d.vendor_id(), d.product_id())))
            .ok_or(PhyError::NotReady)?;
        Self::open_info(info, None)
    }

    pub fn open_device_interface(vid: u16, pid: u16, preferred: Option<u8>) -> Result<Self> {
        use nusb::MaybeFuture;
        if !MT7921AU_USB_IDS.contains(&(vid, pid)) {
            return Err(error(format!("unsupported USB ID {vid:04X}:{pid:04X}")));
        }
        let info = nusb::list_devices()
            .wait()
            .map_err(error)?
            .find(|d| (d.vendor_id(), d.product_id()) == (vid, pid))
            .ok_or(PhyError::NotReady)?;
        Self::open_info(info, preferred)
    }

    pub fn open_info(info: nusb::DeviceInfo, preferred: Option<u8>) -> Result<Self> {
        if !MT7921AU_USB_IDS.contains(&(info.vendor_id(), info.product_id())) {
            return Err(error("unsupported USB device"));
        }
        #[cfg(windows)]
        let io = windows::WinUsb::open(info, preferred).map(|io| Box::new(io) as Box<dyn Io>);
        #[cfg(not(windows))]
        let io = {
            let _ = preferred;
            Err(error("MT7921AU WinUSB requires Windows"))
        };
        Self::initialize(io?)
    }

    fn initialize(io: Box<dyn Io>) -> Result<Self> {
        let mut bus = Bus::new(io);
        let mac = bus.boot()?;
        let mut phy = Self {
            bus,
            mac,
            width: ChannelWidth::Bw20,
            channel: 0,
            ready: true,
            peers: ba::PeerTable::default(),
            hw_ba: std::env::var_os("WINDROP_MT7921_HW_BA").is_some(),
        };
        phy.set_mac_addr(mac)?;
        phy.bus
            .command(Cmd::Uni(0x24), &[0, 0, 0, 0, 0, 0, 8, 0, 1, 0, 0, 0])?;
        regs::monitor_mac(&mut *phy.bus.io)?;
        let mut filter = [0; 68];
        filter[4] = 1;
        put(&mut filter, 8, 0x8000_0060);
        phy.bus.notify(Cmd::Ce(0x0a), &filter)?;
        phy.set_channel(6)?;
        Ok(phy)
    }

    pub fn channel(&self) -> u8 {
        self.channel
    }
    pub fn width(&self) -> ChannelWidth {
        self.width
    }
    pub fn mac_addr(&self) -> [u8; 6] {
        self.mac
    }

    fn ensure_ready(&self) -> Result<()> {
        if self.ready {
            Ok(())
        } else {
            Err(PhyError::NotReady)
        }
    }

    fn tune(&mut self, ch: u8, width: ChannelWidth, center: u8) -> Result<()> {
        let bw = match width {
            ChannelWidth::Bw20 => 0,
            ChannelWidth::Bw40 => 1,
            ChannelWidth::Bw80 => 2,
        };
        let band = u8::from(ch > 14);
        let mut req = [0; 76];
        req[..5].copy_from_slice(&[ch, center, bw, self.bus.streams, self.bus.streams]);
        req[10] = band;
        self.bus.command(Cmd::Ext(0x08), &req)?;
        req[4] = (1 << self.bus.streams) - 1;
        self.bus.command(Cmd::Ext(0x4e), &req)?;
        let mut sniffer = [0; 20];
        sniffer[4] = 1;
        sniffer[6] = 16;
        sniffer[10] = band + 1;
        sniffer[11] = u8::from(width == ChannelWidth::Bw80);
        sniffer[12] = ch;
        sniffer[13] = match ch.cmp(&center) {
            std::cmp::Ordering::Less => 1,
            std::cmp::Ordering::Greater => 3,
            _ => 0,
        };
        sniffer[14] = center;
        sniffer[16] = 1;
        self.bus.command(Cmd::Uni(0x24), &sniffer)?;
        regs::timing(&mut *self.bus.io, ch)
    }
}

impl Drop for Mt7921auPhy {
    fn drop(&mut self) {
        // Best effort: stop the firmware from answering for peers nobody tracks any more.
        // A radio that is not ready gets reset by the transport instead.
        if self.ready {
            let _ = self.release_peers();
        }
    }
}

impl RadioPhy for Mt7921auPhy {
    fn capabilities(&self) -> RadioCapabilities {
        RadioCapabilities {
            supports_5ghz: true,
            max_width: ChannelWidth::Bw80,
            max_tx_rate: None,
            supports_hw_ba: self.hw_ba,
        }
    }

    fn mac_addr(&self) -> [u8; 6] {
        self.mac
    }

    fn start_rx_ba(&mut self, peer: [u8; 6], tid: u8, ssn: u16, window: u16, amsdu: bool) -> Result<()> {
        // Never install an agreement the pipeline was told this radio cannot serve.
        if !self.hw_ba {
            return Err(PhyError::Unsupported);
        }
        // A new agreement must never displace another peer that still expects hardware BA.
        if self.peers.len() == ba::MAX_PEERS && self.peers.wcid(peer).is_none() {
            return Err(error("no free RX BA peer WCID"));
        }
        self.start_rx_ba_session(peer, tid, ssn, window, amsdu)
    }

    fn stop_rx_ba(&mut self, peer: [u8; 6], tid: u8) -> Result<()> {
        self.stop_rx_ba_session(peer, tid)
    }

    fn health_check(&mut self) -> Result<()> {
        self.ensure_ready()?;
        if regs::read(&mut *self.bus.io, regs::CHIP)? & 0xffff != 0x7961
            || regs::read(&mut *self.bus.io, regs::CONN)? & 3 != 3
        {
            self.ready = false;
            return Err(PhyError::NotReady);
        }
        Ok(())
    }

    fn tx(&mut self, frame: &[u8], rate: TxRate) -> Result<()> {
        self.ensure_ready()?;
        let packet = wire::tx(frame, rate, self.width, self.bus.streams)?;
        self.bus.io.send(Out::Data, &packet)
    }
    fn rx(&mut self) -> Result<Option<RxFrame>> {
        self.ensure_ready()?;
        self.bus.poll_rx()
    }

    fn set_channel(&mut self, ch: u8) -> Result<()> {
        self.set_channel_width(ch, ChannelWidth::Bw20)
    }

    fn set_channel_width(&mut self, ch: u8, width: ChannelWidth) -> Result<()> {
        let center = wire::center(ch, width)?;
        self.ensure_ready()?;
        if (ch, width) == (self.channel, self.width) {
            return Ok(());
        }
        // A failed command may already have retuned the radio. Require a fresh
        // initialization before submitting frames with uncertain hardware state.
        self.ready = false;
        self.tune(ch, width, center)?;
        self.channel = ch;
        self.width = width;
        self.ready = true;
        Ok(())
    }

    fn set_mac_addr(&mut self, mac: [u8; 6]) -> Result<()> {
        if mac[0] & 1 != 0 || mac == [0; 6] {
            return Err(error("invalid unicast MAC address"));
        }
        self.ensure_ready()?;
        self.ready = false;
        // Block-ack agreements are bound to the old receiver address.
        self.release_peers()?;
        let mut dev = [0; 16];
        dev[6] = 12;
        dev[8] = 1;
        dev[10..].copy_from_slice(&mac);
        self.bus.command(Cmd::Uni(1), &dev)?;
        // UNI_BSS_INFO_BASIC for monitor VIF 0 with the reserved broadcast WCID.
        let mut bss = [0; 36];
        bss[6] = 32;
        bss[8] = 1;
        put(&mut bss, 12, 0x10002);
        bss[16] = 1;
        bss[24] = ba::BSS_WCID as u8;
        bss[30] = ba::BSS_WCID as u8;
        self.bus.command(Cmd::Uni(2), &bss)?;
        self.mac = mac;
        self.ready = true;
        Ok(())
    }
}
