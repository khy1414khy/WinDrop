use awdl_core::{
    AWDL_BSSID, AWDL_CHANNEL, ActionFrame, ActionKind, ActionTx, Arpa, AwSchedule,
    ClockSynchronizer, DataFrame, ElectionParamsV2, PcapReplayPhy, SimPhy, SyncParams, TU_US,
    Tlv, build_addba_decline, detect_addba_request, encapsulate_ethernet,
};
use radio_phy::{ChannelWidth, PhyError, RadioPhy, TxRate};

const PEER: [u8; 6] = [2, 1, 2, 3, 4, 5];
const LOCAL: [u8; 6] = [2, 6, 7, 8, 9, 10];
const RATE: TxRate = TxRate::Ofdm6M;

fn ack(tag: u16) -> [u8; 10] {
    let mut frame = [0xd4, 0, 0, 0, 2, 0, 0, 0, 0, 0];
    frame[8..].copy_from_slice(&tag.to_le_bytes());
    frame
}

#[test]
fn sim_receives_on_channel_at_transmit_time() {
    let (mut a, mut b) = SimPhy::pair();
    assert!(b.rx().unwrap().is_none());
    b.set_channel(11).unwrap();
    a.tx(&ack(0), RATE).unwrap();
    a.set_channel_width(11, ChannelWidth::Bw40).unwrap();
    a.tx(&ack(1), RATE).unwrap();
    a.tx(&ack(2), RATE).unwrap();
    b.set_channel(AWDL_CHANNEL).unwrap();
    drop(a);
    assert!(matches!(b.tx(&ack(3), RATE), Err(PhyError::NotReady)));
    let first = b.rx().unwrap().unwrap();
    assert_eq!(first.rx_rate, None);
    assert_eq!(first.payload, ack(1));
    assert_eq!(first.channel, 11);
    let second = b.rx().unwrap().unwrap();
    assert_eq!(second.payload, ack(2));
    assert!(second.host_us > first.host_us);
    assert!(matches!(b.rx(), Err(PhyError::NotReady)));
}

#[test]
fn sim_validates_tuning_before_changing_channel() {
    use ChannelWidth::{Bw20, Bw40, Bw80};
    let (mut a, mut b) = SimPhy::pair();
    for channel in [44, 149] {
        a.set_channel(channel).unwrap();
        b.set_channel_width(channel, Bw80).unwrap();
        for invalid in [0, 38, 255] {
            assert!(matches!(
                a.set_channel(invalid),
                Err(PhyError::InvalidChannel(ch, Bw20)) if ch == invalid
            ));
        }
        for (invalid, width) in [(6, Bw80), (14, Bw40), (165, Bw80)] {
            assert!(matches!(
                b.set_channel_width(invalid, width),
                Err(PhyError::InvalidChannel(ch, w)) if (ch, w) == (invalid, width)
            ));
        }
        a.tx(&ack(1), RATE).unwrap();
        assert_eq!(b.rx().unwrap().unwrap().channel, channel);
    }
}

#[test]
fn sim_checks_frame_length_before_delivery() {
    let (mut a, mut b) = SimPhy::pair();
    // ACK, CTS, RTS, ATIM, data, QoS data, and four-address QoS data with HT Control.
    for (kind, flags, minimum) in [
        (0xd4, 0, 10), (0xc4, 0, 10), (0xb4, 0, 16), (0x90, 0, 24),
        (0x08, 0, 24), (0x88, 0, 26), (0x88, 0x83, 36),
    ] {
        let mut frame = vec![0; minimum];
        frame[..2].copy_from_slice(&[kind, flags]);
        assert!(matches!(
            a.tx(&frame[..minimum - 1], RATE),
            Err(PhyError::InvalidFrame(n)) if n == minimum - 1
        ));
        a.tx(&frame, RATE).unwrap();
        assert_eq!(b.rx().unwrap().unwrap().payload, frame);
    }
    let mut frame = vec![0; 2347];
    frame[0] = 0x08;
    a.tx(&frame[..2346], RATE).unwrap();
    assert_eq!(b.rx().unwrap().unwrap().payload, &frame[..2346]);
    for channel in [AWDL_CHANNEL, 11] {
        b.set_channel(channel).unwrap();
        for bytes in [&frame[..0], &frame[..9], &frame[..]] {
            assert!(matches!(a.tx(bytes, RATE), Err(PhyError::InvalidFrame(n)) if n == bytes.len()));
        }
        assert!(b.rx().unwrap().is_none());
    }
}

