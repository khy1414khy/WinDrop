//! RTL8821CU initialization and the RadioPhy transport adapter.

use std::collections::VecDeque;
use std::hash::{BuildHasher, RandomState};
use std::path::PathBuf;
use std::sync::OnceLock;
use std::time::Instant;

use radio_phy::{ChannelWidth, PhyError, RadioCapabilities, RadioPhy, RxFrame, TxRate};

use crate::efuse::{self, Efuse};
use crate::error::{DriverError, Result};
use crate::firmware::{self, Firmware};
use crate::io::Transport;
use crate::mac;
use crate::phy::{self, CckFilter, Tuning};
use crate::regs::{REG_SYS_CFG1, REG_TSFTR};
use crate::rx::rx_packets;
use crate::tables::{DrvCond, Rtw8821cTables};
use crate::tx::build_tx_packet;
use crate::usb::{RX_QUEUE_DEPTH, UsbTransport};

pub const DEFAULT_CHANNEL: u8 = 149;

#[derive(Debug, Clone)]
pub enum FirmwareSource {
    File(PathBuf),
    Image(Firmware),
}

#[derive(Debug, Clone)]
pub struct PhyConfig {
    pub firmware: FirmwareSource,
    pub tables: Rtw8821cTables,
    /// Primary 20 MHz channel.
    pub channel: u8,
    pub width: ChannelWidth,
    pub mac_addr: Option<[u8; 6]>,
    /// Opt into larger USB RX batches. The default favors prompt TCP ACK delivery.
    pub rx_aggregation: bool,
    /// Select an exact (VID, PID) instead of the first supported USB device.
    pub usb_ids: Option<(u16, u16)>,
}

impl PhyConfig {
    /// Load the firmware and tables shipped with this workspace.
    pub fn bundled() -> Result<Self> {
        let fw = Firmware::from_bytes(include_bytes!("../../../assets/firmware/rtw8821c_fw.bin"))?;
        Ok(Self::new(FirmwareSource::Image(fw), Rtw8821cTables::bundled()?))
    }

