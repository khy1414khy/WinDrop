use crate::{
    Chip, DriverError, Result,
    channel::{self, Tuning},
    efuse::{self, Board},
    firmware,
    io::{RegIo, Transport},
    mac, packets, tables,
    usb::UsbTransport,
};
use radio_phy::{ChannelWidth, PhyError, RadioCapabilities, RadioPhy, RxFrame, TxRate};
use std::{
    collections::VecDeque,
    hash::{BuildHasher, RandomState},
    time::Instant,
};

pub struct PhyConfig {
    pub channel: u8,
    pub width: ChannelWidth,
    pub mac_addr: Option<[u8; 6]>,
    /// Optional chip-specific legacy 8051 image. Defaults to linux-firmware.
    pub firmware: Option<Vec<u8>>,
}
impl Default for PhyConfig {
    fn default() -> Self {
        Self {
            channel: 149,
            width: ChannelWidth::Bw20,
            mac_addr: None,
            firmware: None,
        }
    }
}
pub struct Rtl8812auPhy<T: Transport = UsbTransport> {
    io: T,
    board: Board,
    tuned: Option<Tuning>,
    mac: [u8; 6],
    rx_rssi: bool,
    rx: VecDeque<RxFrame>,
    epoch: Instant,
    thermal: Thermal,
}
/// Thermal meter state for `diag_summary`: rtw88 `pwr_track` triggers RF 0x42 and reads it on the next pass.
#[derive(Debug, Default, Clone, Copy)]
struct Thermal {
    armed: bool,
    first: Option<u8>,
}
impl Rtl8812auPhy {
    pub fn open(cfg: PhyConfig) -> Result<Self> {
        let io = UsbTransport::open()?;
        let chip = io.chip;
        Self::with_transport(io, chip, cfg)
    }
    pub fn open_info(info: nusb::DeviceInfo, interface: Option<u8>, cfg: PhyConfig) -> Result<Self> {
        let io = UsbTransport::open_info(info, interface)?;
        let chip = io.chip;
        Self::with_transport(io, chip, cfg)
    }
    pub fn open_device_interface(
        vid: u16,
        pid: u16,
        interface: Option<u8>,
        cfg: PhyConfig,
    ) -> Result<Self> {
        let io = UsbTransport::open_ids_interface(vid, pid, interface)?;
        let chip = io.chip;
        Self::with_transport(io, chip, cfg)
    }
}
fn valid_mac(mac: [u8; 6]) -> bool {
    mac != [0; 6] && mac[0] & 1 == 0
}
fn fallback_mac() -> [u8; 6] {
    let bytes = RandomState::new().hash_one(0u8).to_le_bytes();
    let mut mac: [u8; 6] = bytes[..6].try_into().unwrap();
    mac[0] = (mac[0] & !1) | 2;
    mac
}
impl<T: Transport> Rtl8812auPhy<T> {
    pub fn with_transport(mut io: T, chip: Chip, cfg: PhyConfig) -> Result<Self> {
        let tuning = Tuning::new(cfg.channel, cfg.width)?;
        let fw = firmware::payload(chip, cfg.firmware.as_deref().unwrap_or(chip.firmware()))?;
        if cfg.mac_addr.is_some_and(|addr| !valid_mac(addr)) {
            return Err(DriverError::Unsupported("invalid local MAC".into()));
        }
        mac::queues(io.bulk_out_count())?;
        let sys = io.read32(crate::regs::REG_SYS_CFG1)?;
        if sys == u32::MAX {
            return Err(DriverError::Disconnected);
        }
        let init = (|| {
            mac::start(&mut io, chip, fw)?;
            let b = efuse::read(&mut io, chip, ((sys >> 12) & 15) as u8)?;
            if !b.vht && cfg.width == ChannelWidth::Bw80 {
                return Err(DriverError::InvalidChannel(cfg.channel, cfg.width));
            }
            tables::mac(&mut io, &b)?;
            mac::configure(&mut io, chip)?;
            tables::bb_rf(&mut io, &b)?;
            let mac = cfg.mac_addr.unwrap_or_else(|| {
                if valid_mac(b.mac) {
                    b.mac
                } else {
                    fallback_mac()
                }
            });
            io.write_block(0x610, &mac)?;
            // AWDL IBSS address used by the other WinDrop radios for hardware ACK.
            io.write_block(0x618,&[0x00,0x25,0x00,0xff,0x94,0x73])?;
            channel::tune(&mut io, &b, tuning)?;
            match chip {
                Chip::Rtl8812au => crate::iqk::calibrate(&mut io, &b, tuning)?,
                Chip::Rtl8821au => firmware::calibrate_8821a(&mut io, &b, tuning)?,
            }
            Ok((b, mac))
        })();
        let (board, mac) = match init {
            Ok(pair) => pair,
            Err(error) => {
                io.shutdown_bulk();
                let _ = mac::stop(&mut io, chip);
                return Err(error);
            }
        };
        Ok(Self {
            io,
            board,
            mac,
            tuned: Some(tuning),
            epoch: Instant::now(),
            rx_rssi: true,
            rx: VecDeque::new(),
            thermal: Thermal::default(),
        })
    }
    pub fn chip(&self) -> Chip {
        self.board.chip
    }
    pub fn rf_paths(&self) -> u8 {
        self.board.paths
    }
    pub fn mac_addr(&self) -> [u8; 6] {
        self.mac
    }
}
// rtw88 v6.19 rtw8812a.c `prioq_addrs_8812a` (reserved, available) page counters, 8-bit each.
const PQ_HI: (u16, u16) = (crate::regs::REG_RQPN, crate::regs::REG_FIFOPAGE_CTRL_2);
const PQ_LO: (u16, u16) = (crate::regs::REG_RQPN + 1, crate::regs::REG_FIFOPAGE_CTRL_2 + 1);
const PQ_NP: (u16, u16) = (crate::regs::REG_RQPN_NPQ, crate::regs::REG_RQPN_NPQ + 1);
const PQ_EX: (u16, u16) = (crate::regs::REG_RQPN_NPQ + 2, crate::regs::REG_RQPN_NPQ + 3);
/// rtw88 reg.h `RF_T_METER`; rtw88xxa_phy_pwrtrack reads bits 15:10 and triggers with bits 17:16 = 3.
const RF_T_METER: u8 = 0x42;