#[test]
fn sim_full_queue_preserves_fifo_and_allows_retry() {
    let (mut a, mut b) = SimPhy::pair();
    for tag in 0..256 {
        a.tx(&ack(tag), RATE).unwrap();
    }
    assert!(matches!(a.tx(&ack(256), RATE), Err(PhyError::Busy)));
    b.tx(&ack(900), RATE).unwrap();
    assert_eq!(a.rx().unwrap().unwrap().payload, ack(900));
    assert_eq!(b.rx().unwrap().unwrap().payload, ack(0));
    a.tx(&ack(256), RATE).unwrap();
    for tag in 1..=256 {
        assert_eq!(b.rx().unwrap().unwrap().payload, ack(tag));
    }
    assert!(b.rx().unwrap().is_none());
}

#[test]
fn master_sync_drives_window_and_slave_mif() {
    let (mut master, mut slave) = SimPhy::pair();
    slave.set_mac_addr(LOCAL).unwrap();
    let mut clock = ClockSynchronizer::new();
    let sync = SyncParams::channel_6(PEER, 12, 4);
    let election = ElectionParamsV2 { distance_to_master: 0, self_metric: 100, ..ElectionParamsV2::always_slave(PEER, 100, 7) };
    let mut psf = ActionFrame {
        kind: ActionKind::Psf, destination: [0xff; 6], source: PEER, compatibility_version: 0x10,
        tx: ActionTx { mac_sequence: 0, phy_tx_us: 0, target_tx_us: 0 },
        tlvs: vec![Tlv::SyncParams(sync), Tlv::ElectionParamsV2(election)],
    };
    master.tx(&psf.encode().unwrap(), RATE).unwrap();
    assert!(clock.observe_rx(&slave.rx().unwrap().unwrap()));
    psf.tx.mac_sequence += 1;
    master.tx(&psf.encode().unwrap(), RATE).unwrap();
    let rx = slave.rx().unwrap().unwrap();
    assert!(clock.observe_rx(&rx));
    let parsed = ActionFrame::parse(&rx.payload).unwrap();
    let [Tlv::SyncParams(sync), Tlv::ElectionParamsV2(election)] = parsed.tlvs.as_slice() else { panic!("missing sync or election") };
    let reference = clock.unwrap_tsf(rx.tsf_us).unwrap();
    let boundary = reference + 4 * TU_US;
    let window = AwSchedule::from_sync(reference, sync).unwrap().next_tx_window(boundary, 1).unwrap();
    assert_eq!(window.aw_sequence, 16);
    assert_eq!(clock.tsf_to_host(window.midpoint_tsf_us), Some(rx.host_us + 12 * TU_US));
    let mif = ActionFrame::always_slave(ActionKind::Mif, LOCAL,
        ActionTx { mac_sequence: 7, phy_tx_us: rx.tsf_us, target_tx_us: window.midpoint_tsf_us as u32 },
        sync, election, &Arpa::new("receiver.local.").unwrap()).unwrap();
    slave.tx(&mif.encode().unwrap(), RATE).unwrap();
    let reply = ActionFrame::parse(&master.rx().unwrap().unwrap().payload).unwrap();
    assert_eq!(reply, mif);
    assert!(reply.tlvs.contains(&Tlv::ElectionParamsV2(ElectionParamsV2::always_slave(PEER, 100, 7))));
}