    pub fn new(firmware: FirmwareSource, tables: Rtw8821cTables) -> Self {
        Self {
            firmware,
            tables,
            channel: DEFAULT_CHANNEL,
            width: ChannelWidth::Bw20,
            mac_addr: None,
            rx_aggregation: false,
            usb_ids: None,
        }
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct RxStats {
    pub frames: u64,
    /// Frames with a CRC or ICV error.
    pub crc_errors: u64,
    pub malformed: u64,
    pub c2h: u64,
}

fn host_us() -> u64 {
    static EPOCH: OnceLock<Instant> = OnceLock::new();
    EPOCH.get_or_init(Instant::now).elapsed().as_micros() as u64
}

fn fallback_mac() -> [u8; 6] {
    let random = RandomState::new().hash_one(0_u8).to_le_bytes();
    [
        (random[0] & !1) | 2,
        random[1],
        random[2],
        random[3],
        random[4],
        random[5],
    ]
}

pub struct Rtl8821cuPhy<T: Transport = UsbTransport> {
    io: T,
    cut: u8,
    efuse: Efuse,
    channel: u8,
    width: ChannelWidth,
    filter: CckFilter,
    off_flow: Vec<crate::tables::PwrSubSeq>,
    tuning_valid: bool,
    mac: [u8; 6],
    rx_rssi: bool,
    rx_queue: VecDeque<RxFrame>,
    stats: RxStats,
}

impl Rtl8821cuPhy<UsbTransport> {
    pub fn open(cfg: PhyConfig) -> Result<Self> {
        let io = match cfg.usb_ids {
            Some((vid, pid)) => UsbTransport::open_ids(vid, pid)?,
            None => UsbTransport::open()?,
        };
        Self::with_transport(io, cfg)
    }

    /// 지정한 VID:PID 동글을 열되 `interface`(복합 장치의 `MI_xx`)를 우선한다. `None`이면 WLAN 인터페이스 자동 선택.
    pub fn open_device_interface(vid: u16, pid: u16, interface: Option<u8>, cfg: PhyConfig) -> Result<Self> {
        Self::with_transport(UsbTransport::open_ids_interface(vid, pid, interface)?, cfg)
    }
}

impl<T: Transport> Rtl8821cuPhy<T> {
    pub fn with_transport(mut io: T, cfg: PhyConfig) -> Result<Self> {
        let tuning = Tuning::new(cfg.channel, cfg.width)?;
        if cfg.mac_addr.is_some_and(|addr| !mac::valid_mac(addr)) {
            return Err(DriverError::Unsupported("invalid local MAC".into()));
        }
        let fw = match cfg.firmware {
            FirmwareSource::File(path) => Firmware::from_file(path)?,
            FirmwareSource::Image(fw) => fw,
        };
        let cut = ((io.read32(REG_SYS_CFG1)? >> 12) & 0xF) as u8;
        let endpoints = io.bulk_out_count();
        mac::rqpn_for(endpoints)?;
        let tables = cfg.tables;
        tables.validate()?;

        mac::power_on(&mut io, &tables.pwr_on_flow, &tables.pwr_off_flow, cut)?;
        let initialized = (|| {
            firmware::download_firmware(&mut io, &fw, mac::fifo_conf().rsvd_boundary)?;
            mac::init_trx_cfg(&mut io, endpoints)?;
            mac::mac_init_8821c(&mut io)?;

            // RFE and crystal settings are needed even with a supplied MAC address.
            let efuse = efuse::read_efuse(&mut io)?;
            // Linux v6.12 defines TX power and AGC profiles for these board designs.
            if !matches!(efuse.rfe_option, 0 | 2 | 4 | 6) {
                return Err(DriverError::Unsupported(format!(
                    "RTL8821C RFE profile {}",
                    efuse.rfe_option
                )));
            }
            let cond = DrvCond {
                pkg: efuse.package,
                ..DrvCond::usb(cut, efuse.rfe_option)
            };
            let filter = phy::init_bb_rf(&mut io, &tables, &cond, &efuse)?;
            if !efuse.bt_coexistence {
                // rtw88 COEX_SET_ANT_WONLY: grant WLAN both RF and BB, then give it mux control.
                firmware::ltecoex_write_mask(&mut io, 0x38, 0xff00, 0x77)?;
                io.write8_set(crate::regs::REG_SYS_SDIO_CTRL + 3, 1 << 2)?;
            }
            mac::drv_info_and_usb_cfg(&mut io, cfg.rx_aggregation)?;

            let mac = cfg
                .mac_addr
                .or_else(|| efuse.has_mac().then_some(efuse.mac_addr))
                .unwrap_or_else(fallback_mac);

            mac::set_promiscuous(&mut io)?;
            mac::set_mac_addr(&mut io, mac)?;
            mac::set_bssid_and_adhoc(&mut io, [0x00, 0x25, 0x00, 0xff, 0x94, 0x73])?;
            Self::tune_radio(&mut io, tuning, filter, &efuse)?;

            firmware::calibrate(&mut io, cut, efuse.rfe_option)?;
            Ok((efuse, filter, mac))
        })();
        let (efuse, filter, mac) = match initialized {
            Ok(state) => state,
            Err(error) => {
                io.shutdown_bulk();
                if let Err(off_error) = mac::power_off(&mut io, &tables.pwr_off_flow, cut) {
                    log::warn!("power-off after initialization failure: {off_error}");
                }
                return Err(error);
            }
        };
        Ok(Self {
            io,
            cut,
            efuse,
            channel: cfg.channel,
            width: cfg.width,
            filter,
            off_flow: tables.pwr_off_flow,
            tuning_valid: true,
            mac,
            rx_rssi: true,
            rx_queue: VecDeque::new(),
            stats: RxStats::default(),
        })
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

    pub fn efuse(&self) -> &Efuse {
        &self.efuse
    }

    pub fn chip_cut(&self) -> u8 {
        self.cut
    }

    pub fn rx_stats(&self) -> RxStats {
        self.stats
    }

    pub fn transport(&mut self) -> &mut T {
        &mut self.io
    }

    fn tune_radio(io: &mut T, tuning: Tuning, filter: CckFilter, efuse: &Efuse) -> Result<()> {
        phy::tune(io, tuning, filter, efuse)?;
        // Completed USB reads can still contain traffic from before the switch.
        // Discard at most one posted queue, even on a continuously busy channel.
        for _ in 0..RX_QUEUE_DEPTH {
            if io.poll_rx_with(|_| ())?.is_none() {
                break;
            }
        }
        Ok(())
    }

    fn ingest(buf: &[u8], rx_rssi: bool, channel: u8, rfe: u8, stats: &mut RxStats, queue: &mut VecDeque<RxFrame>) {
        let now = host_us();
        for item in rx_packets(buf) {
            match item {
                Ok(packet) if packet.desc.is_c2h => stats.c2h += 1,
                Ok(packet) if packet.desc.crc_err || packet.desc.icv_err => stats.crc_errors += 1,
                Ok(packet) if packet.payload().len() >= 10 => {
                    stats.frames += 1;
                    queue.push_back(RxFrame {
                        payload: packet.payload().to_vec(),
                        tsf_us: packet.desc.tsfl,
                        host_us: now,
                        rssi_dbm: if rx_rssi { packet.rssi_dbm(rfe).unwrap_or(0) } else { 0 },
                        channel,
                        rx_rate: Some(packet.desc.rate),
                    });
                }
                Ok(_) => stats.malformed += 1,
                Err(err) => {
                    stats.malformed += 1;
                    log::debug!("dropping malformed RX buffer ({} bytes): {err}", buf.len());
                }
            }
        }
    }
}

impl<T: Transport> Drop for Rtl8821cuPhy<T> {
    fn drop(&mut self) {
        self.io.shutdown_bulk();
        if let Err(e) = mac::power_off(&mut self.io, &self.off_flow, self.cut) {
            log::warn!("chip power-off failed: {e}");
        }
    }
}

impl<T: Transport> RadioPhy for Rtl8821cuPhy<T> {
    fn mac_addr(&self) -> [u8; 6] {
        self.mac
    }

    fn vht_profile(&self) -> Option<radio_phy::VhtProfile> {
        Some(radio_phy::VhtProfile::OneStreamBcc)
    }

    fn capabilities(&self) -> RadioCapabilities {
        RadioCapabilities {
            supports_5ghz: true,
            max_width: ChannelWidth::Bw80,
            // HW Immediate BA 응답이 실기기에서 검증되지 않음: true면 ADDBA를 수락해 iPhone이 A-MPDU를 보내고
            // BA가 돌아오지 않아 data_rx가 멈춤(ui.log 13:35). 동작 중인 어댑터와 동일하게 ADDBA를 거절해 일반 ACK 경로 사용.
            max_tx_rate: None,
            supports_hw_ba: false,
        }
    }

    fn health_check(&mut self) -> std::result::Result<(), PhyError> {
        let before = self.io.read32(REG_TSFTR).map_err(|_| PhyError::NotReady)?;
        self.io.delay_us(2_000);
        let after = self.io.read32(REG_TSFTR).map_err(|_| PhyError::NotReady)?;
        // The low TSF word can wrap between samples.
        if !(1..0x8000_0000).contains(&after.wrapping_sub(before)) {
            return Err(PhyError::NotReady);
        }
        Ok(())
    }

    fn tx(&mut self, frame: &[u8], rate: TxRate) -> std::result::Result<(), PhyError> {
        if !self.tuning_valid {
            return Err(PhyError::NotReady);
        }
        if self.width == ChannelWidth::Bw20
            && matches!(
                rate,
                TxRate::Mcs {
                    width: ChannelWidth::Bw40,
                    ..
                }
            )
        {
            return Err(DriverError::Unsupported("HT40 TX on a 20 MHz channel".into()).into());
        }
        let (qsel, packet) = build_tx_packet(frame, rate, self.io.out_max_packet_size())?;
        Ok(self.io.submit_tx_owned(qsel, packet)?)
    }

    fn set_rx_rssi(&mut self, enabled: bool) -> std::result::Result<(), PhyError> {
        self.rx_rssi = enabled;
        Ok(())
    }

    fn rx(&mut self) -> std::result::Result<Option<RxFrame>, PhyError> {
        if !self.tuning_valid {
            return Err(PhyError::NotReady);
        }
        if let Some(frame) = self.rx_queue.pop_front() {
            return Ok(Some(frame));
        }
        for _ in 0..RX_QUEUE_DEPTH {
            if self.io.poll_rx_with(|buf| {
                Self::ingest(buf, self.rx_rssi, self.channel, self.efuse.rfe_option, &mut self.stats, &mut self.rx_queue)
            })?.is_none() {
                break;
            }
            if let Some(frame) = self.rx_queue.pop_front() {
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
        // A failed register access can leave MAC, BB and RF on different settings.
        self.tuning_valid = false;
        Self::tune_radio(&mut self.io, tuning, self.filter, &self.efuse)?;
        self.channel = channel;
        self.width = width;
        self.tuning_valid = true;
        Ok(())
    }

    fn set_mac_addr(&mut self, mac: [u8; 6]) -> std::result::Result<(), PhyError> {
        mac::set_mac_addr(&mut self.io, mac)?;
        self.mac = mac;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::firmware::tests::test_image;
    use crate::io::mock::{MockDevice, get32m, put32};
    use crate::phy::tests::mirror_rf;
    use crate::regs::*;
    use crate::rx::tests::RxBuilder;
    use crate::tx::{QSEL_BEACON, QSEL_H2C, QSEL_MGMT, TX_DESC_SIZE, desc_word};

    const EFUSE_MAC: [u8; 6] = [0x00, 0xE0, 0x4C, 1, 2, 3];
    const OVERRIDE_MAC: [u8; 6] = [2, 3, 4, 5, 6, 7];

    fn config() -> PhyConfig {
        let fw = Firmware::from_bytes(&test_image()).unwrap();
        let tables = Rtw8821cTables::bundled().unwrap();
        PhyConfig::new(FirmwareSource::Image(fw), tables)
    }

    fn mock_io(efuse_mac: bool) -> MockDevice {
        let mut io = MockDevice::new();
        io.set32(REG_CR, 0xEA);
        io.set32(REG_SYS_CFG1, 2 << 12);
        io.set32(REG_LTECOEX_CTRL, LTECOEX_READY);
        io.mem.insert(0x0006, 0x02);

        // RFE 2, followed by optional extended-header MAC address words.
        let mut physical = vec![0x2F, 0x3D, 2, 0];
        if efuse_mac {
            physical.extend([0x0F, 0x47, 0xFF, EFUSE_MAC[0], 0x2F, 0x48]);
            physical.extend(&EFUSE_MAC[1..]);
        }
        io.hook = Some(Box::new(move |mem, addr, data| match addr {
            0x0005 => {
                mem.insert(addr, data[0] & !3);
            }
            REG_LTECOEX_CTRL => put32(mem, addr, get32m(mem, addr) | LTECOEX_READY),
            REG_DDMA_CH0CTRL => put32(mem, addr, get32m(mem, addr) & !BIT_DDMACH0_OWN),
            REG_FIFOPAGE_CTRL_2 if data.len() == 2 => {
                mem.insert(addr + 1, data[1] & !(BIT_BCN_VALID_V1 >> 8) as u8);
            }
            REG_AUTO_LLT_V1 => {
                mem.insert(addr, data[0] & !BIT_AUTO_INIT_LLT_V1);
            }
            REG_EFUSE_CTRL => {
                let v = get32m(mem, addr);
                let pos = ((v >> 8) & 0x3FF) as usize;
                let byte = physical.get(pos).copied().unwrap_or(0xFF);
                put32(mem, addr, (v & !0xFF) | BIT_EF_FLAG | u32::from(byte));
            }
            a if a == REG_SYS_FUNC_EN + 1 && data[0] & BIT_FEN_CPUEN != 0 => {
                let ctrl = get32m(mem, REG_MCUFW_CTRL);
                if ctrl & u32::from(BIT_FW_DW_RDY) != 0 {
                    put32(mem, REG_MCUFW_CTRL, ctrl | u32::from(BIT_FW_INIT_RDY));
                }
            }
            _ => mirror_rf(mem, addr, data),
        }));
        io.tx_hook = Some(Box::new(|mem, qsel, pkt| {
            if qsel == QSEL_H2C && pkt[TX_DESC_SIZE + 2] == 0x0e {
                put32(mem, RF_BASE_ADDR + 4 * 8, 0xabcde);
            }
            if qsel == QSEL_BEACON {
                *mem.entry(REG_FIFOPAGE_CTRL_2 + 1).or_default() |= (BIT_BCN_VALID_V1 >> 8) as u8;
            }
        }));
        io
    }

    #[test]
    fn health_check_requires_a_forward_tsf_and_two_successful_control_reads() {
        let mut phy = Rtl8821cuPhy::with_transport(mock_io(true), config()).unwrap();
        let read_error = || DriverError::Transfer("short control read".into());
        for (samples, healthy) in [
            (vec![Ok(100), Ok(2_100)], true),
            (vec![Ok(u32::MAX), Ok(0)], true),
            (vec![Ok(0), Ok(0)], false),
            (vec![Ok(2_100), Ok(100)], false),
            (vec![Err(read_error())], false),
            (vec![Ok(100), Err(read_error())], false),
        ] {
            let before_delay = phy.transport().delayed_us;
            let expected_delay = if samples.len() == 2 { 2_000 } else { 0 };
            phy.transport()
                .scripted_reads32
                .extend(samples.into_iter().map(|r| (0x0560, r)));
            let result = phy.health_check();
            if healthy {
                result.unwrap();
            } else {
                assert!(matches!(result, Err(PhyError::NotReady)));
            }
            assert!(phy.transport().scripted_reads32.is_empty());
            assert_eq!(phy.transport().delayed_us - before_delay, expected_delay);
        }
    }

    #[test]
    fn init_powers_on_downloads_firmware_and_configures_path_a() {
        let mut phy = Rtl8821cuPhy::with_transport(mock_io(true), config()).unwrap();
        assert_eq!(
            phy.capabilities(),
            RadioCapabilities {
                supports_5ghz: true,
                max_width: ChannelWidth::Bw80,
                max_tx_rate: None,
                supports_hw_ba: false,
            }
        );
        assert_eq!(
            (phy.channel(), phy.width(), phy.mac_addr()),
            (149, ChannelWidth::Bw20, EFUSE_MAC)
        );
        assert_eq!((phy.efuse().rfe_option, phy.cut), (2, 2));

        let io = phy.transport();
        assert_eq!(io.get32(REG_MCUFW_CTRL) & FW_READY_MASK, FW_READY);
        assert_eq!(io.tx.len(), 6);
        assert!(io.tx[..3].iter().all(|(qsel, _)| *qsel == QSEL_BEACON));
        assert_eq!(io.get8(REG_CR), MAC_TRX_ENABLE);
        assert_eq!(io.get16(REG_RXDMA_AGG_PG_TH), 0x0100);
        assert_eq!(io.get32(REG_RCR), mac::RCR_MONITOR);
        assert_eq!(io.get32(REG_RFE_CTRL8) & 0xf000_00ff, 0x1000_0077);
        assert_eq!(io.get8(REG_CTRL_TYPE) & 0x30, 0x30);
        assert_eq!(io.get8(REG_PROT_MODE_CTRL), 0xff);
        assert_eq!(io.get8(REG_SYS_SDIO_CTRL + 3) & 4, 4);
        assert_eq!(io.get32(REG_LTECOEX_WDATA) & 0xff00, 0x7700);
        assert_eq!(io.get32(REG_MACID), 0x014C_E000);
        assert_eq!(io.get16(REG_MACID + 4), 0x0302);
        assert_eq!(io.get32(REG_RFECTL) & 0xf50000, 0xd00000);
        assert!(io.writes_to(RF_SIPI_ADDR).len() > 300);
        assert!(io.writes_to(0x0e90).is_empty());
        assert_eq!(io.get32(REG_RXFF_BNDY), 16384 - C2H_PKT_BUF - 1);
        let first_write = |reg| io.writes.iter().position(|(addr, _)| *addr == reg).unwrap();
        assert!(first_write(REG_DDMA_CH0CTRL) < first_write(REG_AUTO_LLT_V1));
        assert!(first_write(REG_AUTO_LLT_V1) < first_write(REG_EFUSE_CTRL));
        assert!(first_write(REG_EFUSE_CTRL) < first_write(RF_SIPI_ADDR));
        assert!(first_write(RF_SIPI_ADDR) < first_write(REG_MACID));
    }

    #[test]
    fn warm_boot_downloads_all_sections_of_the_bundled_image() {
        let mut io = mock_io(true);
        io.set32(REG_CR, MAC_TRX_ENABLE.into());
        io.set32(REG_MCUFW_CTRL, FW_READY);
        let cfg = PhyConfig::bundled().unwrap();
        let FirmwareSource::Image(ref fw) = cfg.firmware else {
            unreachable!()
        };
        let chunks: usize = [fw.dmem_size, fw.imem_size, fw.emem_size]
            .into_iter()
            .map(|size| size.div_ceil(4096) as usize)
            .sum();
        let mut phy = Rtl8821cuPhy::with_transport(io, cfg).unwrap();
        let io = phy.transport();
        assert!(!io.writes_to(0xfe58).is_empty());
        assert_eq!(io.tx.len(), chunks + 3);
        for (i, (queue, packet)) in io.tx[chunks..].iter().enumerate() {
            assert_eq!(*queue, QSEL_H2C);
            assert_eq!(&packet[TX_DESC_SIZE..TX_DESC_SIZE + 4], &[1, 255, [13, 17, 14][i], 0]);
            assert_eq!(packet[TX_DESC_SIZE + 6], i as u8);
        }
    }

    #[test]
    fn supplied_mac_overrides_efuse_and_blank_mac_uses_local_unicast() {
        let mut cfg = config();
        cfg.mac_addr = Some(OVERRIDE_MAC);
        cfg.rx_aggregation = true;
        let mut phy = Rtl8821cuPhy::with_transport(mock_io(true), cfg).unwrap();
        assert_eq!(phy.mac_addr(), OVERRIDE_MAC);
        assert_eq!(phy.transport().get32(REG_MACID), 0x0504_0302);
        assert_eq!(phy.transport().get16(REG_RXDMA_AGG_PG_TH), 0x2005);

        let phy = Rtl8821cuPhy::with_transport(mock_io(false), config()).unwrap();
        assert_eq!(phy.mac_addr()[0] & 3, 2);
        assert!(!phy.efuse().has_mac());
    }

    #[test]
    fn init_rejects_invalid_channel_and_reports_firmware_timeout() {
        let mut cfg = config();
        cfg.channel = 6;
        cfg.width = ChannelWidth::Bw80;
        assert!(matches!(
            Rtl8821cuPhy::with_transport(mock_io(true), cfg),
            Err(DriverError::InvalidChannel(6, _))
        ));

        let mut io = mock_io(true);
        io.tx_hook = None;
        assert!(matches!(
            Rtl8821cuPhy::with_transport(io, config()),
            Err(DriverError::Timeout(message)) if message == "rsvd page beacon valid"
        ));
    }

    #[test]
    fn tx_submits_descriptor_and_rejects_short_frames() {
        let mut phy = Rtl8821cuPhy::with_transport(mock_io(true), config()).unwrap();
        let mut frame = [0u8; 28];
        frame[0] = 0xD0;
        frame[4..10].fill(0xFF);
        phy.tx(&frame, TxRate::Ofdm6M).unwrap();
        let (qsel, packet) = phy.transport().tx.last().unwrap();
        assert_eq!(*qsel, QSEL_MGMT);
        assert_eq!(desc_word(packet, 4) & 0x7F, 4);
        assert_eq!(&packet[TX_DESC_SIZE..], &frame);
        assert!(matches!(phy.tx(&[], TxRate::Ofdm6M), Err(PhyError::InvalidFrame(0))));
        assert_eq!(phy.transport().tx.len(), 7);
    }

    #[test]
    fn rx_queues_aggregate_drops_bad_frames_and_reports_metadata() {
        let mut phy = Rtl8821cuPhy::with_transport(mock_io(true), config()).unwrap();
        let mut event = RxBuilder::new();
        event.push(&[0; 20], None, false, 0, 0);
        event.0[11] |= 0x10;
        let mut agg = RxBuilder::new();
        agg.push(&[0x80; 29], Some((56, 64)), false, 1234, 0x04)
            .push(&[0xD0; 24], None, true, 4567, 0x06)
            .push(&[0xD0; 24], None, false, 7890, 0x08);
        phy.transport().rx.extend([event.finish(), agg.finish(), vec![0; 7]]);
        let first = phy.rx().unwrap().unwrap();
        let second = phy.rx().unwrap().unwrap();
        assert_eq!(
            (
                first.payload,
                first.channel,
                first.tsf_us,
                first.rssi_dbm,
                first.rx_rate
            ),
            (vec![0x80; 29], 149, 1234, -54, Some(4))
        );
        assert_eq!(
            (second.payload, second.tsf_us, second.rx_rate),
            (vec![0xD0; 24], 7890, Some(8))
        );
        assert!(second.host_us >= first.host_us);
        assert!(phy.rx().unwrap().is_none());
        assert_eq!(
            phy.rx_stats(),
            RxStats {
                frames: 2,
                crc_errors: 1,
                malformed: 1,
                c2h: 1
            }
        );
    }

    #[test]
    fn trait_retunes_changes_mac_and_keeps_state_on_invalid_channel() {
        let mut phy = Rtl8821cuPhy::with_transport(mock_io(true), config()).unwrap();
        let radio: &mut dyn RadioPhy = &mut phy;
        radio.set_channel_width(44, ChannelWidth::Bw80).unwrap();
        assert!(radio.set_channel_width(6, ChannelWidth::Bw80).is_err());
        assert_eq!((phy.channel(), phy.width()), (44, ChannelWidth::Bw80));
        assert_eq!(phy.transport().get8(REG_DATA_SC), 0x91);
        phy.set_channel(6).unwrap();
        phy.set_mac_addr(OVERRIDE_MAC).unwrap();
        assert_eq!(
            (phy.channel(), phy.width(), phy.mac_addr()),
            (6, ChannelWidth::Bw20, OVERRIDE_MAC)
        );
        assert_eq!(phy.transport().get16(REG_MACID + 4), 0x0706);
    }

    #[test]
    fn failed_retune_requires_reprogramming_even_the_previous_channel() {
        let mut phy = Rtl8821cuPhy::with_transport(mock_io(true), config()).unwrap();
        let rf = RF_BASE_ADDR + 4 * u16::from(RF_CFGCH);
        let saved = phy.transport().get32(rf);
        phy.transport().set32(rf, u32::MAX);
        assert!(phy.set_channel_width(44, ChannelWidth::Bw80).is_err());
        // The MAC was already programmed before the RF read failed.
        assert_eq!(phy.transport().get8(REG_DATA_SC), 0x91);
        assert!(matches!(phy.tx(&[0; 24], TxRate::Ofdm6M), Err(PhyError::NotReady)));
        assert!(matches!(phy.rx(), Err(PhyError::NotReady)));

        phy.transport().set32(rf, saved);
        phy.set_channel(DEFAULT_CHANNEL).unwrap();
        assert_eq!(phy.transport().get8(REG_DATA_SC), 0);
        phy.tx(&[0; 24], TxRate::Ofdm6M).unwrap();
    }

    #[test]
    fn tx_width_must_fit_the_tuned_channel() {
        let mut phy = Rtl8821cuPhy::with_transport(mock_io(true), config()).unwrap();
        let rate = TxRate::Mcs {
            mcs: 7,
            width: ChannelWidth::Bw40,
            short_gi: false,
        };
        let before = phy.transport().tx.len();
        assert!(phy.tx(&[0; 24], rate).is_err());
        assert_eq!(phy.transport().tx.len(), before);
        for width in [ChannelWidth::Bw40, ChannelWidth::Bw80] {
            phy.set_channel_width(DEFAULT_CHANNEL, width).unwrap();
            phy.tx(&[0; 24], rate).unwrap();
        }
    }

    #[test]
    fn retune_drops_ready_usb_reads_and_preserves_already_tagged_frames() {
        let mut phy = Rtl8821cuPhy::with_transport(mock_io(true), config()).unwrap();
        let batch = RxBuilder::new()
            .push(&[0x80; 24], None, false, 1, 4)
            .push(&[0x80; 24], None, false, 2, 4)
            .finish();
        phy.transport().rx.extend([batch.clone(), batch]);
        assert_eq!(phy.rx().unwrap().unwrap().tsf_us, 1);
        phy.set_channel(6).unwrap();
        let decoded = phy.rx().unwrap().unwrap();
        assert_eq!((decoded.channel, decoded.tsf_us), (DEFAULT_CHANNEL, 2));
        assert!(phy.rx().unwrap().is_none());
        let fresh = RxBuilder::new().push(&[0x80; 24], None, false, 3, 4).finish();
        phy.transport().rx.push_back(fresh);
        let decoded = phy.rx().unwrap().unwrap();
        assert_eq!((decoded.channel, decoded.tsf_us), (6, 3));
    }

    #[test]
    fn rx_yields_after_one_queue_of_bad_buffers_and_preserves_tsf_wrap() {
        let mut phy = Rtl8821cuPhy::with_transport(mock_io(true), config()).unwrap();
        phy.transport().rx.extend((0..RX_QUEUE_DEPTH).map(|_| vec![0; 7]));
        let mut batch = RxBuilder::new();
        batch
            .push(&[0x80; 24], None, false, u32::MAX, 4)
            .push(&[0x80; 24], None, false, 0, 4);
        phy.transport().rx.push_back(batch.finish());

        assert!(phy.rx().unwrap().is_none());
        assert_eq!(phy.rx_stats().malformed, RX_QUEUE_DEPTH as u64);
        let first = phy.rx().unwrap().unwrap();
        let second = phy.rx().unwrap().unwrap();
        assert_eq!((first.tsf_us, second.tsf_us), (u32::MAX, 0));
        assert_eq!(first.host_us, second.host_us);
    }

    #[test]
    fn radio_phy_conformance_with_efuse_and_fallback_mac() {
        for efuse_mac in [true, false] {
            let mut phy = Rtl8821cuPhy::with_transport(mock_io(efuse_mac), config()).unwrap();
            radio_phy::conformance::assert_driver_conformance(&mut phy);
        }
    }

    #[test]
    fn invalid_local_mac_is_rejected_before_any_register_write() {
        for invalid in [[0; 6], [1, 2, 3, 4, 5, 6], [0xff; 6]] {
            let mut cfg = config();
            cfg.mac_addr = Some(invalid);
            assert!(matches!(Rtl8821cuPhy::with_transport(mock_io(true), cfg), Err(DriverError::Unsupported(_))));
        }
        let mut phy = Rtl8821cuPhy::with_transport(mock_io(true), config()).unwrap();
        let writes = phy.transport().writes.len();
        for invalid in [[0; 6], [1, 2, 3, 4, 5, 6], [0xff; 6]] {
            assert!(phy.set_mac_addr(invalid).is_err());
        }
        assert_eq!(phy.transport().writes.len(), writes);
        assert_eq!(phy.mac_addr(), EFUSE_MAC);
    }
}
