//! `Rtl8188cuPhy`: 칩 판별 → 초기화 테이블 + 펌웨어 → promiscuous/채널/MACID 설정 후
//! `radio_phy::RadioPhy` 로 TX/RX 를 제공한다.

use std::collections::VecDeque;
use std::hash::{BuildHasher, RandomState};
use std::path::PathBuf;
use std::sync::OnceLock;
use std::time::Instant;

use radio_phy::{ChannelWidth, PhyError, RadioPhy, RxFrame, TxRate};

use crate::chip::ChipRevision;
use crate::error::Result;
use crate::firmware::{Firmware, FwDownloadConfig, download_firmware};
use crate::init_table::InitTable;
use crate::io::{RegIo, Transport};
use crate::phy;
use crate::regs::{REG_SYS_CFG, REG_SYS_FUNC_EN};
use crate::rx::parse_rx_aggregate;
use crate::tx::build_tx_packet;
use crate::usb::UsbTransport;

/// AWDL 기본 2.4GHz 소셜 채널.
pub const DEFAULT_CHANNEL: u8 = 6;

/// 펌웨어 이미지 출처.
#[derive(Debug, Clone)]
pub enum FirmwareSource {
    /// 디렉터리에서 칩 리비전에 맞는 `rtl8192cufw_*.bin` 을 고른다.
    Dir(PathBuf),
    File(PathBuf),
    Image(Firmware),
}

#[derive(Debug, Clone)]
pub struct PhyConfig {
    pub firmware: FirmwareSource,
    /// 전원/MAC/BB/RF 초기화 테이블. `LoadFirmware` 마커 위치에서 펌웨어를 올린다.
    pub init_table: Option<InitTable>,
    pub channel: u8,
    pub mac_addr: Option<[u8; 6]>,
    pub fw_download: FwDownloadConfig,
}

impl PhyConfig {
    pub fn new(firmware: FirmwareSource) -> Self {
        Self {
            firmware,
            init_table: None,
            channel: DEFAULT_CHANNEL,
            mac_addr: None,
            fw_download: FwDownloadConfig::default(),
        }
    }
}

/// 수신 통계.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct RxStats {
    pub frames: u64,
    pub crc_errors: u64,
    pub malformed: u64,
}

/// 호스트 단조 시계(Windows 에서는 QPC 기반 `Instant`) 마이크로초.
fn host_us() -> u64 {
    static EPOCH: OnceLock<Instant> = OnceLock::new();
    EPOCH.get_or_init(Instant::now).elapsed().as_micros() as u64
}

/// 초기화 테이블을 적용하기 전에 USB PHY 비트를 보존하고 MAC DMA, BB, 8051을 정지한다.
fn reset_for_init(io: &mut impl RegIo) -> Result<()> {
    io.write8(0x0100, 0)?;
    let fen = io.read16(REG_SYS_FUNC_EN)?;
    io.write16(REG_SYS_FUNC_EN, fen & !0x0403)?;
    io.delay_us(5_000);
    Ok(())
}

pub struct Rtl8188cuPhy<T: Transport = UsbTransport> {
    io: T,
    rev: ChipRevision,
    channel: u8,
    mac: [u8; 6],
    tuning_valid: bool,
    rx_queue: VecDeque<RxFrame>,
    stats: RxStats,
}

impl Rtl8188cuPhy<UsbTransport> {
    /// 첫 번째 RTL8188CU 를 열고 초기화한다.
    pub fn open(cfg: PhyConfig) -> Result<Self> {
        Self::with_transport(UsbTransport::open()?, cfg)
    }

    /// 지정한 VID:PID 동글을 열되 `interface`(복합 장치의 `MI_xx`)를 우선한다. `None`이면 WLAN 인터페이스 자동 선택.
    pub fn open_device_interface(vid: u16, pid: u16, interface: Option<u8>, cfg: PhyConfig) -> Result<Self> {
        Self::with_transport(UsbTransport::open_ids_interface(vid, pid, interface)?, cfg)
    }
}