#[test]
fn active_channel_slot_and_tx_counter_follow_extended_aw_boundaries() {
    let boundary = 100 * TU_US;
    let sync = SyncParams::channel_6(PEER, u16::MAX, 4);
    let schedule = AwSchedule::from_sync(boundary - 4 * TU_US, &sync).unwrap();

    assert_eq!(schedule.channel_slot_at(boundary - 17 * TU_US), 15);
    assert_eq!(schedule.aw_sequence_at(boundary - 1), u16::MAX);
    assert_eq!(schedule.channel_slot_at(boundary - 1), 15);
    assert_eq!(schedule.tx_down_counter_tu(boundary - 1), Some(1));
    assert!(schedule.current_tx_window(boundary - 1, 1).is_none());

    assert_eq!(schedule.aw_sequence_at(boundary), 0);
    assert_eq!(schedule.channel_slot_at(boundary), 0);
    assert_eq!(schedule.tx_down_counter_tu(boundary), Some(64));
    let tx = boundary + 17 * TU_US + 1;
    assert_eq!(schedule.current_tx_window(tx, 1).unwrap().aw_sequence, 1);
    assert_eq!(schedule.channel_slot_at(tx), 0);
    assert_eq!(schedule.tx_down_counter_tu(tx), Some(47));
    assert_eq!(schedule.channel_slot_at(boundary + 64 * TU_US), 1);
    assert_eq!(schedule.tx_down_counter_tu(boundary + 65 * TU_US), Some(63));
}

#[test]
fn channel_advertisements_round_trip_and_preserve_the_master_channel() {
    use awdl_core::{ChannelSequence, DataPathState};
    let master = SyncParams::for_channel_with_timing(PEER, 7, 9, 24, 2, 149);
    let seq = ChannelSequence::channel_149();
    assert_eq!(seq.slots, [[149, 0x80]; 16]);
    assert_eq!((master.master_channel, master.next_aw_channel), (149, 149));
    assert_eq!(master.channel_sequence.as_ref(), Some(&seq));
    let election = ElectionParamsV2::always_slave(PEER, 60, 7);
    let tx = ActionTx { mac_sequence: 1, phy_tx_us: 2, target_tx_us: 3 };
    let hostname = Arpa::new("receiver").unwrap();
    for kind in [ActionKind::Psf, ActionKind::Mif] {
        for (ch, class, map) in [(6, 0x51, 1), (44, 0x80, 2), (149, 0x80, 4)] {
            let frame = ActionFrame::always_slave_on_channel(kind, LOCAL, tx, &master, &election, &hostname, ch).unwrap();
            let parsed = ActionFrame::parse(&frame.encode().unwrap()).unwrap();
            let Tlv::SyncParams(sync) = &parsed.tlvs[0] else { panic!("missing sync") };
            assert_eq!((sync.master_channel, sync.next_aw_channel), (149, ch));
            assert_eq!((sync.aw_sequence, sync.tx_down_counter_tu, sync.aw_period_tu, sync.presence_mode), (7, 9, 24, 2));
            let sequence = ChannelSequence::for_channel(ch);
            assert_eq!(sequence.slots, [[ch, class]; 16]);
            assert_eq!(sync.channel_sequence.as_ref(), Some(&sequence));
            assert!(parsed.tlvs.contains(&Tlv::ChannelSequence(sequence)));
            let state = DataPathState { awdl_address: Some(LOCAL), ..DataPathState::for_channel(ch) };
            assert_eq!(state.social_channels, Some(map));
            assert!(parsed.tlvs.contains(&Tlv::DataPathState(state)));
            if ch == 6 {
                assert_eq!(parsed, ActionFrame::always_slave(kind, LOCAL, tx, &master, &election, &hostname).unwrap());
            }
        }
    }
}

#[test]
fn ethernet_ipv6_round_trip_removes_only_ethernet_padding() {
    let (mut a, mut b) = SimPhy::pair();
    let mut ethernet = [0; 60];
    ethernet[..6].copy_from_slice(&PEER);
    ethernet[6..12].copy_from_slice(&LOCAL);
    ethernet[12..16].copy_from_slice(&[0x86, 0xdd, 0x60, 0]);
    ethernet[19] = 3;
    ethernet[54..57].copy_from_slice(b"abc");
    ethernet[57..].fill(0xcc);
    let mut scratch = encapsulate_ethernet(&ethernet, 1, 2).unwrap();
    let storage = scratch.as_ptr();
    awdl_core::encapsulate_ethernet_into(&ethernet, 0x1234, 0xabcd, &mut scratch).unwrap();
    assert_eq!(scratch.as_ptr(), storage);
    a.tx(&scratch, RATE).unwrap();
    let rx = b.rx().unwrap().unwrap();
    let frame = DataFrame::parse(&rx.payload).unwrap();
    assert_eq!((frame.mac_sequence, frame.awdl_sequence), (0x234, 0xabcd));
    assert_eq!(frame.to_ethernet(), ethernet[..57]);
}