fn fmt_pending(pending: &[Option<usize>]) -> String {
    let items: Vec<String> = pending
        .iter()
        .map(|p| p.map_or_else(|| "-".into(), |n| n.to_string()))
        .collect();
    format!("[{}]", items.join(","))
}

/// Register part of `diag_summary`. Control reads only; stops at the first failed read.
fn diag_registers(io: &mut impl RegIo, b: &Board, thermal: &mut Thermal) -> Result<String> {
    use crate::regs::*;
    use std::fmt::Write as _;
    let mut rqpn = [0u8; 4];
    let mut fifo = [0u8; 4];
    let mut npq = [0u8; 4];
    io.read_block(REG_RQPN, &mut rqpn)?;
    io.read_block(REG_FIFOPAGE_CTRL_2, &mut fifo)?;
    io.read_block(REG_RQPN_NPQ, &mut npq)?;
    let page = |(rsvd, avail): (u16, u16)| {
        let byte = |addr: u16| match addr & !3 {
            REG_RQPN => rqpn[usize::from(addr & 3)],
            REG_FIFOPAGE_CTRL_2 => fifo[usize::from(addr & 3)],
            _ => npq[usize::from(addr & 3)],
        };
        format!("{}/{}", byte(avail), byte(rsvd))
    };
    let mut s = format!(
        "pg_free(avail/rsvd) hi={} lo={} np={} ex={} fifo204=0x{:08x} txpkt_empty=0x{:04x}",
        page(PQ_HI),
        page(PQ_LO),
        page(PQ_NP),
        page(PQ_EX),
        u32::from_le_bytes(fifo),
        io.read16(REG_TXPKT_EMPTY)?,
    );
    for path in 0..b.paths.min(2) {
        let (name, igi_reg) = if path == 0 { ('a', REG_RXIGI_A) } else { ('b', REG_RXIGI_B) };
        let txagc = io.read32(REG_TXAGC_OFDM_A + u16::from(path) * 0x200)?;
        let igi = io.read8(igi_reg)? & 0x7f;
        let _ = write!(s, " txagc_ofdm_{name}=0x{txagc:08x} igi_{name}=0x{igi:02x}");
    }
    // Same read-then-trigger cadence as rtw88 pwr_track; the first call only arms the meter.
    let rf = channel::read_rf(io, b, 0, RF_T_METER)?;
    if thermal.armed {
        let now = ((rf >> 10) & 0x3f) as u8;
        let first = *thermal.first.get_or_insert(now);
        let _ = write!(s, " therm={now}({:+})", i16::from(now) - i16::from(first));
    } else {
        s.push_str(" therm=arming");
    }
    crate::iqk::write_rf(io, 0, RF_T_METER, (rf & !0x30000) | 0x30000)?;
    thermal.armed = true;
    Ok(s)
}