impl<T: Transport> Rtl8188cuPhy<T> {
    pub fn with_transport(mut io: T, cfg: PhyConfig) -> Result<Self> {
        phy::check_channel_2g(cfg.channel)?;
        let rev = ChipRevision::from_sys_cfg(io.read32(REG_SYS_CFG)?);
        log::info!("chip {:?} vendor {:?} cut {:?} (SYS_CFG 0x{:08X})", rev.chip, rev.vendor, rev.cut, rev.raw);

        let fw = match cfg.firmware {
            FirmwareSource::Dir(dir) => Firmware::from_file(dir.join(rev.firmware_name()))?,
            FirmwareSource::File(path) => Firmware::from_file(path)?,
            FirmwareSource::Image(fw) => fw,
        };
        fw.check_signature(rev.expected_fw_signature())?;

        let fw_cfg = cfg.fw_download;
        let mut load_fw = |io: &mut T| download_firmware(io, &fw, &fw_cfg);
        match &cfg.init_table {
            Some(table) => {
                reset_for_init(&mut io)?;
                log::info!("applying init table {:?} ({} ops)", table.name, table.ops.len());
                table.apply(&mut io, Some(&mut load_fw))?;
            }
            None => {
                log::warn!("no init table supplied; downloading firmware only");
                load_fw(&mut io)?;
            }
        }

        let out_eps = io.bulk_out_count();
        phy::configure_tx_queues(&mut io, rev.test_chip, out_eps)?;
        phy::lc_calibrate(&mut io, rev.rf_paths())?;
        phy::set_promiscuous(&mut io)?;
        phy::set_channel_2g(&mut io, cfg.channel, rev.rf_paths())?;
        let mac = if let Some(mac) = cfg.mac_addr {
            mac
        } else {
            let mut addr = [0; 6];
            io.read_block(crate::regs::REG_MACID, &mut addr)?;
            if addr == [0; 6] || addr[0] & 1 != 0 {
                addr.copy_from_slice(&RandomState::new().hash_one(0u8).to_le_bytes()[..6]);
                addr[0] = (addr[0] & !1) | 2;
            }
            addr
        };
        phy::set_mac_addr(&mut io, mac)?;

        Ok(Self { io, rev, channel: cfg.channel, mac, tuning_valid: true, rx_queue: VecDeque::new(), stats: RxStats::default() })
    }

    pub fn revision(&self) -> ChipRevision {
        self.rev
    }

    pub fn channel(&self) -> u8 {
        self.channel
    }

    pub fn mac_addr(&self) -> Option<[u8; 6]> {
        Some(self.mac)
    }

    pub fn rx_stats(&self) -> RxStats {
        self.stats
    }

    pub fn transport(&mut self) -> &mut T {
        &mut self.io
    }

    /// bulk IN 버퍼 하나를 파싱해 정상 프레임을 큐에 넣는다.
    fn ingest(buf: &[u8], channel: u8, queue: &mut VecDeque<RxFrame>, stats: &mut RxStats) {
        let now = host_us();
        for item in parse_rx_aggregate(buf) {
            match item {
                Ok(p) if p.desc.crc_err || p.desc.icv_err => stats.crc_errors += 1,
                Ok(p) if p.payload().is_empty() => stats.malformed += 1,
                Ok(p) => {
                    stats.frames += 1;
                    queue.push_back(RxFrame {
                        payload: p.payload().to_vec(),
                        tsf_us: p.desc.tsfl,
                        host_us: now,
                        rssi_dbm: p.rssi_dbm().unwrap_or(0),
                        channel,
                        rx_rate: Some(p.desc.rate),
                    });
                }
                Err(e) => {
                    stats.malformed += 1;
                    log::debug!("dropping malformed RX buffer ({} bytes): {e}", buf.len());
                }
            }
        }
    }
}

impl<T: Transport> RadioPhy for Rtl8188cuPhy<T> {
    fn mac_addr(&self) -> [u8; 6] { self.mac }

    fn tx(&mut self, frame: &[u8], rate: TxRate) -> std::result::Result<(), PhyError> {
        if !self.tuning_valid { return Err(PhyError::NotReady); }
        let packet = build_tx_packet(frame, rate, self.io.out_max_packet_size())?;
        Ok(self.io.submit_tx(&packet)?)
    }