#[test]
fn addba_decline_returns_to_requester() {
    let (mut requester, mut responder) = SimPhy::pair();
    let mut bytes = vec![0xd0, 0, 0, 0];
    bytes.extend(LOCAL);
    bytes.extend(PEER);
    bytes.extend(AWDL_BSSID);
    bytes.extend([0, 0, 3, 0, 9, 0x97, 0xfc, 0x34, 0x12, 0x10, 0]);
    requester.tx(&bytes, RATE).unwrap();
    let rx = responder.rx().unwrap().unwrap();
    let request = detect_addba_request(&rx.payload).unwrap().unwrap();
    assert_eq!(request.destination, LOCAL);
    assert_eq!(request.tid(), 5);
    responder.tx(&build_addba_decline(&request, 4), RATE).unwrap();
    let reply = requester.rx().unwrap().unwrap().payload;
    assert_eq!(&reply[4..10], &PEER);
    assert_eq!(&reply[10..16], &LOCAL);
    assert_eq!(&reply[16..22], &AWDL_BSSID);
    assert_eq!(&reply[22..], &[0x40, 0, 3, 1, 9, 37, 0, 0x16, 0, 0x34, 0x12]);
    assert!(detect_addba_request(&reply).unwrap().is_none());

    // ADDBA Accept + DELBA + Compressed BAR + VHT 80MHz 2SS TLV round-trip
    let (accept, agreed_win) = awdl_core::build_addba_accept(&request, 5, 32, true);
    assert_eq!(agreed_win, 32);
    assert_eq!(&accept[24..29], &[3, 1, 9, 0, 0]); // Category 3, Action 1, Dialog 9, Status 0 (Success)
    let agreed_params = u16::from_le_bytes([accept[29], accept[30]]);
    assert_eq!(agreed_params & 1, 1, "A-MSDU in A-MPDU enabled");
    assert_eq!((agreed_params >> 1) & 1, 1, "Immediate BA policy");
    assert_eq!((agreed_params >> 2) & 0x0f, 5, "TID preserved");
    assert_eq!(agreed_params >> 6, 32, "window = 32");

    let mut delba = vec![0xd0, 0, 0, 0];
    delba.extend(LOCAL);
    delba.extend(PEER);
    delba.extend(AWDL_BSSID);
    delba.extend([0, 0, 3, 2]); // Category 3, Action 2 (DELBA)
    delba.extend(((5u16 << 12) | (1 << 11)).to_le_bytes()); // TID 5, initiator=1
    delba.extend(0u16.to_le_bytes());
    let parsed_delba = awdl_core::detect_delba(&delba).unwrap().unwrap();
    assert_eq!((parsed_delba.tid, parsed_delba.initiator), (5, true));

    let mut bar = vec![0x84, 0, 0, 0];
    bar.extend(LOCAL);
    bar.extend(PEER);
    bar.extend(((5u16 << 12) | (2 << 1)).to_le_bytes()); // TID 5, Compressed BAR
    bar.extend((1234u16 << 4).to_le_bytes()); // SSN 1234
    let parsed_bar = awdl_core::detect_bar(&bar).unwrap().unwrap();
    assert_eq!((parsed_bar.tid, parsed_bar.starting_sequence_number), (5, 1234));

    let master = SyncParams::for_channel_with_timing(PEER, 7, 9, 16, 4, 149);
    let election = ElectionParamsV2::always_slave(PEER, 60, 7);
    let tx = ActionTx { mac_sequence: 2, phy_tx_us: 10, target_tx_us: 10 };
    let vht_frame = ActionFrame::always_slave_with_caps(
        ActionKind::Mif, LOCAL, tx, &master, &election, &Arpa::new("receiver").unwrap(), 149, true,
    ).unwrap();
    let parsed_vht = ActionFrame::parse(&vht_frame.encode().unwrap()).unwrap();
    assert!(parsed_vht.tlvs.contains(&Tlv::HtCapabilities(awdl_core::HtCapabilities::high_throughput_2ss())));
    assert!(parsed_vht.tlvs.contains(&Tlv::VhtCapabilities(awdl_core::VhtCapabilities::vht80_2ss())));
}