impl<T: Transport> Drop for Rtl8812auPhy<T> {
    fn drop(&mut self) {
        self.io.shutdown_bulk();
        let _ = mac::stop(&mut self.io, self.board.chip);
    }
}
impl<T: Transport> RadioPhy for Rtl8812auPhy<T> {
    fn outbound_tcp_segment_limit(&self) -> Option<usize> {
        // Bound unacknowledged TCP data even after USB hands it to the chip.
        (self.board.chip == Chip::Rtl8812au).then_some(32)
    }

    fn mac_addr(&self) -> [u8; 6] {
        self.mac
    }
    fn capabilities(&self) -> RadioCapabilities {
        RadioCapabilities {
            supports_5ghz: true,
            max_width: if self.board.vht {
                ChannelWidth::Bw80
            } else {
                ChannelWidth::Bw40
            },
            max_tx_rate: (self.board.chip == Chip::Rtl8812au).then_some(TxRate::Ofdm24M),
            supports_hw_ba: false,
        }
    }
    fn health_check(&mut self) -> std::result::Result<(), PhyError> {
        let fw = self.io.read8(firmware::MCUFW)?;
        let cr = self.io.read16(crate::regs::REG_CR)?;
        if self.tuned.is_none()
            || fw == 0xff
            || cr == 0xffff
            || fw & firmware::READY != firmware::READY
            || cr & 0xff != 0xff
        {
            return Err(PhyError::NotReady);
        }
        Ok(())
    }
    fn diag_summary(&mut self) -> Option<String> {
        let regs = diag_registers(&mut self.io, &self.board, &mut self.thermal)
            .unwrap_or_else(|e| format!("read_err=({e})"));
        Some(format!(
            "rtl88xxau usb={:?} out_pend={} {regs}",
            self.io.usb_speed(),
            fmt_pending(&self.io.bulk_out_pending()),
        ))
    }
    fn tx(&mut self, frame: &[u8], rate: TxRate) -> std::result::Result<(), PhyError> {
        let t = self.tuned.ok_or(PhyError::NotReady)?;
        let (q, p) = packets::tx(
            frame, rate, t, self.board.paths, self.board.chip, self.io.usb_speed(),
        )?;
        Ok(self.io.submit_tx_owned(q, p)?)
    }
    fn set_rx_rssi(&mut self, enabled: bool) -> std::result::Result<(), PhyError> {
        self.rx_rssi = enabled;
        Ok(())
    }

    fn rx(&mut self) -> std::result::Result<Option<RxFrame>, PhyError> {
        let channel = self.tuned.ok_or(PhyError::NotReady)?.primary;
        if let Some(f) = self.rx.pop_front() {
            return Ok(Some(f));
        }
        for _ in 0..crate::usb::RX_QUEUE_DEPTH {
            if self.io.poll_rx_with(|buf| {
                packets::receive(buf, &self.board, self.rx_rssi, channel, self.epoch.elapsed().as_micros() as u64, &mut self.rx);
            })?.is_none() {
                break;
            }
            if let Some(f) = self.rx.pop_front() {
                return Ok(Some(f));
            }
        }
        Ok(None)
    }
    fn set_channel(&mut self, ch: u8) -> std::result::Result<(), PhyError> {
        self.set_channel_width(ch, ChannelWidth::Bw20)
    }
    fn set_channel_width(
        &mut self,
        ch: u8,
        width: ChannelWidth,
    ) -> std::result::Result<(), PhyError> {
        if self
            .tuned
            .is_some_and(|old| old.primary == ch && old.width == width)
        {
            return Ok(());
        }
        self.tuned = None;
        let t = Tuning::new(ch, width)?;
        if !self.board.vht && width == ChannelWidth::Bw80 {
            return Err(PhyError::InvalidChannel(ch, width));
        }
        self.io.prepare_retune()?;
        channel::tune(&mut self.io, &self.board, t)?;
        self.tuned = Some(t);
        Ok(())
    }
    fn set_mac_addr(&mut self, addr: [u8; 6]) -> std::result::Result<(), PhyError> {
        if !valid_mac(addr) {
            return Err(DriverError::Unsupported("invalid local MAC".into()).into());
        }
        self.io.write_block(0x610, &addr)?;
        self.mac = addr;
        Ok(())
    }
}

#[cfg(test)]
mod tests;