    fn rx(&mut self) -> std::result::Result<Option<RxFrame>, PhyError> {
        if !self.tuning_valid { return Err(PhyError::NotReady); }
        if let Some(frame) = self.rx_queue.pop_front() {
            return Ok(Some(frame));
        }
        // 오류 프레임만 계속 들어와도 호출자에게 제어권을 돌려준다.
        self.io.poll_rx_with(|buf| Self::ingest(buf, self.channel, &mut self.rx_queue, &mut self.stats))?;
        Ok(self.rx_queue.pop_front())
    }

    fn set_channel(&mut self, channel: u8) -> std::result::Result<(), PhyError> {
        phy::check_channel_2g(channel)?;
        self.tuning_valid = false;
        phy::set_channel_2g(&mut self.io, channel, self.rev.rf_paths())?;
        self.channel = channel;
        self.tuning_valid = true;
        Ok(())
    }

    fn set_channel_width(&mut self, channel: u8, width: ChannelWidth) -> std::result::Result<(), PhyError> {
        if width != ChannelWidth::Bw20 {
            return Err(PhyError::InvalidChannel(channel, width));
        }
        self.set_channel(channel)
    }

    fn set_mac_addr(&mut self, mac: [u8; 6]) -> std::result::Result<(), PhyError> {
        phy::set_mac_addr(&mut self.io, mac)?;
        self.mac = mac;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::firmware::FW_HEADER_LEN;
    use crate::init_table::InitOp;
    use crate::io::mock::MockDevice;
    use crate::regs::*;
    use crate::rx::tests::RxBuilder;
    use crate::tx::{TX_DESC_LEN, TxQueue, packet_queue};

    fn fw_image(sig: u16) -> Firmware {
        let mut raw = vec![0u8; FW_HEADER_LEN];
        raw[0..2].copy_from_slice(&sig.to_le_bytes());
        raw[12..14].copy_from_slice(&64u16.to_le_bytes());
        raw.extend(0..64u8);
        Firmware::from_bytes(&raw).unwrap()
    }

    /// 펌웨어 체크섬/기동 비트를 즉시 세우는 88C(TSMC) mock.
    fn mock_88c() -> MockDevice {
        let mut dev = MockDevice::new();
        dev.set32(REG_SYS_CFG, 0x0000_1000);
        dev.hook = Some(Box::new(|mem, addr, data| {
            if addr == REG_MCUFWDL && data.len() == 1 && data[0] & MCUFWDL_EN as u8 == 0 {
                *mem.entry(REG_MCUFWDL).or_default() |= FWDL_CHKSUM_RPT as u8;
            }
            if addr == REG_MCUFWDL && data.len() == 4 && data[0] & MCUFWDL_RDY as u8 != 0 {
                *mem.entry(REG_MCUFWDL).or_default() |= WINTINI_RDY as u8;
            }
        }));
        dev
    }

    fn open_mock() -> Rtl8188cuPhy<MockDevice> {
        let mut cfg = PhyConfig::new(FirmwareSource::Image(fw_image(0x88C0)));
        cfg.mac_addr = Some([0x02, 0, 0, 0, 0, 0x01]);
        cfg.init_table = Some(InitTable {
            name: "t".into(),
            ops: vec![InitOp::Write8 { addr: 0x0005, value: 0x00 }, InitOp::LoadFirmware],
        });
        Rtl8188cuPhy::with_transport(mock_88c(), cfg).unwrap()
    }

    #[test]
    fn mac_identity_without_override() {
        for programmed in [[0; 6], [0x02, 1, 2, 3, 4, 5]] {
            let mut io = mock_88c();
            io.write_block(REG_MACID, &programmed).unwrap();
            let cfg = PhyConfig::new(FirmwareSource::Image(fw_image(0x88c0)));
            let mut phy = Rtl8188cuPhy::with_transport(io, cfg).unwrap();
            let addr = RadioPhy::mac_addr(&phy);
            if programmed == [0; 6] {
                assert_eq!(addr[0] & 3, 2);
            } else {
                assert_eq!(addr, programmed);
            }
            let mut observed = [0; 6];
            phy.transport().read_block(REG_MACID, &mut observed).unwrap();
            assert_eq!(addr, observed);
        }
    }

    #[test]
    fn driver_conformance() {
        radio_phy::conformance::assert_driver_conformance(&mut open_mock());
    }

    #[test]
    fn init_sequence_configures_radio() {
        let mut phy = open_mock();
        assert_eq!(phy.revision().rf_paths(), 1);
        assert_eq!(phy.channel(), DEFAULT_CHANNEL);
        let dev = phy.transport();
        assert_eq!(dev.get32(REG_RCR), RCR_PROMISC);
        assert_ne!(dev.get32(REG_MCUFWDL) & WINTINI_RDY, 0);
        assert_eq!(dev.get8(REG_MACID + 5), 0x01);
        assert_eq!(dev.get32(0x0840) & 0xFF, DEFAULT_CHANNEL as u32);
        // init table 쓰기가 펌웨어 다운로드보다 먼저
        let first_init = dev.writes.iter().position(|(a, _)| *a == 0x0005).unwrap();
        let first_fw = dev.writes.iter().position(|(a, _)| *a == FW_START_ADDRESS).unwrap();
        assert!(first_init < first_fw);
    }

    #[test]
    fn invalid_initial_channel_does_not_write_to_device() {
        let mut dev = mock_88c();
        dev.hook = Some(Box::new(|_, _, _| panic!("unexpected register write")));
        let mut cfg = PhyConfig::new(FirmwareSource::Image(fw_image(0x88C0)));
        cfg.channel = 36;
        assert!(matches!(Rtl8188cuPhy::with_transport(dev, cfg), Err(crate::error::DriverError::InvalidChannel(36))));
    }

    #[test]
    fn disconnect_during_reset_stops_further_register_writes() {
        struct UnpluggedDuringReset;
        impl RegIo for UnpluggedDuringReset {
            fn read_block(&mut self, addr: u16, _: &mut [u8]) -> Result<()> {
                assert_eq!(addr, REG_SYS_FUNC_EN);
                Err(crate::error::DriverError::Disconnected)
            }

            fn write_block(&mut self, addr: u16, _: &[u8]) -> Result<()> {
                assert_eq!(addr, 0x0100);
                Ok(())
            }
        }
        assert!(matches!(reset_for_init(&mut UnpluggedDuringReset), Err(crate::error::DriverError::Disconnected)));
    }

    #[test]
    fn firmware_signature_mismatch_rejected() {
        let cfg = PhyConfig::new(FirmwareSource::Image(fw_image(0x92C0)));
        let err = Rtl8188cuPhy::with_transport(mock_88c(), cfg).err().unwrap();
        assert!(matches!(err, crate::error::DriverError::Firmware(_)));
    }

    #[test]
    fn tx_builds_descriptor_and_submits() {
        let mut phy = open_mock();
        let mut frame = vec![0u8; 480]; // 32 + 480 = 512 → ZLP guard
        frame[0] = 0xD0;
        frame[4..10].fill(0xFF);
        phy.tx(&frame, TxRate::Ofdm6M).unwrap();
        let pkt = phy.transport().tx.pop().unwrap();
        assert_eq!(pkt.len(), TX_DESC_LEN + 8 + 480);
        assert_eq!(packet_queue(&pkt), Some(TxQueue::Mgnt));
        assert!(matches!(phy.tx(&[0u8; 4], TxRate::Ofdm6M), Err(PhyError::InvalidFrame(4))));
    }

    #[test]
    fn rx_splits_aggregate_and_drops_bad_frames() {
        let mut phy = open_mock();
        let mut b = RxBuilder::new();
        b.push(&[0x80; 40], Some(100), false, 111, 4).push(&[0x08; 50], None, true, 222, 4).push(&[0xD0; 30], None, false, 333, 0x13);
        let buf = b.finish();
        phy.transport().rx.push_back(buf);
        phy.transport().rx.push_back(vec![0u8; 7]); // 손상된 버퍼

        let a = phy.rx().unwrap().unwrap();
        assert_eq!(a.payload, vec![0x80; 40]);
        assert_eq!((a.tsf_us, a.rssi_dbm, a.channel), (111, -60, 6));
        let c = phy.rx().unwrap().unwrap();
        assert_eq!((a.rx_rate, c.rx_rate), (Some(4), Some(0x13)));
        assert_eq!(c.payload, vec![0xD0; 30]);
        assert_eq!(c.tsf_us, 333);
        assert!(c.host_us >= a.host_us);
        assert!(phy.rx().unwrap().is_none());
        assert_eq!(phy.rx_stats(), RxStats { frames: 2, crc_errors: 1, malformed: 1 });
    }

    #[test]
    fn rx_polls_at_most_one_batch_and_drains_queued_frames_first() {
        let mut phy = open_mock();
        let crc = RxBuilder::new().push(&[0x08; 30], None, true, 42, 4).finish();
        let valid = RxBuilder::new()
            .push(&[], None, false, 123, 4) // FCS만 있는 항목 뒤에도 정상 프레임이 올 수 있다.
            .push(&[0x08; 30], None, false, u32::MAX, 4)
            .push(&[0xD0; 24], None, false, 0, 4)
            .finish();
        phy.transport().rx.extend([Vec::new(), crc, vec![0; 7], valid, vec![0; 1]]);

        for remaining in [4, 3, 2] {
            assert!(phy.rx().unwrap().is_none());
            assert_eq!(phy.transport().rx.len(), remaining);
        }
        for tsf in [u32::MAX, 0] {
            assert_eq!(phy.rx().unwrap().unwrap().tsf_us, tsf);
            assert_eq!(phy.transport().rx.len(), 1);
        }
        assert_eq!(phy.rx_stats(), RxStats { frames: 2, crc_errors: 1, malformed: 2 });
    }

    #[test]
    fn failed_rf_programming_blocks_io_until_retuned() {
        let mut phy = open_mock();
        let frame = [0; 24];
        phy.transport().fail_write = Some(REG_FPGA1_RF_MODE);
        assert!(phy.set_channel(11).is_err());
        assert!(matches!(phy.tx(&frame, TxRate::Ofdm6M), Err(PhyError::NotReady)));
        assert!(matches!(phy.rx(), Err(PhyError::NotReady)));
        phy.transport().fail_write = None;
        phy.set_channel(DEFAULT_CHANNEL).unwrap();
        phy.tx(&frame, TxRate::Ofdm6M).unwrap();
        assert!(phy.rx().unwrap().is_none());
    }

    #[test]
    fn unsupported_width_does_not_retune_or_write_registers() {
        let mut phy = open_mock();
        let writes = phy.transport().writes.len();
        for width in [ChannelWidth::Bw40, ChannelWidth::Bw80] {
            assert!(phy.set_channel_width(11, width).is_err());
            assert_eq!(phy.channel(), DEFAULT_CHANNEL);
            assert_eq!(phy.transport().writes.len(), writes);
        }
        phy.set_channel_width(11, ChannelWidth::Bw20).unwrap();
        assert_eq!(phy.channel(), 11);
        assert_eq!(phy.transport().get32(0x0840) & 0xFF, 11);
    }

    #[test]
    fn set_channel_and_mac_via_trait() {
        let mut phy = open_mock();
        phy.set_channel(11).unwrap();
        assert_eq!(phy.channel(), 11);
        assert_eq!(phy.transport().get32(0x0840) & 0xFF, 11);
        assert!(phy.set_channel(0).is_err());
        assert_eq!(phy.channel(), 11);

        phy.set_mac_addr([0xAA, 0xBB, 0xCC, 0xDD, 0xEE, 0xFF]).unwrap();
        assert_eq!(phy.mac_addr(), Some([0xAA, 0xBB, 0xCC, 0xDD, 0xEE, 0xFF]));
        assert_eq!(phy.transport().get32(REG_MACID), 0xDDCC_BBAA);
    }
}