fn capture(little: bool, nanos: bool, network: u32, packet: &[u8]) -> Vec<u8> {
    let word = if little { u32::to_le_bytes } else { u32::to_be_bytes };
    let magic = if nanos { 0xa1b23c4d } else { 0xa1b2c3d4 };
    let mut bytes = word(magic).to_vec();
    bytes.extend(if little { [2, 0, 4, 0] } else { [0, 2, 0, 4] });
    bytes.extend([0; 8]);
    bytes.extend(word(65535));
    bytes.extend(word(network));
    bytes.extend(word(2));
    bytes.extend(word(if nanos { 123_999 } else { 123 }));
    bytes.extend(word(packet.len() as u32));
    bytes.extend(word(packet.len() as u32));
    bytes.extend(packet);
    bytes
}

#[test]
fn classic_pcap_reads_all_four_magics_and_strips_declared_fcs() {
    for little in [false, true] {
        for nanos in [false, true] {
            let bytes = capture(little, nanos, 105 | (1 << 26) | (2 << 28), b"frameFCS!");
            let mut radio = PcapReplayPhy::from_reader(bytes.as_slice()).unwrap();
            radio.set_channel(11).unwrap();
            let rx = radio.rx().unwrap().unwrap();
            assert_eq!(rx.payload, b"frame");
            assert_eq!(rx.rx_rate, None);
            assert_eq!((rx.host_us, rx.tsf_us, rx.channel), (2_000_123, 2_000_123, 11));
            assert!(radio.rx().unwrap().is_none());
            assert!(radio.tx(b"frame", RATE).is_err());
        }
    }
}

#[test]
fn replay_file_reads_consecutive_packets_before_eof() {
    use std::fs::{self, File};
    use std::io::Write;

    let mut bytes = capture(true, false, 105, b"first");
    let mut second = capture(true, false, 105, b"second");
    second[28..32].copy_from_slice(&125_u32.to_le_bytes());
    bytes.extend_from_slice(&second[24..]);
    let path = std::env::temp_dir().join(format!("awdl-core-replay-{}.pcap", std::process::id()));
    File::create_new(&path).unwrap().write_all(&bytes).unwrap();
    let mut radio = PcapReplayPhy::open(&path).unwrap();
    let first = radio.rx().unwrap().unwrap();
    let second = radio.rx().unwrap().unwrap();
    let eof = radio.rx().unwrap();
    drop(radio);
    fs::remove_file(path).unwrap();
    assert_eq!(first.payload, b"first");
    assert_eq!(second.payload, b"second");
    assert_eq!(second.host_us - first.host_us, 2);
    assert!(eof.is_none());
}

#[test]
fn radiotap_reads_aligned_fields_and_unpads_qos_data() {
    let mut packet = vec![0, 0, 31, 0, 0x2b, 0, 0, 0x80];
    packet.extend([0; 8]); // extended bitmap and TSFT alignment
    packet.extend(0x1_23456789_u64.to_le_bytes());
    packet.extend([0x30, 0, 0x85, 0x09, 0, 0, 0xd3]); // flags, 2437 MHz, -45 dBm
    let mut mac = vec![0x88, 0];
    mac.resize(26, 0);
    packet.extend(&mac);
    packet.extend([0, 0, 42, 1, 2, 3, 4]);
    let bytes = capture(false, false, 127, &packet);
    let mut radio = PcapReplayPhy::from_reader(bytes.as_slice()).unwrap();
    let rx = radio.rx().unwrap().unwrap();
    mac.push(42);
    assert_eq!(rx.payload, mac);
    assert_eq!((rx.tsf_us, rx.channel, rx.rssi_dbm), (0x23456789, 6, -45));
}

