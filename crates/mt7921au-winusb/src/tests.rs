use super::*;
use nusb::descriptors::ConfigurationDescriptor;
use radio_phy::{ChannelWidth::*, TxRate::*};
use std::{
    collections::{HashMap, VecDeque},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

#[test]
fn matches_five_wlan_ids_only() {
    assert_eq!(
        MT7921AU_USB_IDS,
        &[
            (0xe8d, 0x7961),
            (0x846, 0x9060),
            (0x846, 0x9065),
            (0x3574, 0x6211),
            (0x35bc, 0x107)
        ]
    );
    for (vid, pid) in [(0xe8d, 0x7612), (0xe8d, 0x0608), (0x846, 0x7961)] {
        assert!(matches!(
            Mt7921auPhy::open_device_interface(vid, pid, None),
            Err(PhyError::Transport(_))
        ));
    }
}

fn config(interfaces: &[(u8, u8, &[u8])]) -> Vec<u8> {
    let mut b = vec![9, 2, 0, 0, interfaces.len() as u8, 1, 0, 0x80, 50];
    for &(num, class, eps) in interfaces {
        b.extend([9, 4, num, 0, eps.len() as u8, class, 255, 255, 0]);
        for &ep in eps {
            b.extend([7, 5, ep, 2, 0, 2, 0]);
        }
    }
    let len = (b.len() as u16).to_le_bytes();
    b[2..4].copy_from_slice(&len);
    b
}

#[test]
fn composite_if0_two_in_six_out_preserves_descriptor_order() {
    let b = config(&[
        (1, 0xe0, &[0x81, 2, 3]),
        (0, 255, &[0x84, 0x85, 8, 4, 5, 6, 7, 9]),
    ]);
    let cfg = ConfigurationDescriptor::new(&b).unwrap();
    let p = usb::select(cfg.clone(), None).unwrap();
    assert_eq!(
        (p.number, p.input, p.command, p.data),
        (0, vec![0x84, 0x85], 8, 4)
    );
    assert!(usb::select(cfg, Some(1)).is_err());
}

#[test]
fn single_in_two_out_supported_and_ambiguous_or_bad_descriptors_rejected() {
    let b = config(&[(2, 255, &[0x84, 8, 4]), (3, 255, &[0x81, 1, 2])]);
    let cfg = ConfigurationDescriptor::new(&b).unwrap();
    assert!(usb::select(cfg.clone(), None).is_err());
    assert_eq!(usb::select(cfg, Some(2)).unwrap().input, [0x84]);
    for eps in [
        &[0x80, 1, 2][..],
        &[0x84, 4, 4],
        &[0x84, 1],
        &[1, 2],
        &[0x84, 0, 2],
    ] {
        let b = config(&[(0, 255, eps)]);
        assert!(usb::select(ConfigurationDescriptor::new(&b).unwrap(), None).is_err());
    }
}

#[test]
fn bundled_patch_and_ram_regions_match_the_binary() {
    let p = firmware::patch(firmware::PATCH).unwrap();
    assert_eq!((firmware::PATCH.len(), p.len()), (92192, 1));
    assert_eq!(
        (p[0].addr, p[0].mode, p[0].bytes),
        (0x900000, 0x80000000, &firmware::PATCH[160..])
    );
    let (r, e) = firmware::ram(firmware::RAM).unwrap();
    assert_eq!((firmware::RAM.len(), e), (792036, 0x915000));
    assert_eq!(
        r.iter()
            .map(|v| (v.addr, v.bytes.len()))
            .collect::<Vec<_>>(),
        [
            (0x915000, 363536),
            (0x2015c00, 272400),
            (0x404400, 15376),
            (0xe0270000, 51920)
        ]
    );
    assert_eq!(r[3].bytes, &firmware::RAM[651312..703232]);
}

#[test]
fn malformed_firmware_is_rejected_before_io() {
    for n in [0, 32, 95, 96, 159, 92191] {
        assert!(firmware::patch(&firmware::PATCH[..n]).is_err());
    }
    for (p, v) in [
        (44, u32::MAX),
        (96, 3),
        (100, 80),
        (104, 40),
        (112, 0),
        (116, 0x03000000),
    ] {
        let mut b = firmware::PATCH.to_vec();
        b[p..p + 4].copy_from_slice(&v.to_be_bytes());
        assert!(firmware::patch(&b).is_err());
    }
    let mut b = firmware::RAM.to_vec();
    b[1] ^= 1;
    assert!(firmware::ram(&b).is_err());
    let n = b.len();
    put(&mut b, n - 236 + 20, u32::MAX);
    let crc = crc32fast::hash(&b[..n - 4]);
    put(&mut b, n - 4, crc);
    assert!(firmware::ram(&b).is_err());
}

#[test]
fn primary_and_center_channels_follow_each_bonded_block() {
    for (c, w, center) in [
        (1, Bw40, 3),
        (9, Bw40, 11),
        (13, Bw40, 11),
        (14, Bw20, 14),
        (36, Bw40, 38),
        (44, Bw40, 46),
        (48, Bw80, 42),
        (64, Bw80, 58),
        (100, Bw80, 106),
        (144, Bw80, 138),
        (149, Bw40, 151),
        (161, Bw80, 155),
        (165, Bw20, 165),
    ] {
        assert_eq!(wire::center(c, w).unwrap(), center);
    }
    for (c, w) in [(0, Bw20), (6, Bw80), (14, Bw40), (38, Bw20), (165, Bw80)] {
        assert!(matches!(
            wire::center(c, w),
            Err(PhyError::InvalidChannel(..))
        ));
    }
}

fn frame() -> Vec<u8> {
    let mut f = vec![0; 29];
    f[0] = 0xd0;
    f[4] = 0xff;
    f[22] = 0x30;
    f[23] = 0x12;
    f[24..].copy_from_slice(b"hello");
    f
}

#[test]
fn txd_encodes_usb_lengths_frame_sequence_rate_and_padding() {
    let f = frame();
    let b = wire::tx(&f, Ofdm6M, Bw20, 2).unwrap();
    assert_eq!(word(&b, 0), 93);
    let dw: [u32; 8] = std::array::from_fn(|i| word(&b, 4 + 4 * i));
    assert_eq!(dw, [0x0280_005d, 0x8002_6000, 0x8000_240d, 0x9123_7801,
                    0, 0, 0x004b_0004, 0]);
    assert_eq!(word(&b, 36), 13);
    assert_eq!(&b[68..97], f);
    assert_eq!(&b[97..], &[0; 7]);
    for (r, code) in [
        (Ofdm12M, 0x4a),
        (Ofdm24M, 0x49),
        (Ofdm54M, 0x4c),
        (HtMcs0, 0x80),
        (HtMcs7, 0x87),
    ] {
        assert_eq!(word(&wire::tx(&f, r, Bw20, 1).unwrap(), 28) >> 16, code);
    }
}

#[test]
fn discovery_tx_on_bw80_uses_fixed_primary_20mhz_and_preserves_mpdu() {
    for (fc, receiver, multicast) in [
        (0xd0, [0xff; 6], true),
        (0xd0, [0x02, 1, 2, 3, 4, 5], false),
        (0x08, [0x33, 0x33, 0, 0, 0, 0xfb], true),
    ] {
        let mut mpdu = frame();
        mpdu[0] = fc;
        mpdu[4..10].copy_from_slice(&receiver);
        let usb = wire::tx(&mpdu, Ofdm6M, Bw80, 2).unwrap();
        let txd = &usb[4..68];
        assert_eq!(word(txd, 8) & 0x8000_2000, if fc == 0x08 { 0x8000_0000 } else { 0x8000_2000 });
        assert_eq!((word(txd, 8) >> 10) & 1, u32::from(multicast));
        assert_eq!(word(txd, 12) & 1, u32::from(multicast));
        assert_eq!(word(txd, 24), 0x004b_0004);
        assert_eq!(&usb[68..68 + mpdu.len()], mpdu);
    }
}

#[test]
fn txd_checks_qos_header_and_ht_width() {
    let mut f = vec![0; 36];
    f[0] = 0x88;
    f[1] = 0x83;
    f[30] = 6;
    let r = Mcs {
        mcs: 7,
        width: Bw40,
        short_gi: true,
    };
    let b = wire::tx(&f, r, Bw80, 2).unwrap();
    assert_eq!(word(&b, 12), 0x8000_2028);
    assert_eq!((word(&b, 8) >> 20) & 7, 6);
    assert_eq!((word(&b, 8) >> 11) & 31, 18);
    assert_eq!(word(&b, 28), 0x00874005);
    assert!(wire::tx(&f, r, Bw20, 2).is_err());
    assert!(wire::tx(&f[..35], Ofdm6M, Bw20, 2).is_err());
    assert!(
        wire::tx(
            &f,
            Mcs {
                mcs: 8,
                width: Bw20,
                short_gi: false
            },
            Bw20,
            1
        )
        .is_err()
    );
}

fn rx_packet(ch: u8) -> Vec<u8> {
    let f = frame();
    let mut b = vec![0; 42 + f.len()];
    let n = b.len() as u32;
    put(&mut b, 0, 2 << 27 | n);
    put(&mut b, 4, 0x3000);
    put(&mut b, 8, 1 << 14);
    put(&mut b, 12, u32::from(ch) << 8);
    put(&mut b, 24, 0xfedcba98);
    put(&mut b, 32, 0x8b);
    put(&mut b, 36, 0xffff8c82);
    b[42..].copy_from_slice(&f);
    b.extend([0; 5]);
    b
}

#[test]
fn rxd_reads_tsf_rcpi_rate_and_original_channel_excluding_usb_pad() {
    let b = rx_packet(149);
    let f = wire::rx(&b, 17, 2).unwrap();
    assert_eq!(
        (
            f.payload, f.tsf_us, f.host_us, f.rssi_dbm, f.channel, f.rx_rate
        ),
        (frame(), 0xfedcba98, 17, -40, 149, Some(11))
    );
    assert_eq!(wire::rx(&b, 0, 1).unwrap().rssi_dbm, -45);
    for n in 0..71 {
        assert!(wire::rx(&b[..n], 0, 2).is_none());
    }
}

#[test]
fn native_qos_data_survives_translation_error_and_round_trips_through_tx() {
    // Base RXD captured from 0E8D:7961 on ch 6. Replace the MPDU, optional-group
    // contents, channel and length for deterministic AWDL mDNS query and TCP SYN cases.
    let base = [
        0x9a, 0x01, 0, 0x10, 0xff, 0xbb, 0, 0x80, 0x4f, 0xcd, 0, 0x02,
        6, 6, 0, 2, 0, 0, 0, 0xc0, 0, 0, 0x3a, 0,
    ];
    for (destination, ipv6) in [
        ([0x33, 0x33, 0, 0, 0, 0xfb], "60000000002d11fffe800000000000000000000000000001ff0200000000000000000000000000fb14e914e9002d7280000000000001000000000000085f61697264726f70045f746370056c6f63616c00000c0001"),
        ([2, 0, 0, 0, 0, 2], "6000000000140640fe800000000000000000000000000001fe800000000000000000000000000002c00022b8000000010000000050022000b0240000"),
    ] {
        let mut mpdu = vec![0x88, 0, 0, 0];
        mpdu.extend(destination);
        mpdu.extend([2, 0, 0, 0, 0, 1, 0, 0x25, 0, 0xff, 0x94, 0x73, 0x10, 0, 6, 0]);
        mpdu.extend([0xaa, 0xaa, 3, 0, 0x17, 0xf2, 8, 0, 3, 4, 1, 0, 0, 0, 0x86, 0xdd]);
        for i in (0..ipv6.len()).step_by(2) {
            mpdu.push(u8::from_str_radix(&ipv6[i..i + 2], 16).unwrap());
        }
        let mut usb = base.to_vec();
        usb[13] = 149;
        usb.resize(24 + 16 + 8 + 8 + 72 + 6, 0); // groups 1,2,3,5 and 3 pad words
        usb.extend_from_slice(&mpdu);
        let len = usb.len() as u16;
        usb[..2].copy_from_slice(&len.to_le_bytes());
        let rx = wire::rx(&usb, 0, 2).unwrap();
        assert_eq!(rx.payload, mpdu);
        assert_eq!(rx.channel, 149);
        usb[9] |= 0x20; // translated 802.3 must never enter the raw MPDU pipeline
        assert!(wire::rx(&usb, 0, 2).is_none());

        let tx = wire::tx(&mpdu, Ofdm6M, Bw80, 2).unwrap();
        assert_eq!((word(&tx, 8) >> 11) & 0x7f, (2 << 5) | 13);
        assert_eq!((word(&tx, 8) >> 20) & 7, 6);
        assert_eq!(word(&tx, 12) & 0x8000_2000, 0x8000_0000);
        assert_eq!(&tx[68..68 + mpdu.len()], mpdu);
    }
}

#[test]
fn rxd_groups_four_one_and_five_use_monitor_rcpi() {
    let mut b = rx_packet(6);
    b.splice(24..24, [0xaa; 32]);
    b.splice(72..72, [0; 72]);
    put(&mut b, 0, 2 << 27 | 175);
    put(&mut b, 4, 0xf800);
    put(&mut b, 96, 0x6464);
    let f = wire::rx(&b, 0, 2).unwrap();
    assert_eq!(
        (f.tsf_us, f.rssi_dbm, f.payload),
        (0xfedcba98, -60, frame())
    );
    for (i, mask) in [(4, 1 << 27), (8, 1 << 13), (8, 1 << 24)] {
        let mut bad = b.clone();
        let old = word(&bad, i);
        put(&mut bad, i, old | mask);
        assert!(wire::rx(&bad, 0, 2).is_none());
    }
}

#[derive(Default)]
struct Model {
    regs: HashMap<u32, u32>,
    controls: Vec<(u8, u8, u32)>,
    writes: Vec<(Out, Vec<u8>)>,
    incoming: VecDeque<Vec<u8>>,
    started: bool,
    skip_patch: bool,
    fail_scatter: bool,
    fail_cmd: bool,
    drop_reply: bool,
    /// Number of STA_REC_UPDATE commands seen, and the one (1-based) to reject.
    sta_recs: usize,
    fail_sta_rec: Option<usize>,
}
#[derive(Clone, Default)]
struct Mock(Arc<Mutex<Model>>);
fn event(eid: u8, seq: u8) -> Vec<u8> {
    let mut b = vec![0; 44];
    put(&mut b, 0, 7 << 27 | 44);
    b[28] = eid;
    b[29] = seq;
    b
}
impl Io for Mock {
    fn control(&mut self, k: u8, r: u8, v: u16, i: u16, b: &mut [u8]) -> Result<()> {
        let mut m = self.0.lock().unwrap();
        let addr = u32::from(v) << 16 | u32::from(i);
        m.controls.push((k, r, addr));
        match (k, r) {
            (0x5f, 4) => {
                assert_eq!((addr, b.len()), (1, 0));
                m.regs.insert(regs::CONN, 1);
            }
            (0xdf, 0x63) | (0xde, 1) => {
                let v = if addr == regs::CHIP {
                    0x7961
                } else {
                    *m.regs.get(&addr).unwrap_or(&0)
                };
                b.copy_from_slice(&v.to_le_bytes());
            }
            (0x5f, 0x66) | (0x5e, 2) => {
                m.regs.insert(addr, word(b, 0));
            }
            _ => panic!("incorrect vendor request"),
        }
        Ok(())
    }
    fn start_rx(&mut self) -> Result<()> {
        self.0.lock().unwrap().started = true;
        Ok(())
    }
    fn receive(&mut self, _: Duration) -> Result<Option<(Instant, Vec<u8>)>> {
        Ok(self
            .0
            .lock()
            .unwrap()
            .incoming
            .pop_front()
            .map(|b| (Instant::now(), b)))
    }
    fn send(&mut self, pipe: Out, b: &[u8]) -> Result<()> {
        let mut m = self.0.lock().unwrap();
        assert!(m.started);
        m.writes.push((pipe, b.to_vec()));
        if pipe == Out::Data {
            if m.fail_scatter {
                return Err(error("scatter failed"));
            }
            return Ok(());
        }
        let body = &b[4..4 + word(b, 0) as usize];
        assert_eq!(word(body, 0), 0x41000000 | body.len() as u32);
        assert_eq!(word(body, 4), 0x80010000);
        assert_eq!(body[37], 0xa0);
        assert!((1..=15).contains(&body[39]));
        if m.drop_reply {
            return Ok(());
        }
        let mut e = event(1, body[39]);
        if body[43] == 7 {
            e[36] = body[34];
            if body[34] == mcu::STA_REC_UPDATE {
                m.sta_recs += 1;
            }
            if m.fail_cmd || (body[34] == mcu::STA_REC_UPDATE && m.fail_sta_rec == Some(m.sta_recs)) {
                e[40] = 1;
            }
        } else {
            assert_eq!(body[35], 0x80);
            match body[36] {
                0x10 => {
                    e[28] = 4;
                    e[32] = match body[64] {
                        0 => 3,
                        _ if m.skip_patch => 1,
                        _ => 2,
                    };
                }
                2 => {
                    m.regs.insert(regs::CONN, 3);
                }
                1 | 5 | 7 => {}
                0x8a => {
                    e.truncate(36);
                    e[28] = 0xec;
                    e.extend([2, 0, 0, 0, 7, 0, 0, 0, 6, 0, 0, 0, 2, 1, 2, 3, 4, 5]);
                    e.extend([8, 0, 0, 0, 12, 0, 0, 0, 1, 1, 1, 2, 2, 0, 0, 0, 0, 0, 3, 1]);
                }
                0xed => {
                    e[28] = 0xed;
                    e[36] = body[41];
                }
                // Fire-and-forget CE commands: keep-awake, channel domain, per-rate TX power.
                0xca | 0x0a | 0x0f | 0x5d => return Ok(()),
                c => panic!("unexpected command {c:02x}"),
            }
        }
        let n = e.len() as u32;
        put(&mut e, 0, 7 << 27 | n);
        m.incoming.push_back(e);
        Ok(())
    }
}

#[test]
fn captured_ch1_qos_data_retains_native_header() {
    // Captured on 0E8D:7961. Addresses and encrypted body are zeroed.
    let usb = include_bytes!("../tests/fixtures/ch1-qos-rxd.bin");
    let frame = wire::rx(usb, 0, 2).unwrap();
    assert_eq!(frame.channel, 1);
    assert_eq!(&frame.payload[..2], &[0x88, 0x42]);
    assert_eq!(frame.payload, usb[134..]);
}

#[test]
fn mock_init_downloads_exact_firmware_then_configures_factory_mac() {
    let mock = Mock::default();
    mock.0.lock().unwrap().regs.insert(0x820c_d000, 1 << 19 | 1 << 15 | 1);
    let phy = Mt7921auPhy::initialize(Box::new(mock.clone())).unwrap();
    assert_eq!(
        (phy.mac_addr(), phy.channel(), phy.width()),
        ([2, 1, 2, 3, 4, 5], 6, Bw20)
    );
    let m = mock.0.lock().unwrap();
    assert_eq!(m.regs[&0x820c_d000], 1, "disable RX header translation and deaggregation");
    assert_eq!(m.regs[&regs::DL] & 8, 0);
    let mut sent = Vec::new();
    let mut regions = Vec::new();
    for (pipe, b) in &m.writes {
        if *pipe == Out::Data {
            let n = word(b, 0) as usize;
            assert!(n <= 4096);
            assert_eq!(b.len(), n.next_multiple_of(4) + 8);
            sent.extend_from_slice(&b[4..4 + n]);
        } else if matches!(b[40], 1 | 5) && b[42] == 3 {
            regions.push((word(b, 68), word(b, 72)));
        }
    }
    assert_eq!(
        regions,
        [
            (0x900000, 92032),
            (0x915000, 363536),
            (0x2015c00, 272400),
            (0x404400, 15376),
            (0xe0270000, 51920)
        ]
    );
    assert_eq!(
        sent,
        [&firmware::PATCH[160..], &firmware::RAM[..703232]].concat()
    );
    assert!(m.writes.iter().any(|(_, b)| b.len() >= 76
        && b[40] == 2
        && b[42] == 3
        && word(b, 68) == 1
        && word(b, 72) == 0x915000));
}

#[test]
fn channel_six_programs_both_band_encodings_and_decodes_beacon() {
    let mock = Mock::default();
    let mut phy = Mt7921auPhy::initialize(Box::new(mock.clone())).unwrap();
    phy.set_channel(149).unwrap();
    mock.0.lock().unwrap().writes.clear();
    phy.set_channel(6).unwrap();
    let mut m = mock.0.lock().unwrap();
    assert_eq!(&m.writes[0].1[68..79], &[6, 6, 0, 2, 2, 0, 0, 0, 0, 0, 0]);
    assert_eq!(&m.writes[1].1[68..79], &[6, 6, 0, 2, 3, 0, 0, 0, 0, 0, 0]);
    assert_eq!(&m.writes[2].1[62..69], &[1, 0, 6, 0, 6, 0, 1]);
    let mut packet = rx_packet(6);
    packet[42] = 0x80;
    put(&mut packet, 12, (1 << 20) | (6 << 8)); // RXD3 BEACON_MC and CH_FREQ
    m.incoming.push_back(packet);
    drop(m);
    let beacon = phy.rx().unwrap().unwrap();
    assert_eq!((beacon.channel, beacon.payload[0]), (6, 0x80));
}

#[test]
fn mock_failure_releases_semaphore_and_clears_download_mode() {
    let mock = Mock::default();
    mock.0.lock().unwrap().fail_scatter = true;
    assert!(Mt7921auPhy::initialize(Box::new(mock.clone())).is_err());
    let m = mock.0.lock().unwrap();
    assert_eq!(m.regs[&regs::DL] & 8, 0);
    let (_, last) = m.writes.last().unwrap();
    assert_eq!((last[40], word(last, 68)), (0x10, 0));
}

#[test]
fn mock_retune_preserves_queued_rx_and_transmits_raw_mpdu() {
    let mock = Mock::default();
    mock.0.lock().unwrap().skip_patch = true;
    let mut phy = Mt7921auPhy::initialize(Box::new(mock.clone())).unwrap();
    let mut m = mock.0.lock().unwrap();
    assert!(
        !m.writes
            .iter()
            .any(|(p, b)| *p == Out::Command && b[40] == 5 && b[42] == 3)
    );
    m.writes.clear();
    m.incoming.push_back(event(1, 0));
    m.incoming.push_back(rx_packet(6));
    drop(m);
    phy.set_channel_width(149, Bw80).unwrap();
    let rx = phy.rx().unwrap().unwrap();
    assert_eq!((rx.channel, rx.payload), (6, frame()));
    assert!(phy.rx().unwrap().is_none());
    phy.tx(&frame(), Ofdm24M).unwrap();
    let m = mock.0.lock().unwrap();
    assert_eq!(
        &m.writes[0].1[68..79],
        &[149, 155, 2, 2, 2, 0, 0, 0, 0, 0, 1]
    );
    assert_eq!(m.writes[1].1[72], 3);
    assert_eq!(&m.writes[2].1[62..69], &[2, 1, 149, 1, 155, 0, 1]);
    assert_eq!(m.writes[3].0, Out::Data);
    assert_eq!(&m.writes[3].1[68..97], frame());
}

#[test]
fn mock_checks_liveness_rejects_partial_tuning_and_timeout() {
    let mock = Mock::default();
    let mut phy = Mt7921auPhy::initialize(Box::new(mock.clone())).unwrap();
    phy.health_check().unwrap();
    assert!(phy.set_channel_width(6, Bw80).is_err());
    phy.health_check().unwrap();
    mock.0.lock().unwrap().fail_cmd = true;
    assert!(phy.set_channel(44).is_err());
    assert_eq!(phy.channel(), 6);
    assert!(matches!(phy.tx(&frame(), Ofdm6M), Err(PhyError::NotReady)));
    let mock = Mock::default();
    mock.0.lock().unwrap().drop_reply = true;
    assert!(Mt7921auPhy::initialize(Box::new(mock)).is_err());
}

#[test]
fn hardware_block_ack_capability_follows_opt_in() {
    let phy = Mt7921auPhy::initialize(Box::new(Mock::default())).unwrap();
    assert_eq!(phy.hw_ba, std::env::var_os("WINDROP_MT7921_HW_BA").is_some());
    assert_eq!(phy.capabilities().supports_hw_ba, phy.hw_ba);
}

#[test]
fn failed_retune_invalidates_tuning_for_rx_tx_and_health() {
    let mock = Mock::default();
    let mut phy = Mt7921auPhy::initialize(Box::new(mock.clone())).unwrap();
    mock.0.lock().unwrap().fail_cmd = true;
    assert!(phy.set_channel_width(149, Bw80).is_err());
    // The cached tuning must not advance and nothing may use the half-tuned radio.
    assert_eq!((phy.channel(), phy.width()), (6, Bw20));
    assert!(matches!(phy.rx(), Err(PhyError::NotReady)));
    assert!(matches!(phy.tx(&frame(), Ofdm6M), Err(PhyError::NotReady)));
    assert!(matches!(phy.health_check(), Err(PhyError::NotReady)));
    // Returning to the cached channel must not be short-circuited as "already tuned".
    mock.0.lock().unwrap().fail_cmd = false;
    assert!(matches!(phy.set_channel(6), Err(PhyError::NotReady)));
}

#[test]
fn tx_usb_frame_is_built_in_one_padded_buffer() {
    let packet = wire::tx(&frame(), Ofdm6M, Bw20, 2).unwrap();
    let n = word(&packet, 0) as usize;
    assert_eq!(n, 64 + frame().len());
    assert_eq!(packet.len(), 8 + n.next_multiple_of(4));
    assert_eq!(&packet[68..68 + frame().len()], frame());
    assert!(packet[4 + n..].iter().all(|&b| b == 0));
}

#[test]
fn mock_health_detects_stopped_firmware_and_mac_uses_acknowledged_address() {
    let mock = Mock::default();
    let mut phy = Mt7921auPhy::initialize(Box::new(mock.clone())).unwrap();
    assert!(phy.set_mac_addr([1; 6]).is_err());
    let new = [2, 4, 6, 8, 10, 12];
    phy.set_mac_addr(new).unwrap();
    let mut m = mock.0.lock().unwrap();
    assert_eq!(&m.writes[m.writes.len() - 2].1[62..68], &new);
    assert_eq!(phy.mac_addr(), new);
    m.regs.insert(regs::CONN, 1);
    drop(m);
    assert!(matches!(phy.health_check(), Err(PhyError::NotReady)));
}

#[cfg(windows)]
#[test]
#[ignore = "requires a WinUSB-bound MT7961; tests Ch 6 RX and TX submission"]
fn attached_winusb_descriptor_chip_id_and_radio() {
    use nusb::MaybeFuture;
    let info = nusb::list_devices()
        .wait()
        .unwrap()
        .find(|d| (d.vendor_id(), d.product_id()) == (0xe8d, 0x7961))
        .expect("0E8D:7961 not attached");
    let dev = info.open().wait().unwrap();
    let cfg = dev.active_configuration().unwrap();
    let p = usb::select(cfg.clone(), None).unwrap();
    let desc = cfg
        .interface_alt_settings()
        .find(|d| d.interface_number() == p.number && d.alternate_setting() == 0)
        .unwrap();
    let bulk: Vec<_> = desc
        .endpoints()
        .filter(|ep| ep.transfer_type() == nusb::descriptors::TransferType::Bulk)
        .map(|ep| ep.address())
        .collect();
    println!("0E8D:7961 IF{} bulk endpoints {:02X?}", p.number, bulk);
    let mut io = windows::WinUsb::open(info, Some(p.number)).unwrap();
    let chip = regs::read(&mut io, regs::CHIP).unwrap();
    println!("MT_HW_CHIPID {chip:#010x}");
    assert_eq!(chip & 0xffff, 0x7961);
    drop(io);
    for pass in 1..=2 {
        let mut phy = Mt7921auPhy::open_device_interface(0xe8d, 0x7961, Some(p.number)).unwrap();
        // Broadcast wildcard probe request with the factory source address and supported rates.
        let mut probe = vec![0; 24];
        probe[0] = 0x40;
        probe[4..10].fill(0xff);
        probe[10..16].copy_from_slice(&phy.mac_addr());
        probe[16..22].fill(0xff);
        probe.extend_from_slice(&[0, 0, 1, 4, 2, 4, 11, 22]);
        phy.tx(&probe, Ofdm6M).unwrap();
        let end = Instant::now() + Duration::from_secs(3);
        let mut count = 0;
        while Instant::now() < end {
            match phy.rx().unwrap() {
                Some(f) if f.channel == 6 => count += 1,
                None => std::thread::sleep(Duration::from_millis(1)),
                _ => (),
            }
        }
        phy.health_check().unwrap();
        println!("pass {pass}: TX bulk OUT complete, Ch 6 RX {count} frames / 3 s");
        assert!(count > 0, "no Ch 6 traffic observed");
    }
}

#[test]
fn warm_init_uses_uhw_reset_before_power_request() {
    let mock = Mock::default();
    {
        let mut m = mock.0.lock().unwrap();
        m.regs.insert(regs::CONN, 3);
        m.regs.insert(0x7400_0a20, 1 << 22);
    }
    Mt7921auPhy::initialize(Box::new(mock.clone())).unwrap();
    let m = mock.0.lock().unwrap();
    let power = m.controls.iter().position(|&c| c == (0x5f, 4, 1)).unwrap();
    assert_eq!(
        m.controls[..power]
            .iter()
            .filter(|&&c| c == (0x5e, 2, 0x7000_2600))
            .count(),
        2
    );
    assert_eq!(m.regs[&0x7000_2600] & 1, 0);
}

#[test]
fn mcu_wait_discards_stale_sequence_unsolicited_and_wrong_command() {
    let mock = Mock::default();
    let mut bus = Bus::new(Box::new(mock.clone()));
    let mut m = mock.0.lock().unwrap();
    m.started = true;
    m.drop_reply = true;
    let mut stale = event(1, 15);
    stale[36] = 1;
    stale[40] = 1;
    let mut unsolicited = event(1, 1);
    unsolicited[30] = 4;
    unsolicited[36] = 1;
    unsolicited[40] = 1;
    let mut other = event(1, 1);
    other[36] = 2;
    other[40] = 1;
    let mut ack = event(1, 1);
    ack[36] = 1;
    m.incoming.extend([stale, unsolicited, other, ack]);
    drop(m);
    assert!(bus.command(Cmd::Uni(1), &[]).unwrap().is_empty());
    let mut short = event(1, 2);
    put(&mut short, 0, 7 << 27 | 32);
    mock.0.lock().unwrap().incoming.push_back(short);
    assert!(bus.command(Cmd::Uni(1), &[]).is_err());
}

#[test]
fn set_chan_domain_uses_12_byte_header_followed_by_8_byte_entries() {
    let b = mcu::channel_domain();
    let (n2, n5) = (b[8] as usize, b[9] as usize);
    assert_eq!(n2, mcu::CHANNELS_2G.len());
    assert_eq!(b[10], 0, "n_6ch");
    assert_eq!(b.len(), 12 + 8 * (n2 + n5));
    assert_eq!(&b[..2], b"00");
    assert_eq!(b[12], mcu::CHANNELS_2G[0], "first channel entry at offset 12");
    assert_eq!(b[12 + 8 * n2], 36, "first 5 GHz entry follows the 2.4 GHz block");
}

// ---- Connac2 STA_REC_UPDATE, peer WCID table and hardware RX block-ack sessions ----

const PEER: [u8; 6] = [0x02, 0x11, 0x22, 0x33, 0x44, 0x55];

fn peer(n: u8) -> [u8; 6] {
    [0x02, 0xaa, 0, 0, 0, n]
}

fn full_sta() -> mcu::Sta {
    mcu::Sta {
        wcid: 5,
        mac: PEER,
        aid: 0x0123,
        qos: true,
        // LDPC_CODING set; A-MPDU factor 2 is raised by the VHT exponent 7 (bits 23..25).
        ht: Some(mcu::HtCaps { cap: 0x09ef, ampdu_factor: 2, ampdu_density: 6 }),
        vht: Some(mcu::VhtCaps { cap: 0x0380_0010, rx_mcs_map: 0xfffa, tx_mcs_map: 0xffea }),
    }
}

/// Payloads of every MCU_UNI_CMD_STA_REC_UPDATE written so far, without the 48-byte header.
fn sta_recs(mock: &Mock) -> Vec<Vec<u8>> {
    let m = mock.0.lock().unwrap();
    m.writes
        .iter()
        .filter(|(p, b)| *p == Out::Command && b[47] == 7 && b[38] == mcu::STA_REC_UPDATE)
        .map(|(_, b)| b[52..4 + word(b, 0) as usize].to_vec())
        .collect()
}

fn take_sta_recs(mock: &Mock) -> Vec<Vec<u8>> {
    let v = sta_recs(mock);
    mock.0.lock().unwrap().writes.clear();
    v
}

/// The three commands that create `mac` at `wcid` and start one session.
fn start_cmds(wcid: u16, mac: [u8; 6], tid: u8, s: mcu::RxBa) -> [Vec<u8>; 3] {
    [
        mcu::sta_rec_update(&ba::sta(wcid, mac), true),
        mcu::wtbl_rx_ba(wcid, mac, tid, s.win_size),
        mcu::sta_rec_rx_ba(wcid, tid, Some(s)),
    ]
}

fn stop_cmds(wcid: u16, mac: [u8; 6], tid: u8) -> [Vec<u8>; 2] {
    [mcu::wtbl_rx_ba(wcid, mac, tid, 0), mcu::sta_rec_rx_ba(wcid, tid, None)]
}

fn remove_cmd(wcid: u16, mac: [u8; 6]) -> Vec<u8> {
    mcu::sta_rec_update(&ba::sta(wcid, mac), false)
}

const BA64: mcu::RxBa = mcu::RxBa { ssn: 0x123, win_size: 64, amsdu: true };

#[test]
fn sta_rec_tags_and_operations_match_linux_enums() {
    assert_eq!(mcu::STA_REC_UPDATE, 0x03);
    assert_eq!(
        (mcu::STA_REC_BASIC, mcu::STA_REC_BA, mcu::STA_REC_HT, mcu::STA_REC_VHT, mcu::STA_REC_WTBL),
        (0x00, 0x06, 0x09, 0x0a, 0x0d)
    );
    assert_eq!(
        (mcu::WTBL_GENERIC, mcu::WTBL_RX, mcu::WTBL_HT, mcu::WTBL_VHT, mcu::WTBL_HDR_TRANS, mcu::WTBL_BA),
        (0, 1, 2, 3, 6, 8)
    );
    assert_eq!((mcu::WTBL_RESET_AND_SET, mcu::WTBL_SET, mcu::MT_BA_TYPE_RECIPIENT), (1, 2, 2));
    assert_eq!(
        (mcu::CONNECTION_INFRA_STA, mcu::CONN_STATE_DISCONNECT, mcu::CONN_STATE_PORT_SECURE),
        (0x0001_0001, 0, 2)
    );
}

#[test]
fn sta_rec_add_lays_out_basic_ht_vht_and_wtbl_reset_and_set() {
    let b = mcu::sta_rec_update(&full_sta(), true);
    assert_eq!(b.len(), 128);
    // sta_req_hdr: bss_idx, wlan_idx_lo, tlv_num = 4, is_tlv_append, muar_idx, wlan_idx_hi, rsv.
    assert_eq!(&b[..8], &[0, 5, 4, 0, 1, 0, 0, 0]);
    // STA_REC_BASIC: conn_type LE32, conn_state, qos, aid LE16, peer_addr, extra_info VER|NEW.
    assert_eq!(
        &b[8..28],
        &[0, 0, 20, 0, 0x01, 0x00, 0x01, 0x00, 2, 1, 0x23, 0x01, 0x02, 0x11, 0x22, 0x33, 0x44, 0x55, 3, 0]
    );
    // STA_REC_HT: ht_cap LE16, rsv.
    assert_eq!(&b[28..36], &[0x09, 0, 8, 0, 0xef, 0x09, 0, 0]);
    // STA_REC_VHT: vht_cap LE32, rx map LE16, tx map LE16, rts_bw_sig, rsv[3].
    assert_eq!(
        &b[36..52],
        &[0x0a, 0, 16, 0, 0x10, 0x00, 0x80, 0x03, 0xfa, 0xff, 0xea, 0xff, 0, 0, 0, 0]
    );
    // STA_REC_WTBL: len = TLV header + wtbl_req_hdr + 20 + 12 + 8 + 12 + 12.
    assert_eq!(&b[52..56], &[0x0d, 0, 76, 0]);
    // wtbl_req_hdr: wlan_idx_lo, WTBL_RESET_AND_SET, tlv_num = 5, wlan_idx_hi, rsv[3].
    assert_eq!(&b[56..64], &[5, 1, 5, 0, 0, 0, 0, 0]);
    // WTBL_GENERIC: peer_addr, muar_idx, skip_tx, cf_ack, qos, mesh, adm, partial_aid, baf_en, aad_om.
    assert_eq!(
        &b[64..84],
        &[0, 0, 20, 0, 0x02, 0x11, 0x22, 0x33, 0x44, 0x55, 0, 0, 0, 1, 0, 0, 0x23, 0x01, 0, 0]
    );
    // WTBL_RX: rcid, rca1, rca2, rv, rsv[4].
    assert_eq!(&b[84..96], &[1, 0, 12, 0, 0, 0, 1, 1, 0, 0, 0, 0]);
    // WTBL_HDR_TRANS: to_ds, from_ds, no_rx_trans, rsv.
    assert_eq!(&b[96..104], &[6, 0, 8, 0, 0, 1, 1, 0]);
    // WTBL_HT: ht, ldpc, af = max(HT factor, VHT exponent), mm, rsv[4].
    assert_eq!(&b[104..116], &[2, 0, 12, 0, 1, 1, 7, 6, 0, 0, 0, 0]);
    // WTBL_VHT: ldpc, dyn_bw, vht, txop_ps, rsv[4].
    assert_eq!(&b[116..128], &[3, 0, 12, 0, 1, 0, 1, 0, 0, 0, 0, 0]);
}

#[test]
fn sta_rec_without_ht_vht_and_with_wide_wcid_keeps_counts_and_lengths_consistent() {
    let mut sta = full_sta();
    sta.wcid = 0x305;
    sta.qos = false;
    sta.ht = None;
    sta.vht = None;
    let b = mcu::sta_rec_update(&sta, true);
    assert_eq!(b.len(), 8 + 20 + 4 + 8 + 20 + 12 + 8);
    assert_eq!(&b[..8], &[0, 5, 2, 0, 1, 0, 3, 0]);
    assert_eq!((b[17], &b[26..28]), (0, &[3, 0][..]));
    assert_eq!(&b[28..40], &[0x0d, 0, 52, 0, 5, 1, 3, 0, 3, 0, 0, 0]);
    assert_eq!((b[40], b[53], b[60], b[72]), (0, 0, 1, 6));
    // VHT alone adds no WTBL_HT; HT alone keeps its own A-MPDU factor and LDPC bit.
    sta.vht = full_sta().vht;
    let b = mcu::sta_rec_update(&sta, true);
    assert_eq!((b[2], b[28], b[46], b[50], b[96]), (3, 0x0a, 64, 4, 3));
    sta.vht = None;
    sta.ht = Some(mcu::HtCaps { cap: 0x09ee, ampdu_factor: 2, ampdu_density: 6 });
    let b = mcu::sta_rec_update(&sta, true);
    assert_eq!((b[2], b[28], b[38], b[42]), (3, 0x09, 64, 4));
    assert_eq!(&b[88..100], &[2, 0, 12, 0, 1, 0, 2, 6, 0, 0, 0, 0]);
}

#[test]
fn sta_rec_remove_sends_disconnected_basic_and_empty_wtbl_reset() {
    let b = mcu::sta_rec_update(&full_sta(), false);
    assert_eq!(b.len(), 40);
    assert_eq!(&b[..8], &[0, 5, 2, 0, 1, 0, 0, 0]);
    // conn_state DISCONNECT and extra_info VER only; no capability TLVs.
    assert_eq!(
        &b[8..28],
        &[0, 0, 20, 0, 0x01, 0x00, 0x01, 0x00, 0, 1, 0x23, 0x01, 0x02, 0x11, 0x22, 0x33, 0x44, 0x55, 1, 0]
    );
    assert_eq!(&b[28..40], &[0x0d, 0, 12, 0, 5, 1, 0, 0, 0, 0, 0, 0]);
}

#[test]
fn rx_ba_step_one_is_sta_rec_wtbl_set_wtbl_ba_for_start_and_stop() {
    let start = mcu::wtbl_rx_ba(5, PEER, 6, 0x0102);
    assert_eq!(start.len(), 48);
    assert_eq!(&start[..8], &[0, 5, 1, 0, 1, 0, 0, 0]);
    // STA_REC_WTBL: len = TLV header + wtbl_req_hdr + sizeof(struct wtbl_ba).
    assert_eq!(&start[8..12], &[0x0d, 0, 40, 0]);
    // wtbl_req_hdr: wlan_idx_lo, WTBL_SET, tlv_num = 1, wlan_idx_hi, rsv[3].
    assert_eq!(&start[12..20], &[5, 2, 1, 0, 0, 0, 0, 0]);
    // wtbl_ba: tid, ba_type RECIPIENT, rsv0[2], sn, ba_en, ba_winsize_idx, ba_winsize LE16,
    // peer_addr, rst_ba_tid, rst_ba_sel, rst_ba_sb, band_idx, rsv1[4].
    assert_eq!(
        &start[20..48],
        &[
            8, 0, 28, 0, 6, 2, 0, 0, 0, 0, 0, 0, 0x02, 0x01, 0x02, 0x11, 0x22, 0x33, 0x44, 0x55, 6, 0, 1,
            0, 0, 0, 0, 0
        ]
    );
    // Stop differs only in ba_winsize = 0.
    let stop = mcu::wtbl_rx_ba(5, PEER, 6, 0);
    assert_eq!((&stop[..32], &stop[34..]), (&start[..32], &start[34..]));
    assert_eq!(&stop[32..34], &[0, 0]);
    let wide = mcu::wtbl_rx_ba(0x305, PEER, 0, 64);
    assert_eq!((wide[1], wide[6], wide[12], wide[16], &wide[32..34]), (5, 3, 5, 3, &[64, 0][..]));
}

#[test]
fn rx_ba_step_two_is_sta_rec_ba_for_start_and_stop() {
    let s = mcu::RxBa { ssn: 0x0abc, win_size: 0x0102, amsdu: true };
    let start = mcu::sta_rec_rx_ba(5, 6, Some(s));
    assert_eq!(start.len(), 20);
    assert_eq!(&start[..8], &[0, 5, 1, 0, 1, 0, 0, 0]);
    // sta_rec_ba: tid, ba_type RECIPIENT, amsdu, ba_en = 1 << tid, ssn LE16, winsize LE16.
    assert_eq!(&start[8..20], &[6, 0, 12, 0, 6, 2, 1, 0x40, 0xbc, 0x0a, 0x02, 0x01]);
    let stop = mcu::sta_rec_rx_ba(5, 6, None);
    assert_eq!(&stop[..8], &start[..8]);
    assert_eq!(&stop[8..20], &[6, 0, 12, 0, 6, 2, 0, 0, 0, 0, 0, 0]);
    for tid in 0..=ba::MAX_TID {
        let b = mcu::sta_rec_rx_ba(1, tid, Some(mcu::RxBa { amsdu: false, ..s }));
        assert_eq!((b[12], b[14], b[15]), (tid, 0, 1 << tid));
    }
}

#[test]
fn peer_table_allocates_reuses_and_frees_bounded_wcids() {
    let mut t = ba::PeerTable::default();
    assert_eq!((t.len(), t.oldest(), t.wcid(PEER)), (0, None, None));
    for n in 0..ba::MAX_PEERS as u8 {
        assert_eq!(t.insert(peer(n)), Some(1 + u16::from(n)));
    }
    assert_eq!((t.len(), t.insert(PEER)), (16, None));
    assert_eq!(t.wcids(), (1..=16).collect::<Vec<u16>>());
    assert!(t.wcids().iter().all(|w| ![ba::RAW_TX_WCID, ba::BSS_WCID].contains(w)));
    assert_eq!((t.wcid(peer(7)), t.mac(8), t.mac(3)), (Some(8), Some(peer(7)), Some(peer(2))));
    // Using a peer makes it the most recent; the oldest untouched one is evicted first.
    assert_eq!(t.oldest(), Some(1));
    t.set_tid(1, 5, true);
    t.set_tid(1, 0, true);
    assert_eq!((t.oldest(), t.tids(1)), (Some(2), 0x21));
    t.set_tid(1, 5, false);
    assert_eq!(t.tids(1), 1);
    // A freed WCID is the next one handed out, with no stale session state.
    t.remove(1);
    t.remove(9);
    assert_eq!((t.len(), t.wcid(peer(0)), t.mac(1), t.tids(1)), (14, None, None, 0));
    assert_eq!((t.insert(PEER), t.tids(1), t.insert(peer(99))), (Some(1), 0, Some(9)));
}

#[test]
fn rx_ba_session_adds_the_peer_once_and_releases_it_with_its_last_tid() {
    let mock = Mock::default();
    let mut phy = Mt7921auPhy::initialize(Box::new(mock.clone())).unwrap();
    assert!(take_sta_recs(&mock).is_empty());
    phy.start_rx_ba_session(PEER, 3, 0x123, 64, true).unwrap();
    {
        // STA_REC_UPDATE is a UNI command (48-byte header, CID 3, option 7).
        let m = mock.0.lock().unwrap();
        assert_eq!(m.writes.len(), 3);
        assert!(m.writes.iter().all(|(p, b)| *p == Out::Command && b[38] == 3 && b[47] == 7));
    }
    assert_eq!(take_sta_recs(&mock), start_cmds(1, PEER, 3, BA64));
    // A second TID reuses the WCID without touching the station record.
    let s = mcu::RxBa { ssn: 0xfff, win_size: 1, amsdu: false };
    phy.start_rx_ba_session(PEER, 0, s.ssn, s.win_size, s.amsdu).unwrap();
    assert_eq!(take_sta_recs(&mock), start_cmds(1, PEER, 0, s)[1..]);
    phy.start_rx_ba_session(peer(1), 3, 0x123, 64, true).unwrap();
    assert_eq!(take_sta_recs(&mock), start_cmds(2, peer(1), 3, BA64));
    assert_eq!((phy.peers.len(), phy.peers.tids(1), phy.peers.tids(2)), (2, 9, 8));
    // Unknown peers and idle TIDs send nothing.
    phy.stop_rx_ba_session(peer(9), 3).unwrap();
    phy.stop_rx_ba_session(PEER, 5).unwrap();
    assert!(take_sta_recs(&mock).is_empty());
    phy.stop_rx_ba_session(PEER, 3).unwrap();
    assert_eq!(take_sta_recs(&mock), stop_cmds(1, PEER, 3));
    assert_eq!(phy.peers.wcid(PEER), Some(1));
    phy.stop_rx_ba_session(PEER, 0).unwrap();
    assert_eq!(take_sta_recs(&mock), [&stop_cmds(1, PEER, 0)[..], &[remove_cmd(1, PEER)]].concat());
    assert_eq!((phy.peers.len(), phy.peers.wcid(PEER)), (1, None));
    phy.stop_rx_ba_session(PEER, 0).unwrap();
    assert!(take_sta_recs(&mock).is_empty());
    // The freed WCID goes to the next new peer.
    phy.start_rx_ba_session(peer(2), 7, 0, 64, false).unwrap();
    assert_eq!(phy.peers.wcid(peer(2)), Some(1));
    assert_eq!(phy.capabilities().supports_hw_ba, phy.hw_ba);
    phy.tx(&frame(), Ofdm6M).unwrap();
}

#[test]
fn rx_ba_restart_of_an_active_tid_stops_the_old_session_first() {
    let mock = Mock::default();
    let mut phy = Mt7921auPhy::initialize(Box::new(mock.clone())).unwrap();
    phy.start_rx_ba_session(PEER, 3, 0x123, 64, true).unwrap();
    take_sta_recs(&mock);
    let s = mcu::RxBa { ssn: 0x800, win_size: 32, amsdu: false };
    phy.start_rx_ba_session(PEER, 3, s.ssn, s.win_size, s.amsdu).unwrap();
    assert_eq!(
        take_sta_recs(&mock),
        [&stop_cmds(1, PEER, 3)[..], &start_cmds(1, PEER, 3, s)[1..]].concat()
    );
    assert_eq!((phy.peers.len(), phy.peers.tids(1)), (1, 8));
}

#[test]
fn rx_ba_rejects_invalid_arguments_before_any_command() {
    let mock = Mock::default();
    let mut phy = Mt7921auPhy::initialize(Box::new(mock.clone())).unwrap();
    for mac in [[0; 6], [0xff; 6], [1, 0, 0x5e, 0, 0, 1]] {
        assert!(phy.start_rx_ba_session(mac, 0, 0, 64, false).is_err());
    }
    for (tid, ssn, win) in [(8, 0, 64), (0, 0x1000, 64), (0, 0, 0), (0, 0, 65)] {
        assert!(phy.start_rx_ba_session(PEER, tid, ssn, win, false).is_err());
    }
    assert!(phy.stop_rx_ba_session(PEER, 8).is_err());
    assert!(sta_recs(&mock).is_empty());
    assert_eq!(phy.peers.len(), 0);
}

#[test]
fn full_peer_table_evicts_the_least_recently_used_peer_and_reuses_its_wcid() {
    let mock = Mock::default();
    let mut phy = Mt7921auPhy::initialize(Box::new(mock.clone())).unwrap();
    phy.hw_ba = true;
    for n in 0..16 {
        phy.start_rx_ba_session(peer(n), 0, 0x123, 64, true).unwrap();
        assert_eq!(phy.peers.wcid(peer(n)), Some(1 + u16::from(n)));
        if n == 1 {
            phy.start_rx_ba_session(peer(1), 4, 0x123, 64, true).unwrap();
        }
    }
    // Peer 0 becomes the most recent, so peer 1 (WCID 2) with TIDs 0 and 4 is the oldest.
    phy.start_rx_ba_session(peer(0), 6, 0x123, 64, true).unwrap();
    for b in take_sta_recs(&mock) {
        // No command ever addresses the raw TX WCID 0 or the broadcast WCID 19.
        assert!((1..=16).contains(&b[1]) && b[6] == 0);
    }
    assert!(phy.start_rx_ba(peer(16), 0, 0x123, 64, true).is_err());
    assert!(take_sta_recs(&mock).is_empty());
    phy.start_rx_ba_session(peer(16), 0, 0x123, 64, true).unwrap();
    assert_eq!(
        take_sta_recs(&mock),
        [
            &stop_cmds(2, peer(1), 0)[..],
            &stop_cmds(2, peer(1), 4),
            &[remove_cmd(2, peer(1))],
            &start_cmds(2, peer(16), 0, BA64),
        ]
        .concat()
    );
    assert_eq!((phy.peers.len(), phy.peers.wcid(peer(1))), (16, None));
    assert_eq!((phy.peers.wcid(peer(16)), phy.peers.tids(2), phy.peers.tids(1)), (Some(2), 1, 0x41));
    // Stopping a session of the evicted peer is a no-op; it can come back by evicting peer 2.
    phy.stop_rx_ba_session(peer(1), 4).unwrap();
    assert!(take_sta_recs(&mock).is_empty());
    phy.start_rx_ba_session(peer(1), 4, 0x123, 64, true).unwrap();
    assert_eq!((phy.peers.wcid(peer(1)), phy.peers.wcid(peer(2))), (Some(3), None));
}

#[test]
fn failed_rx_ba_commands_roll_back_the_session_and_free_the_wcid() {
    let mock = Mock::default();
    let mut phy = Mt7921auPhy::initialize(Box::new(mock.clone())).unwrap();
    // The station record itself is rejected: nothing else is sent.
    mock.0.lock().unwrap().fail_sta_rec = Some(1);
    assert!(phy.start_rx_ba_session(PEER, 3, 0x123, 64, true).is_err());
    assert_eq!(take_sta_recs(&mock), start_cmds(1, PEER, 3, BA64)[..1]);
    assert_eq!(phy.peers.len(), 0);
    // STA_REC_BA is rejected after WTBL_BA was accepted: the session is stopped again and
    // the new peer removed.
    mock.0.lock().unwrap().fail_sta_rec = Some(4);
    assert!(phy.start_rx_ba_session(PEER, 3, 0x123, 64, true).is_err());
    assert_eq!(
        take_sta_recs(&mock),
        [&start_cmds(1, PEER, 3, BA64)[..], &stop_cmds(1, PEER, 3), &[remove_cmd(1, PEER)]].concat()
    );
    assert_eq!(phy.peers.len(), 0);
    // A peer with another live session keeps it and its WCID.
    phy.start_rx_ba_session(PEER, 0, 0x123, 64, true).unwrap();
    take_sta_recs(&mock);
    let seen = mock.0.lock().unwrap().sta_recs;
    mock.0.lock().unwrap().fail_sta_rec = Some(seen + 1);
    assert!(phy.start_rx_ba_session(PEER, 3, 0x123, 64, true).is_err());
    assert_eq!(
        take_sta_recs(&mock),
        [&start_cmds(1, PEER, 3, BA64)[1..2], &stop_cmds(1, PEER, 3)].concat()
    );
    assert_eq!((phy.peers.wcid(PEER), phy.peers.tids(1)), (Some(1), 1));
    // A rejected stop is reported, yet the last session still releases the peer.
    mock.0.lock().unwrap().fail_sta_rec = Some(seen + 4);
    assert!(phy.stop_rx_ba_session(PEER, 0).is_err());
    assert_eq!(take_sta_recs(&mock), [&stop_cmds(1, PEER, 0)[..1], &[remove_cmd(1, PEER)]].concat());
    assert_eq!(phy.peers.len(), 0);
    // BA failures never invalidate the radio itself.
    phy.tx(&frame(), Ofdm6M).unwrap();
    phy.health_check().unwrap();
}

#[test]
fn drop_and_mac_change_tear_down_every_session_and_station_record() {
    let teardown = || {
        [
            &stop_cmds(1, PEER, 0)[..],
            &stop_cmds(1, PEER, 5),
            &[remove_cmd(1, PEER)],
            &stop_cmds(2, peer(1), 7),
            &[remove_cmd(2, peer(1))],
        ]
        .concat()
    };
    let start = |phy: &mut Mt7921auPhy, mock: &Mock| {
        phy.start_rx_ba_session(PEER, 5, 0x123, 64, true).unwrap();
        phy.start_rx_ba_session(peer(1), 7, 0x123, 64, true).unwrap();
        phy.start_rx_ba_session(PEER, 0, 0x123, 64, true).unwrap();
        take_sta_recs(mock);
    };
    let mock = Mock::default();
    let mut phy = Mt7921auPhy::initialize(Box::new(mock.clone())).unwrap();
    start(&mut phy, &mock);
    drop(phy);
    assert_eq!(sta_recs(&mock), teardown());
    assert_eq!(mock.0.lock().unwrap().writes.len(), 8);

    // A new receiver address ends all agreements before DEV_INFO/BSS_INFO are rewritten.
    let mock = Mock::default();
    let mut phy = Mt7921auPhy::initialize(Box::new(mock.clone())).unwrap();
    start(&mut phy, &mock);
    phy.set_mac_addr([2, 4, 6, 8, 10, 12]).unwrap();
    assert_eq!(phy.peers.len(), 0);
    {
        let m = mock.0.lock().unwrap();
        let cids: Vec<u8> = m.writes.iter().map(|(_, b)| b[38]).collect();
        assert_eq!(cids, [3, 3, 3, 3, 3, 3, 3, 3, 1, 2]);
    }
    assert_eq!(take_sta_recs(&mock), teardown());
    drop(phy);
    assert!(mock.0.lock().unwrap().writes.is_empty());

    // A radio that is no longer ready is left to the transport reset.
    let mock = Mock::default();
    let mut phy = Mt7921auPhy::initialize(Box::new(mock.clone())).unwrap();
    start(&mut phy, &mock);
    mock.0.lock().unwrap().fail_cmd = true;
    assert!(phy.set_channel(44).is_err());
    assert!(matches!(phy.start_rx_ba_session(peer(2), 0, 0, 64, false), Err(PhyError::NotReady)));
    assert!(matches!(phy.stop_rx_ba_session(PEER, 0), Err(PhyError::NotReady)));
    mock.0.lock().unwrap().writes.clear();
    drop(phy);
    assert!(mock.0.lock().unwrap().writes.is_empty());
}

#[test]
fn radio_phy_conformance_with_and_without_hardware_block_ack() {
    for hw_ba in [false, true] {
        let mock = Mock::default();
        let mut phy = Mt7921auPhy::initialize(Box::new(mock.clone())).unwrap();
        phy.hw_ba = hw_ba;
        take_sta_recs(&mock);
        radio_phy::conformance::assert_driver_conformance(&mut phy);
        assert_eq!(phy.peers.len(), 0);
        // Without the opt-in, the rejected ADDBA must not create a station record.
        assert_eq!(!take_sta_recs(&mock).is_empty(), hw_ba);
    }
}

#[test]
fn unadvertised_block_ack_is_unsupported_and_sends_nothing() {
    let mock = Mock::default();
    let mut phy = Mt7921auPhy::initialize(Box::new(mock.clone())).unwrap();
    phy.hw_ba = false;
    mock.0.lock().unwrap().writes.clear();
    assert!(matches!(phy.start_rx_ba(PEER, 0, 0x123, 64, true), Err(PhyError::Unsupported)));
    assert!(mock.0.lock().unwrap().writes.is_empty());
    assert_eq!(phy.peers.len(), 0);
}
