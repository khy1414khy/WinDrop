//! MT7612U/MT7662U 초기화와 `RadioPhy` 어댑터 (Linux `mt76x2/usb_init.c` `mt76x2u_init_hardware`).

use std::hash::{BuildHasher, RandomState};
use std::path::PathBuf;
use std::sync::OnceLock;
use std::time::Instant;

use radio_phy::{ChannelWidth, PhyError, RadioCapabilities, RadioPhy, RxFrame, TxRate};

use crate::eeprom::{Eeprom, RxGain};
use crate::error::{DriverError, Result};
use crate::firmware::{self, FirmwareSet};
use crate::io::{Mt76Io, UsbIo};
use crate::mac;
use crate::mcu::{Mcu, Q_SELECT};
use crate::phy::{self, Calibration, Tuning};
use crate::regs::*;
use crate::rx::{RxPacket, parse_rx_buffer};
use crate::tx::build_tx_packet;
use crate::usb::{RX_QUEUE_DEPTH, UsbTransport};

pub const DEFAULT_CHANNEL: u8 = 6;
/// `is_mt76x2()`: `MT_ASIC_VERSION` 상위 16비트.
pub const SUPPORTED_CHIPS: [u16; 3] = [0x7612, 0x7662, 0x7602];
/// TSF 기준점을 다시 읽는 주기 (RXWI 에는 TSF 가 없다).
pub const TSF_RESYNC_US: u64 = 100_000;

#[derive(Debug, Clone, Default)]
pub enum FirmwareSource {
    /// 크레이트에 포함된 `mt7662_rom_patch.bin`과 `mt7662.bin`.
    #[default]
    Embedded,
    /// `WINDROP_FIRMWARE_DIR` 또는 실행 파일/현재 디렉터리 상위의 `assets/firmware`.
    Locate,
    Dir(PathBuf),
    Image(Box<FirmwareSet>),
}

impl FirmwareSource {
    pub fn load(self) -> Result<FirmwareSet> {
        match self {
            Self::Embedded => FirmwareSet::embedded(),
            Self::Locate => FirmwareSet::from_dir(FirmwareSet::locate()?),
            Self::Dir(dir) => FirmwareSet::from_dir(dir),
            Self::Image(set) => Ok(*set),
        }
    }
}

#[derive(Debug, Clone)]
pub struct PhyConfig {
    pub firmware: FirmwareSource,
    /// Primary 20 MHz channel.
    pub channel: u8,
    pub width: ChannelWidth,
    pub mac_addr: Option<[u8; 6]>,
    /// Select an exact (VID, PID) instead of the first supported USB device.
    pub usb_ids: Option<(u16, u16)>,
    /// Preferred interface (`MI_xx`) on composite devices.
    pub interface: Option<u8>,
    /// Run the full channel calibration on every retune.
    pub always_calibrate: bool,
}