#[test]
fn pcap_distinguishes_eof_from_malformed_records() {
    let bytes = capture(true, false, 105, b"frame");
    for cut in 0..bytes.len() {
        let opened = PcapReplayPhy::from_reader(&bytes[..cut]);
        if cut < 24 { assert!(opened.is_err()); continue; }
        let mut radio = opened.unwrap();
        if cut == 24 { assert!(radio.rx().unwrap().is_none()); }
        else { assert!(radio.rx().is_err()); }
    }
    let mut oversized = bytes.clone();
    oversized[32..40].fill(0xff);
    assert!(PcapReplayPhy::from_reader(oversized.as_slice()).unwrap().rx().is_err());
    assert!(PcapReplayPhy::from_reader(capture(true, false, 1, b"ethernet").as_slice()).is_err());
    let bad_bitmap = capture(true, false, 127, &[0, 0, 8, 0, 0, 0, 0, 0x80]);
    assert!(PcapReplayPhy::from_reader(bad_bitmap.as_slice()).unwrap().rx().is_err());
}

#[test]
fn amsdu_unpacks_multiple_subframes_and_channel_seq_handles_repeat_and_null() {
    use awdl_core::{ChannelSequence, decode_data_frames};

    let mut seq = ChannelSequence::channel_6();
    seq.slots = [
        [6, 0x51], [0, 0], [149, 0x80], [0, 0], [0, 0], [0, 0], [0, 0], [0, 0],
        [6, 0x51], [0, 0], [149, 0x80], [0, 0], [0, 0], [0, 0], [0, 0], [0, 0],
    ];
    // fill_channel == 0xFFFF (real iOS AWDL_CHANSEQ_FILL_REPEAT): zero slots inherit previous channel.
    assert_eq!(seq.resolved_channel(0), Some(6));
    assert_eq!(seq.resolved_channel(1), Some(6));
    assert_eq!(seq.resolved_channel(2), Some(149));
    assert_eq!(seq.resolved_channel(7), Some(149));
    assert_eq!(seq.resolved_channel(8), Some(6));
    assert_eq!(seq.resolved_channel(9), Some(6));
    assert_eq!(seq.resolved_channel(10), Some(149));

    // fill_channel == 0 (explicit CHAN_NULL): zero slots mean off-channel (None).
    seq.fill_channel = 0;
    assert_eq!(seq.resolved_channel(0), Some(6));
    assert_eq!(seq.resolved_channel(1), None);
    assert_eq!(seq.resolved_channel(2), Some(149));
    assert_eq!(seq.resolved_channel(3), None);
    assert_eq!(seq.resolved_channel(7), None);
    assert_eq!(seq.resolved_channel(8), Some(6));
    assert_eq!(seq.resolved_channel(9), None);
    assert_eq!(seq.resolved_channel(10), Some(149));

    // 2개 서브프레임이 묶인 QoS A-MSDU 생성
    let mut amsdu = vec![0x88, 0x00, 0x00, 0x00];
    amsdu.extend(LOCAL);
    amsdu.extend(PEER);
    amsdu.extend(AWDL_BSSID);
    amsdu.extend(0x0010u16.to_le_bytes());
    amsdu.extend([0x80, 0x00]); // QoS Control: A-MSDU present (bit 7)

    for (i, payload) in [b"hello".as_slice(), b"world!"].into_iter().enumerate() {
        let mut ipv6 = vec![0x60, 0, 0, 0];
        ipv6.extend((payload.len() as u16).to_be_bytes());
        ipv6.extend([17, 64]);
        ipv6.resize(40, i as u8);
        ipv6.extend_from_slice(payload);

        let mut sub_body = vec![0xaa, 0xaa, 0x03, 0x00, 0x17, 0xf2, 0x08, 0x00, 0x03, 0x04];
        sub_body.extend((i as u16).to_le_bytes());
        sub_body.extend([0, 0, 0x86, 0xdd]);
        sub_body.extend_from_slice(&ipv6);

        amsdu.extend(LOCAL);
        amsdu.extend(PEER);
        amsdu.extend((sub_body.len() as u16).to_be_bytes());
        amsdu.extend_from_slice(&sub_body);
        while (amsdu.len() - 26) % 4 != 0 {
            amsdu.push(0);
        }
    }

    let frames = decode_data_frames(&amsdu).unwrap();
    assert_eq!(frames.len(), 2);
    assert_eq!(&frames[0].2[14 + 40..], b"hello");
    assert_eq!(&frames[1].2[14 + 40..], b"world!");
}