impl Default for PhyConfig {
    fn default() -> Self {
        Self {
            firmware: FirmwareSource::Embedded,
            channel: DEFAULT_CHANNEL,
            width: ChannelWidth::Bw20,
            mac_addr: None,
            usb_ids: None,
            interface: None,
            always_calibrate: false,
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct RxStats {
    pub frames: u64,
    /// Frames with a CRC, ICV or MIC error.
    pub crc_errors: u64,
    pub malformed: u64,
}

fn host_us() -> u64 {
    static EPOCH: OnceLock<Instant> = OnceLock::new();
    EPOCH.get_or_init(Instant::now).elapsed().as_micros() as u64
}

fn fallback_mac() -> [u8; 6] {
    let r = RandomState::new().hash_one(0_u8).to_le_bytes();
    [(r[0] & !1) | 2, r[1], r[2], r[3], r[4], r[5]]
}

fn valid_unicast(mac: [u8; 6]) -> bool {
    mac[0] & 1 == 0 && mac != [0; 6]
}

pub struct Mt7612uPhy<I: UsbIo = UsbTransport> {
    io: I,
    mcu: Mcu,
    eeprom: Eeprom,
    cal: Calibration,
    chip: u16,
    rev: u16,
    chainmask: u16,
    channel: u8,
    width: ChannelWidth,
    tuning_valid: bool,
    gain: RxGain,
    mac: [u8; 6],
    /// (TSF low word, host µs) at the last TSF register read.
    tsf_anchor: Option<(u32, u64)>,
    stats: RxStats,
}

impl Mt7612uPhy<UsbTransport> {
    pub fn open(cfg: PhyConfig) -> Result<Self> {
        let io = match cfg.usb_ids {
            Some((vid, pid)) => UsbTransport::open_ids_interface(vid, pid, cfg.interface)?,
            None => UsbTransport::open()?,
        };
        Self::with_transport(io, cfg)
    }

    /// 지정한 VID:PID 동글을 열되 `interface`(복합 장치의 `MI_xx`)를 우선한다.
    pub fn open_device_interface(vid: u16, pid: u16, interface: Option<u8>, cfg: PhyConfig) -> Result<Self> {
        Self::with_transport(UsbTransport::open_ids_interface(vid, pid, interface)?, cfg)
    }

    pub fn open_info(info: nusb::DeviceInfo, interface: Option<u8>, cfg: PhyConfig) -> Result<Self> {
        Self::with_transport(UsbTransport::open_info(info, interface)?, cfg)
    }
}

impl<I: UsbIo> Mt7612uPhy<I> {
    /// `mt76x2u_init_hardware` + monitor 모드 시작 + 첫 채널 튜닝.
    pub fn with_transport(mut io: I, cfg: PhyConfig) -> Result<Self> {
        let tuning = Tuning::new(cfg.channel, cfg.width)?;
        if let Some(mac) = cfg.mac_addr.filter(|&m| !valid_unicast(m)) {
            return Err(DriverError::Unsupported(format!("MAC address {mac:02x?} is not unicast")));
        }
        let fw = cfg.firmware.load()?;
        let asic = io.rr(ASIC_VERSION)?;
        let (chip, rev) = ((asic >> 16) as u16, asic as u16);
        if !SUPPORTED_CHIPS.contains(&chip) {
            return Err(DriverError::Unsupported(format!("ASIC version {asic:08x} is not MT76x2")));
        }
        log::info!("MT76x2U ASIC revision {asic:08x}");

        mac::reset_wlan(&mut io)?;
        mac::power_on(&mut io)?;
        mac::wait_for_mac(&mut io)?;
        firmware::load_rom_patch(&mut io, &fw.rom_patch, chip, rev)?;
        firmware::load_firmware(&mut io, &fw.firmware, rev)?;
        let busy = WPDMA_GLO_CFG_TX_DMA_BUSY | WPDMA_GLO_CFG_RX_DMA_BUSY;
        if !io.poll(WPDMA_GLO_CFG, busy, 0, 100_000)? {
            return Err(DriverError::Timeout("WPDMA idle after firmware load".into()));
        }
        mac::wait_for_mac(&mut io)?;
        mac::init_dma(&mut io)?;

        let mut mcu = Mcu::default();
        mcu.function_select(&mut io, Q_SELECT, 1)?;
        mcu.set_radio_state(&mut io, true)?;
        let eeprom = Eeprom::read(&mut io)?;
        mac::mac_reset(&mut io, chip)?;
        mac::fixup_xtal(&mut io, &eeprom)?;
        let mac = cfg
            .mac_addr
            .or_else(|| eeprom.has_valid_mac().then(|| eeprom.mac_addr()))
            .unwrap_or_else(fallback_mac);
        mac::set_mac_addr(&mut io, mac)?;
        mac::wait_txrx_idle(&mut io)?;
        mac::reset_wcid_and_keys(&mut io)?;
        mac::init_tsf_timer(&mut io)?;
        io.rmw(US_CYC_CFG, US_CYC_CNT, 0x1e)?;
        io.wr(TXOP_CTRL_CFG, 0x583f)?;
        mcu.load_cr(&mut io, eeprom.nic_conf0(), eeprom.nic_conf1())?;
        let chainmask = eeprom.chainmask();
        mac::set_rxpath_txdac(&mut io, chainmask)?;
        mac::mac_stop(&mut io)?;
        mac::mac_start(&mut io, mac::MONITOR_RX_FILTER)?;

        let mut cal = Calibration::new(rev, chainmask, cfg.always_calibrate);
        let gain = phy::set_channel(&mut io, &mut mcu, &eeprom, &mut cal, &tuning)?;
        let mut phy = Self {
            io,
            mcu,
            eeprom,
            cal,
            chip,
            rev,
            chainmask,
            channel: cfg.channel,
            width: cfg.width,
            tuning_valid: true,
            gain,
            mac,
            tsf_anchor: None,
            stats: RxStats::default(),
        };
        phy.drain_stale_rx()?;
        Ok(phy)
    }

    /// Primary channel of the last successful tune.
    pub fn channel(&self) -> u8 {
        self.channel
    }

    /// Channel width of the last successful tune.
    pub fn width(&self) -> ChannelWidth {
        self.width
    }

    pub fn mac_addr(&self) -> [u8; 6] {
        self.mac
    }

    pub fn eeprom(&self) -> &Eeprom {
        &self.eeprom
    }

    /// (`MT_ASIC_VERSION` chip, revision).
    pub fn asic(&self) -> (u16, u16) {
        (self.chip, self.rev)
    }

    pub fn chainmask(&self) -> u16 {
        self.chainmask
    }

    pub fn rx_stats(&self) -> RxStats {
        self.stats
    }

    pub fn transport(&mut self) -> &mut I {
        &mut self.io
    }

    /// Completed USB reads can still hold traffic from before a retune. Discard at most one queue.
    fn drain_stale_rx(&mut self) -> Result<()> {
        for _ in 0..RX_QUEUE_DEPTH {
            if self.io.poll_rx_with(|_| ())?.is_none() {
                break;
            }
        }
        Ok(())
    }

    /// RXWI 에 TSF 가 없으므로 주기적으로 읽은 TSF 와 호스트 시계로 보간한다.
    fn tsf_at(&mut self, host: u64) -> Result<u32> {
        if let Some((tsf, at)) = self.tsf_anchor {
            let elapsed = host.saturating_sub(at);
            if elapsed < TSF_RESYNC_US {
                return Ok(tsf.wrapping_add(elapsed as u32));
            }
        }
        let tsf = self.io.rr(TSF_TIMER_DW0)?;
        self.tsf_anchor = Some((tsf, host));
        Ok(tsf)
    }

    fn ingest(&mut self, packet: RxPacket) -> Result<Option<RxFrame>> {
        if packet.rxwi.crc_error() {
            self.stats.crc_errors += 1;
            return Ok(None);
        }
        if packet.payload.len() < 10 {
            self.stats.malformed += 1;
            return Ok(None);
        }
        let host = host_us();
        let tsf_us = self.tsf_at(host)?;
        self.stats.frames += 1;
        let rssi_dbm = self.gain.rssi_dbm(packet.rxwi.rssi_raw(), usize::from(self.chainmask & 0xf));
        Ok(Some(RxFrame {
            rssi_dbm,
            rx_rate: packet.rxwi.rate_code(),
            payload: packet.payload,
            tsf_us,
            host_us: host,
            channel: self.channel,
        }))
    }
}

impl<I: UsbIo> RadioPhy for Mt7612uPhy<I> {
    fn mac_addr(&self) -> [u8; 6] {
        self.mac
    }

    fn capabilities(&self) -> RadioCapabilities {
        // No WCID BA session is programmed (the WCID table is cleared at init), so the
        // MAC never answers BAR/A-MPDU with a BlockAck; BA stays in software.
        RadioCapabilities { supports_5ghz: true, max_width: ChannelWidth::Bw80, supports_hw_ba: false, max_tx_rate: None }
    }

    fn health_check(&mut self) -> std::result::Result<(), PhyError> {
        let mut probe = || -> Result<bool> {
            if self.io.rr(ASIC_VERSION)? >> 16 != u32::from(self.chip) {
                return Ok(false);
            }
            let before = self.io.rr(TSF_TIMER_DW0)?;
            self.io.delay_us(2_000);
            let after = self.io.rr(TSF_TIMER_DW0)?;
            // The low TSF word can wrap between samples.
            Ok((1..0x8000_0000).contains(&after.wrapping_sub(before)))
        };
        match probe() {
            Ok(true) => Ok(()),
            _ => Err(PhyError::NotReady),
        }
    }

    fn tx(&mut self, frame: &[u8], rate: TxRate) -> std::result::Result<(), PhyError> {
        if !self.tuning_valid {
            return Err(PhyError::NotReady);
        }
        if self.width == ChannelWidth::Bw20 && matches!(rate, TxRate::Mcs { width: ChannelWidth::Bw40, .. }) {
            return Err(DriverError::Unsupported("HT40 TX on a 20 MHz channel".into()).into());
        }
        let (ep, packet) = build_tx_packet(frame, rate, ((self.chainmask >> 8) & 0xf) as u8, self.rev)?;
        Ok(self.io.submit_tx_owned(ep, packet)?)
    }

    fn rx(&mut self) -> std::result::Result<Option<RxFrame>, PhyError> {
        if !self.tuning_valid {
            return Err(PhyError::NotReady);
        }
        for _ in 0..RX_QUEUE_DEPTH {
            let Some(packet) = self.io.poll_rx_with(parse_rx_buffer)? else { break };
            let packet = match packet {
                Ok(packet) => packet,
                Err(err) => {
                    self.stats.malformed += 1;
                    log::debug!("dropping malformed RX buffer: {err}");
                    continue;
                }
            };
            if let Some(frame) = self.ingest(packet)? {
                return Ok(Some(frame));
            }
        }
        Ok(None)
    }

    fn set_channel(&mut self, channel: u8) -> std::result::Result<(), PhyError> {
        self.set_channel_width(channel, ChannelWidth::Bw20)
    }

    fn set_channel_width(&mut self, channel: u8, width: ChannelWidth) -> std::result::Result<(), PhyError> {
        let tuning = Tuning::new(channel, width)?;
        if self.tuning_valid && (channel, width) == (self.channel, self.width) {
            return Ok(());
        }
        // A failed MCU command or register access can leave MAC, BB and RF out of sync.
        self.tuning_valid = false;
        self.gain = phy::set_channel(&mut self.io, &mut self.mcu, &self.eeprom, &mut self.cal, &tuning)?;
        self.drain_stale_rx()?;
        self.channel = channel;
        self.width = width;
        self.tuning_valid = true;
        Ok(())
    }

    fn set_mac_addr(&mut self, mac: [u8; 6]) -> std::result::Result<(), PhyError> {
        if !valid_unicast(mac) {
            return Err(DriverError::Unsupported(format!("MAC address {mac:02x?} is not unicast")).into());
        }
        mac::set_mac_addr(&mut self.io, mac)?;
        self.mac = mac;
        Ok(())
    }
}

impl<I: UsbIo> Drop for Mt7612uPhy<I> {
    /// Best effort `mt76x2u_stop_hw`: stop the MAC and switch the radio off.
    fn drop(&mut self) {
        if mac::mac_stop(&mut self.io).is_ok() {
            let _ = self.mcu.set_radio_state(&mut self.io, false);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::eeprom::tests::{TEST_MAC, load, test_eeprom};
    use crate::eeprom::{EE_MAC_ADDR, EE_NIC_CONF_0};
    use crate::io::TxEp;
    use crate::io::mock::MockUsb;
    use crate::mcu::{CMD_CALIBRATION_OP, CMD_LOAD_CR, CMD_POWER_SAVING_OP, CMD_SWITCH_CHANNEL_OP, RADIO_OFF};
    use crate::rx::tests::{beacon, rx_buffer};
    use crate::rx::{RXINFO_CRCERR, RXINFO_UNICAST};
    use crate::tx::TxWi;
    use crate::tx::tests::action_frame;
    use ChannelWidth::*;

    fn mock(asic: u32, ee: &[u8]) -> MockUsb {
        let mut io = MockUsb::new();
        io.put(ASIC_VERSION, asic);
        io.put(MAC_CSR0, asic);
        io.put(MCU_SEMAPHORE_03, 1);
        load(&mut io, ee);
        io
    }

    fn open_with(io: MockUsb, cfg: PhyConfig) -> Mt7612uPhy<MockUsb> {
        Mt7612uPhy::with_transport(io, cfg).unwrap()
    }

    fn open() -> Mt7612uPhy<MockUsb> {
        open_with(mock(0x7612_0044, &test_eeprom()), PhyConfig::default())
    }

    #[test]
    fn retune_preserves_vga_and_rx_skips_periodic_calibration() {
        let mut ee = test_eeprom();
        ee[crate::eeprom::EE_NIC_CONF_1 + 1] |= 0x20;
        let mut phy = open_with(mock(0x7612_0044, &ee), PhyConfig::default());
        let vga = bbp(BBP_AGC, 8);
        phy.io.put(vga, 0x1234_3a56);
        phy.set_channel_width(149, Bw80).unwrap();
        assert_eq!(phy.io.get(vga), 0x1234_3a56);
        let commands = phy.io.mcu_cmds();
        assert!(commands.iter().all(|(cmd, _, payload)| *cmd != CMD_CALIBRATION_OP || !matches!(payload[0], 9..=11)));
        // Cross the former one-second calibration interval before polling an empty RX queue.
        std::thread::sleep(std::time::Duration::from_millis(1010));
        assert!(phy.rx().unwrap().is_none());
        assert_eq!(phy.io.mcu_cmds(), commands);
        assert_eq!(phy.io.get(vga), 0x1234_3a56);
    }

    #[test]
    fn init_loads_firmware_and_starts_monitor_mode() {
        let mut phy = open();
        assert_eq!(
            phy.capabilities(),
            RadioCapabilities { supports_5ghz: true, max_width: Bw80, supports_hw_ba: false, max_tx_rate: None }
        );
        assert_eq!((phy.channel(), phy.width(), phy.mac_addr()), (DEFAULT_CHANNEL, Bw20, TEST_MAC));
        assert_eq!((phy.asic(), phy.chainmask()), ((0x7612, 0x0044), 0x0202));
        let io = phy.transport();
        let fw = FirmwareSet::embedded().unwrap();
        let max = firmware::FW_MAX_PAYLOAD - 8;
        let chunks = fw.rom_patch.payload().len().div_ceil(firmware::ROM_PATCH_MAX_PAYLOAD - 8)
            + fw.firmware.ilm().len().div_ceil(max)
            + fw.firmware.dlm().len().div_ceil(max);
        assert_eq!(io.cmds.len() - io.mcu_cmds().len(), chunks);
        assert_eq!(io.get(MCU_COM_REG0) & 3, 3);
        assert!(io.writes_to(MCU_SEMAPHORE_03).is_empty(), "MT7612 does not share the ROM semaphore");
        assert_eq!(io.get(RX_FILTR_CFG), mac::MONITOR_RX_FILTER);
        assert_eq!(io.get(MAC_SYS_CTRL), MAC_SYS_CTRL_ENABLE_TX | MAC_SYS_CTRL_ENABLE_RX);
        assert_eq!(io.get(MAC_ADDR_DW0), u32::from_le_bytes(TEST_MAC[..4].try_into().unwrap()));
        assert_eq!(io.get(US_CYC_CFG) & US_CYC_CNT, 0x1e);
        assert_ne!(io.get(BEACON_TIME_CFG) & BEACON_TIME_CFG_TIMER_EN, 0);
        assert_eq!(io.get(TX_BAND_CFG) & 7, TX_BAND_CFG_2G);
        assert_eq!(io.get(cfg(USB_U3DMA_CFG)) & USB_DMA_CFG_RX_BULK_AGG_EN, 0);
        let cmds = io.mcu_cmds();
        let ids: Vec<_> = cmds.iter().map(|c| c.0).collect();
        let load_cr = ids.iter().position(|&c| c == CMD_LOAD_CR).unwrap();
        let switch = ids.iter().position(|&c| c == CMD_SWITCH_CHANNEL_OP).unwrap();
        assert!(load_cr < switch);
        assert_eq!(cmds[switch].2[..3], [6, 0, 0]);
        assert!(ids.contains(&CMD_CALIBRATION_OP));
    }

    #[test]
    fn mt7662_takes_rom_semaphore_and_mac_fallbacks() {
        let mut ee = test_eeprom();
        ee[EE_MAC_ADDR] = 0x01; // multicast: invalid
        ee[EE_NIC_CONF_0] = 0x11;
        let mut phy = open_with(mock(0x7662_0044, &ee), PhyConfig::default());
        let mac = phy.mac_addr();
        assert!(valid_unicast(mac) && mac[0] & 2 != 0);
        assert_eq!(phy.chainmask(), 0x0101);
        assert_eq!(phy.transport().writes_to(MCU_SEMAPHORE_03), [1]);

        let cfg = PhyConfig { mac_addr: Some([2, 4, 6, 8, 10, 12]), channel: 36, width: Bw80, ..Default::default() };
        let mut phy = open_with(mock(0x7612_0044, &test_eeprom()), cfg);
        assert_eq!((phy.mac_addr(), phy.channel(), phy.width()), ([2, 4, 6, 8, 10, 12], 36, Bw80));
        assert_eq!(phy.transport().get(MAC_ADDR_DW0), 0x0806_0402);
        assert_eq!(phy.transport().get(TX_BAND_CFG) & 7, TX_BAND_CFG_5G);
    }

    #[test]
    fn init_rejects_unsupported_chips_channels_and_macs() {
        let err = Mt7612uPhy::with_transport(mock(0x7601_0044, &test_eeprom()), PhyConfig::default());
        assert!(matches!(err, Err(DriverError::Unsupported(_))));
        let cfg = PhyConfig { channel: 14, width: Bw40, ..Default::default() };
        let err = Mt7612uPhy::with_transport(mock(0x7612_0044, &test_eeprom()), cfg);
        assert!(matches!(err, Err(DriverError::InvalidChannel(14, Bw40))));
        let cfg = PhyConfig { mac_addr: Some([1, 2, 3, 4, 5, 6]), ..Default::default() };
        let err = Mt7612uPhy::with_transport(mock(0x7612_0044, &test_eeprom()), cfg);
        assert!(matches!(err, Err(DriverError::Unsupported(_))));
        let mut io = mock(0x7612_0044, &test_eeprom());
        io.ignore_ivb = true;
        assert!(matches!(Mt7612uPhy::with_transport(io, PhyConfig::default()), Err(DriverError::Timeout(_))));
        let cfg = PhyConfig { firmware: FirmwareSource::Dir("does/not/exist".into()), ..Default::default() };
        let err = Mt7612uPhy::with_transport(mock(0x7612_0044, &test_eeprom()), cfg);
        assert!(matches!(err, Err(DriverError::Firmware(_))));
    }

    #[test]
    fn tx_submits_txwi_packets_and_maps_errors() {
        let mut phy = open();
        let frame = action_frame(40);
        phy.tx(&frame, TxRate::Ofdm6M).unwrap();
        let (ep, packet) = phy.transport().tx.pop().unwrap();
        assert_eq!(ep, TxEp::AcVo);
        let w = TxWi::from_bytes(&packet[4..]).unwrap();
        assert_eq!((w.rate, w.len_ctl, w.txstream), (0x2000, 40, 0x13));
        assert_eq!(&packet[24..64], &frame[..]);

        let ht40 = TxRate::Mcs { mcs: 7, width: Bw40, short_gi: false };
        assert!(matches!(phy.tx(&frame, ht40), Err(PhyError::Transport(_))));
        assert!(matches!(phy.tx(&frame[..5], TxRate::Ofdm6M), Err(PhyError::InvalidFrame(5))));
        phy.transport().tx_full = true;
        assert!(matches!(phy.tx(&frame, TxRate::Ofdm6M), Err(PhyError::Busy)));
        phy.transport().tx_full = false;
        phy.set_channel_width(40, Bw40).unwrap();
        phy.tx(&frame, ht40).unwrap();
        let w = TxWi::from_bytes(&phy.transport().tx.pop().unwrap().1[4..]).unwrap();
        assert_eq!(w.rate, 0x4000 | 7 | (1 << 7));
    }

    #[test]
    fn rx_returns_frames_with_rssi_rate_tsf_and_counts_drops() {
        let mut phy = open();
        assert_eq!(phy.rx().unwrap(), None);
        let good = beacon(60);
        let io = phy.transport();
        io.put(TSF_TIMER_DW0, 5_000);
        io.rx.push_back(vec![0; 8]);
        io.rx.push_back(rx_buffer(&beacon(40), 0x2000, [-40, -40], RXINFO_CRCERR));
        io.rx.push_back(rx_buffer(&good, 0x4007, [-40, -30], RXINFO_UNICAST));
        io.rx.push_back(rx_buffer(&good, 0x2004, [-50, 0], 0));
        let first = phy.rx().unwrap().unwrap();
        assert_eq!(first.payload, good);
        assert_eq!(first.channel, DEFAULT_CHANNEL);
        assert_eq!(first.rx_rate, Some(0x0c + 7));
        // max(-40 - 2 - 12, -30 - 1 - 12) with the test EEPROM 2.4 GHz offsets and LNA gain.
        assert_eq!(first.rssi_dbm, -43);
        assert_eq!(first.tsf_us, 6_000);
        let second = phy.rx().unwrap().unwrap();
        assert_eq!(second.rx_rate, Some(0x04 + 4));
        assert!(second.tsf_us >= first.tsf_us && second.host_us >= first.host_us);
        assert_eq!(phy.rx().unwrap(), None);
        assert_eq!(phy.rx_stats(), RxStats { frames: 2, crc_errors: 1, malformed: 1 });
        phy.transport().disconnected = true;
        assert!(matches!(phy.rx(), Err(PhyError::NotReady)));
    }

    #[test]
    fn retune_validates_skips_duplicates_and_drains_stale_rx() {
        let mut phy = open();
        let before = phy.transport().cmds.len();
        phy.set_channel(DEFAULT_CHANNEL).unwrap();
        assert_eq!(phy.transport().cmds.len(), before);
        assert!(matches!(phy.set_channel_width(6, Bw80), Err(PhyError::InvalidChannel(6, Bw80))));
        assert!(matches!(phy.set_channel(15), Err(PhyError::InvalidChannel(15, Bw20))));
        assert_eq!(phy.channel(), DEFAULT_CHANNEL);

        phy.transport().rx.push_back(rx_buffer(&beacon(40), 0x2000, [-40, -40], 0));
        phy.set_channel_width(149, Bw80).unwrap();
        assert_eq!((phy.channel(), phy.width()), (149, Bw80));
        assert!(phy.transport().rx.is_empty());
        let sw: Vec<_> = phy.transport().mcu_cmds().into_iter().filter(|c| c.0 == CMD_SWITCH_CHANNEL_OP).collect();
        assert_eq!(sw.last().unwrap().2[..3], [155, 0, 2]);

        // A failed tune leaves the radio unusable until a retune succeeds.
        phy.transport().auto_resp = false;
        assert!(phy.set_channel(1).is_err());
        assert!(matches!(phy.tx(&action_frame(30), TxRate::Ofdm6M), Err(PhyError::NotReady)));
        assert!(matches!(phy.rx(), Err(PhyError::NotReady)));
        phy.transport().auto_resp = true;
        phy.set_channel(1).unwrap();
        assert_eq!(phy.channel(), 1);
        phy.tx(&action_frame(30), TxRate::Ofdm6M).unwrap();
    }

    #[test]
    fn health_check_needs_chip_id_and_running_tsf() {
        let mut phy = open();
        phy.health_check().unwrap();
        phy.transport().tsf_step = 0;
        assert!(matches!(phy.health_check(), Err(PhyError::NotReady)));
        phy.transport().tsf_step = 1_000;
        phy.transport().put(ASIC_VERSION, 0xffff_ffff);
        assert!(matches!(phy.health_check(), Err(PhyError::NotReady)));
        phy.transport().put(ASIC_VERSION, 0x7612_0044);
        phy.transport().disconnected = true;
        assert!(matches!(phy.health_check(), Err(PhyError::NotReady)));
    }

    #[test]
    fn mac_address_updates_auto_ack_registers() {
        let mut phy = open();
        phy.set_mac_addr([0x02, 0x11, 0x22, 0x33, 0x44, 0x55]).unwrap();
        assert_eq!(phy.mac_addr(), [0x02, 0x11, 0x22, 0x33, 0x44, 0x55]);
        assert_eq!(phy.transport().get(MAC_ADDR_DW1), 0x00ff_5544);
        assert!(phy.set_mac_addr([0x01, 0, 0, 0, 0, 1]).is_err());
        assert!(phy.set_mac_addr([0; 6]).is_err());
        assert_eq!(phy.mac_addr()[0], 0x02);
    }

    #[test]
    fn works_as_a_boxed_radio() {
        let mut radio: Box<dyn RadioPhy> = Box::new(open());
        radio.health_check().unwrap();
        radio.set_channel(11).unwrap();
        radio.tx(&action_frame(24), TxRate::Ofdm12M).unwrap();
        assert_eq!(radio.rx().unwrap(), None);
    }

    #[test]
    fn drop_switches_the_radio_off() {
        use std::sync::{Arc, Mutex};
        type McuLog = Arc<Mutex<Vec<(u8, u8, Vec<u8>)>>>;
        struct Shared(MockUsb, McuLog);
        impl Drop for Shared {
            fn drop(&mut self) {
                *self.1.lock().unwrap() = self.0.mcu_cmds();
            }
        }
        impl UsbIo for Shared {
            fn ctrl_out(&mut self, k: crate::io::CtrlKind, r: u8, v: u16, i: u16, d: &[u8]) -> Result<()> {
                self.0.ctrl_out(k, r, v, i, d)
            }
            fn ctrl_in(&mut self, r: u8, v: u16, i: u16, b: &mut [u8]) -> Result<()> {
                self.0.ctrl_in(r, v, i, b)
            }
            fn send_cmd(&mut self, p: &[u8]) -> Result<()> {
                self.0.send_cmd(p)
            }
            fn recv_cmd_resp(&mut self, t: std::time::Duration) -> Result<Option<Vec<u8>>> {
                self.0.recv_cmd_resp(t)
            }
            fn submit_tx(&mut self, ep: TxEp, p: &[u8]) -> Result<()> {
                self.0.submit_tx(ep, p)
            }
            fn poll_rx(&mut self) -> Result<Option<Vec<u8>>> {
                self.0.poll_rx()
            }
            fn delay_us(&mut self, us: u32) {
                self.0.delay_us(us)
            }
        }
        let log = Arc::new(Mutex::new(Vec::new()));
        let io = Shared(mock(0x7612_0044, &test_eeprom()), log.clone());
        drop(Mt7612uPhy::with_transport(io, PhyConfig::default()).unwrap());
        let cmds = log.lock().unwrap();
        let last = cmds.last().unwrap();
        assert_eq!((last.0, &last.2[..4]), (CMD_POWER_SAVING_OP, &RADIO_OFF.to_le_bytes()[..]));
    }

    #[test]
    fn radio_phy_conformance() {
        radio_phy::conformance::assert_driver_conformance(&mut open());
    }
}
