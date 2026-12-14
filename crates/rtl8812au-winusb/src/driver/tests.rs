use super::*;
use crate::{
    io::mock::{MockDevice, put32},
    regs::*,
};
use ChannelWidth::{Bw20, Bw40, Bw80};
use Chip::{Rtl8812au, Rtl8821au};

const FACTORY: [u8; 6] = [2, 0xe0, 0x4c, 1, 2, 3];
#[test]
#[ignore]
fn local_8812au_readback() {
    use crate::io::BulkIo;
    let mut p = Rtl8812auPhy::open_device_interface(0x0bda, 0x8812, Some(0), PhyConfig {
        width: Bw80, ..Default::default()
    }).unwrap();
    p.health_check().unwrap();
    println!("USB {:?} {} OUT, cut {} rfe {} paths {} amps {:#x} types {:?}, xtal {} swing {:?}",
        p.io.usb_speed(), p.io.bulk_out_count(), p.board.cut, p.board.rfe, p.board.paths,
        p.board.amps, p.board.types, p.board.xtal, p.board.swing);
    for a in [0x100,0x104,0x10c,0x200,0x204,0x208,0x20c,0x214,0x418,0x420,0x428,0x430,0x434,0x438,0x43c,
        0x440,0x480,0x484,0x4c4,0x4c8,0x508,0x514,0x518,0x520,0x604,0x608,0x638,0x63c,0x640,0x668,
        0x808,0x80c,0x82c,0x838,0x8ac,0xc04,0xc10,0xc24,0xc28,0xc50,0xcb0,0xcb4,0xe04,0xe10,0xe24,0xe28,0xe50,0xeb0,0xeb4] {
        println!("{a:04x} = {:08x}",p.io.read32(a).unwrap());
    }
    println!("{:?}", p.diag_summary());
}
fn mock(chip: Chip, antenna: u8, mode: u8) -> MockDevice {
    let mut io = MockDevice::new();
    io.set32(6, 2);
    let mut logical = [0xff; 512];
    logical[..2].copy_from_slice(&[0x29, 0x81]);
    let mac = if chip == Rtl8812au { 0xd7 } else { 0x107 };
    logical[mac..mac + 6].copy_from_slice(&FACTORY);
    logical[16..100].fill(0x20);
    logical[0xca] = 2;
    let mut raw = Vec::new();
    for (block, data) in logical.as_chunks::<8>().0.iter().enumerate() {
        if *data == [0xff; 8] {
            continue;
        }
        if block < 16 {
            raw.push((block << 4) as u8);
        } else {
            raw.extend([((block as u8 & 7) << 5) | 15, (block as u8 >> 3) << 4]);
        }
        raw.extend_from_slice(data);
    }
    raw.resize(1024, 0xff);
    raw[1019] = antenna;
    raw[1021] = mode;
    let size = chip.firmware().len() - 32;
    let mut written = 0;
    io.hook = Some(Box::new(move |mem, rx, reg, data| match reg {
        0x1cc => {
            mem.insert(reg, 0);
        }
        0x1d0 if data[0] == 0x45 => {
            let mut event = vec![0u8; 26];
            event[0] = 2;
            event[11] = 0x10;
            event[24] = 0x11;
            rx.push_back(event);
        }
        0xcb8 | 0xeb8 if chip == Rtl8812au && data.len() == 4 => {
            let report = if reg == 0xcb8 { 0xd00 } else { 0xd40 };
            let coefficient = match data[3] {
                2 | 6 => 0x204,
                4 | 8 => 0x7fe,
                _ => 0,
            };
            put32(mem, report, 1 << 10 | coefficient << 16);
        }
        5 => {
            *mem.get_mut(&5).unwrap() &= !3;
        }
        REG_LLT_INIT => put32(mem, reg, 0),
        0x30 if data.len() == 4 => {
            let ctl = u32::from_le_bytes(data.try_into().unwrap());
            let address = ((ctl >> 8) & 1023) as usize;
            put32(
                mem,
                reg,
                (ctl & !255) | 0x80000000 | u32::from(raw[address]),
            );
        }
        0x1000..=0x1fff if mem.get(&0x80).copied().unwrap_or(0) & 1 != 0 => {
            written += data.len();
            if written == size {
                *mem.entry(0x80).or_default() |= 4;
            }
        }
        0x80 if written == 0 && data[0] & 1 != 0 => {
            *mem.get_mut(&0x80).unwrap() &= !4;
        }
        3 if data[0] & 4 != 0 && mem.get(&0x80).is_some_and(|v| v & 2 != 0) && written == size => {
            mem.insert(0x80, firmware::READY);
        }
        _ => (),
    }));
    io
}
fn phy(chip: Chip) -> Rtl8812auPhy<MockDevice> {
    Rtl8812auPhy::with_transport(mock(chip, 0xff, 0xff), chip, PhyConfig::default()).unwrap()
}
#[test]
fn init_both_families_uploads_exact_ram_and_programs_queues_mac_bb_rf() {
    for (chip, paths, boundary) in [(Rtl8821au, 1, 248), (Rtl8812au, 2, 247)] {
        let mut p = phy(chip);
        assert_eq!(
            (p.chip(), p.rf_paths(), p.mac_addr()),
            (chip, paths, FACTORY)
        );
        assert!(!p.capabilities().supports_hw_ba);
        assert_eq!(p.capabilities().max_tx_rate, (chip == Rtl8812au).then_some(TxRate::Ofdm24M));
        assert_eq!(p.outbound_tcp_segment_limit(), (chip == Rtl8812au).then_some(32));
        assert_eq!(p.io.get16(REG_RETRY_LIMIT), 0x0707);
        assert_eq!(p.io.get32(REG_EDCA_BE_PARAM), if chip == Rtl8812au { 0x642b } else { 0xa42b });
        assert_eq!(p.io.get32(REG_EDCA_BK_PARAM), 0xa44f);
        assert_eq!(p.io.get32(REG_EDCA_VI_PARAM), 0x005ea324);
        assert_eq!(p.io.get32(REG_EDCA_VO_PARAM), 0x002fa226);
        assert_ne!(p.io.get16(REG_TXDMA_OFFSET_CHK) & (1 << 9), 0);
        let rts_limits = if chip == Rtl8812au { 0x08ff } else { 0xff3f };
        assert_eq!(p.io.get16(0x04c8), rts_limits);
        assert_eq!(p.io.get32(REG_RCR), 0x9000780f);
        assert_eq!(p.io.get16(REG_RXFLTMAP0) & (1 << 13), 1 << 13);
        assert_eq!(p.io.get32(REG_MAR), u32::MAX);
        assert_eq!(p.io.get32(REG_MAR + 4), u32::MAX);
        assert_eq!(p.io.get16(REG_CR) & 0x6ff, 0x6ff);
        assert_eq!(p.io.get8(REG_TRXFF_BNDY), boundary);
        assert_eq!(p.io.get32(0x610), 0x014ce002);
        assert_eq!(p.io.writes_to(REG_LLT_INIT).len(), 256);
        assert!(p.io.writes_to(REG_LSSI_WRITE_A).len() > 100);
        assert_eq!(p.io.writes_to(REG_LSSI_WRITE_B).len() > 100, paths == 2);
        let mut body = Vec::new();
        let mut page = 0;
        for (addr, bytes) in &p.io.writes {
            if *addr == 0x82 {
                page = usize::from(bytes[0] & 7);
            }
            if (0x1000..0x2000).contains(addr) {
                assert_eq!(page * 4096 + usize::from(*addr - 0x1000), body.len());
                assert!(matches!(bytes.len(), 1 | 8 | 196));
                body.extend_from_slice(bytes);
            }
        }
        assert_eq!(body, &chip.firmware()[32..]);
        p.health_check().unwrap();
        p.io.set32(firmware::MCUFW, u32::MAX);
        assert!(matches!(p.health_check(), Err(PhyError::NotReady)));
    }
}
#[test]
fn efuse_can_reduce_paths_or_width_without_changing_chip_or_firmware() {
    let p = Rtl8812auPhy::with_transport(mock(Rtl8812au, 2, 0), Rtl8812au, PhyConfig::default())
        .unwrap();
    assert_eq!((p.chip(), p.rf_paths()), (Rtl8812au, 1));
    assert_eq!(p.io.writes_to(REG_LSSI_WRITE_B), [vec![0; 4]]);
    let mut p =
        Rtl8812auPhy::with_transport(mock(Rtl8812au, 0x40, 8), Rtl8812au, PhyConfig::default())
            .unwrap();
    assert_eq!(p.rf_paths(), 2);
    assert_eq!(p.capabilities().max_width, Bw40);
    let before = p.io.writes.len();
    assert!(matches!(
        p.set_channel_width(44, Bw80),
        Err(PhyError::InvalidChannel(44, Bw80))
    ));
    assert_eq!(p.io.writes.len(), before);
}
#[test]
fn channel_plan_reaches_each_rf_path_and_uses_the_correct_primary_subchannel() {
    for chip in [Rtl8812au, Rtl8821au] {
        let mut p = phy(chip);
        for (primary, width, center, sc, rf_bw) in [
            (1, Bw40, 3, 2, 1),
            (13, Bw40, 11, 1, 1),
            (14, Bw20, 14, 0, 3),
            (36, Bw80, 42, 0xa4, 0),
            (40, Bw80, 42, 0xa2, 0),
            (44, Bw80, 42, 0x91, 0),
            (48, Bw80, 42, 0x93, 0),
            (144, Bw40, 142, 1, 1),
            (161, Bw80, 155, 0x93, 0),
            (165, Bw20, 165, 0, 3),
        ] {
            p.set_channel_width(primary, width).unwrap();
            assert_eq!(p.io.get8(REG_DATA_SC), sc);
            for port in [REG_LSSI_WRITE_A, REG_LSSI_WRITE_B]
                .into_iter()
                .take(p.rf_paths() as usize)
            {
                let cfg = p.io.get32(port);
                assert_eq!(
                    (cfg >> 20, cfg & 255, (cfg >> 10) & 3),
                    (0x18, center, rf_bw)
                );
            }
        }
        for (ch, w) in [(6, Bw80), (14, Bw40), (38, Bw20), (165, Bw80), (255, Bw20)] {
            let before = p.io.writes.len();
            assert!(matches!(
                p.set_channel_width(ch, w),
                Err(PhyError::InvalidChannel(..))
            ));
            assert_eq!(p.io.writes.len(), before);
        }
    }
}
#[test]
fn retune_failure_blocks_traffic_until_full_reprogramming() {
    let mut p = phy(Rtl8821au);
    p.io.set32(REG_SI_READ_A, u32::MAX);
    p.io.set32(REG_PI_READ_A, u32::MAX);
    assert!(p.set_channel(6).is_err());
    assert!(matches!(
        p.tx(&[0; 24], TxRate::Ofdm6M),
        Err(PhyError::NotReady)
    ));
    assert!(matches!(p.rx(), Err(PhyError::NotReady)));
    p.io.set32(REG_SI_READ_A, 0);
    p.io.set32(REG_PI_READ_A, 0);
    p.set_channel(149).unwrap();
    p.health_check().unwrap();
}
#[test]
fn invalid_width_requires_reprogramming_the_cached_channel() {
    for chip in [Rtl8812au, Rtl8821au] {
        let mut p = phy(chip);
        p.set_channel_width(44, Bw80).unwrap();
        assert!(p.set_channel_width(6, Bw80).is_err());
        assert!(matches!(p.rx(), Err(PhyError::NotReady)));
        p.io.writes.clear();
        p.set_channel_width(44, Bw80).unwrap();
        assert_eq!(p.io.writes_to(REG_DATA_SC), [vec![0x91]]);
        assert!(!p.io.writes_to(REG_LSSI_WRITE_A).is_empty());
        assert_eq!(!p.io.writes_to(REG_LSSI_WRITE_B).is_empty(), chip == Rtl8812au);
    }
}

#[test]
fn unicast_descriptor_data_rates() {
    let mut frame = [0; 24];
    frame[0] = 0x08;
    for chip in [Rtl8812au, Rtl8821au] {
        let mut p = phy(chip);
        let ht = (0..=7).map(|mcs| (TxRate::Mcs { mcs, width: Bw20, short_gi: false }, 0x0c + mcs));
        for (rate, expected) in [(TxRate::Ofdm24M, 0x08), (TxRate::Ofdm54M, 0x0b),
                                  (TxRate::HtMcs0, 0x0c), (TxRate::HtMcs7, 0x13)].into_iter().chain(ht) {
            p.tx(&frame, rate).unwrap();
            assert_eq!(p.io.tx.last().unwrap().1[16] & 0x7f, expected);
        }
    }
}

#[test]
fn tx_descriptor_preserves_mpdu_rate_sequence_queue_and_checksum() {
    let mut frame = [0u8; 26];
    frame[0] = 0x88;
    frame[4] = 0xff;
    frame[22..24].copy_from_slice(&0xa120u16.to_le_bytes());
    frame[24] = 6;
    let rate = TxRate::Mcs {
        mcs: 15,
        width: Bw40,
        short_gi: true,
    };
    let mut p = phy(Rtl8812au);
    assert!(p.tx(&frame, rate).is_err());
    p.set_channel_width(44, Bw80).unwrap();
    p.tx(&frame, rate).unwrap();
    let (queue, buf) = &p.io.tx[0];
    assert_eq!(
        (*queue, buf[2], buf[3], buf[4 + 1], buf[16], buf[20]),
        (6, 40, 5, 6, 27, 0x39)
    );
    assert_eq!(
        u32::from_le_bytes(buf[36..40].try_into().unwrap()) >> 12,
        0xa12
    );
    assert_eq!(
        buf[..32]
            .as_chunks::<2>()
            .0
            .iter()
            .fold(0u16, |v, p| v ^ u16::from_le_bytes(*p)),
        0
    );
    assert_eq!(buf[40..], frame);
    let mut p = phy(Rtl8821au);
    p.set_channel_width(44, Bw80).unwrap();
    assert!(p.tx(&frame, rate).is_err());
    assert!(p.tx(&frame[..24], TxRate::HtMcs0).is_err());
    frame[24] = 8;
    assert!(p.tx(&frame, TxRate::Ofdm6M).is_err());
    assert!(p.io.tx.is_empty());
}
fn rxbuf(gains: [u8; 2], rate: u8, tsf: u32) -> Vec<u8> {
    let mut b = vec![0; 88];
    let dw = 28u32 | (4 << 16) | (2 << 24) | (1 << 26);
    b[..4].copy_from_slice(&dw.to_le_bytes());
    b[12] = rate;
    b[20..24].copy_from_slice(&tsf.to_le_bytes());
    b[26..28].copy_from_slice(&gains);
    b[31] = 0x42;
    b[58..82].fill(0xd0);
    b[82..86].fill(0xff);
    b
}
#[test]
fn rx_strips_fcs_tracks_tsf_wrap_and_keeps_channel_across_retune() {
    for (chip, dbm, cck) in [(Rtl8812au, -40, 6), (Rtl8821au, -60, -21)] {
        let mut p = phy(chip);
        let clean = rxbuf([50, 70], 4, u32::MAX);
        let mut bad = clean.clone();
        bad[1] |= 0x40;
        let mut c2h = clean.clone();
        c2h[11] |= 0x10;
        let agg = [bad, c2h, clean, rxbuf([0, 0], 1, 0)].concat();
        p.io.rx.extend([vec![0; 12], agg.clone(), agg]);
        let f = p.rx().unwrap().unwrap();
        assert_eq!(
            (f.payload, f.channel, f.rx_rate, f.rssi_dbm, f.tsf_us),
            (vec![0xd0; 24], 149, Some(4), dbm, u32::MAX)
        );
        p.set_channel(6).unwrap();
        let old = p.rx().unwrap().unwrap();
        assert_eq!((old.channel, old.tsf_us, old.rssi_dbm), (149, 0, cck));
        assert!(p.rx().unwrap().is_none());
        let fresh = rxbuf([1, 2], 0x3f, 8);
        p.io.rx.extend([fresh[..60].to_vec(), fresh]);
        assert_eq!(p.rx().unwrap().unwrap().channel, 6);
    }
}
#[test]
fn missing_power_ack_and_checksum_report_fail_initialization() {
    let cfg = PhyConfig::default();
    let mut io = mock(Rtl8821au, 0, 0);
    io.set32(6, 0);
    assert!(matches!(
        Rtl8812auPhy::with_transport(io, Rtl8821au, cfg),
        Err(DriverError::Timeout(_))
    ));
    let mut fw = Rtl8812au.firmware()[..44].to_vec();
    fw[12..14].copy_from_slice(&12u16.to_le_bytes());
    let cfg = PhyConfig {
        firmware: Some(fw),
        ..PhyConfig::default()
    };
    assert!(
        matches!(Rtl8812auPhy::with_transport(mock(Rtl8812au,0,0),Rtl8812au,cfg),Err(DriverError::Timeout(s)) if s.contains("checksum"))
    );
}
#[test]
fn valid_local_mac_is_written_and_multicast_is_rejected() {
    let mut p = phy(Rtl8821au);
    let addr = [2, 2, 4, 8, 16, 32];
    p.set_mac_addr(addr).unwrap();
    assert_eq!(p.io.writes_to(0x610).last().unwrap(), &addr);
    assert!(p.set_mac_addr([1; 6]).is_err());
    assert_eq!(p.mac_addr(), addr);
}

#[test]
fn rtl8812au_calibrates_each_active_path_without_firmware_offload() {
    let p = phy(Rtl8812au);
    assert!(p.io.writes_to(0x1d0).is_empty());
    for off in [0, 0x200] {
        assert_eq!(p.io.get32(0xcd4 + off) & 0x7ff, 0x204);
        assert_eq!(p.io.get32(0xccc + off) & 0x7ff, 0x7fe);
        assert_eq!(p.io.get32(0xc10 + off) & 0x03ff03ff, 0x03ff0102);
    }
    assert_eq!(p.io.get8(REG_TXPAUSE), 0);
    assert_eq!(p.io.get32(REG_CCASEL) >> 31, 0);
}

#[test]
fn rf_reads_preserve_the_cca_state_used_by_iqk() {
    let mut p = phy(Rtl8812au);
    assert_ne!(p.board.cut, 2);
    for initial in [4, 12] {
        p.io.set32(REG_CCA2ND, initial);
        for path in 0..2 {
            for reg in [0x08, 0x58] {
                channel::read_rf(&mut p.io, &p.board, path, reg).unwrap();
                assert_eq!(p.io.get32(REG_CCA2ND), initial);
            }
        }
    }
}

#[test]
fn rtl8812au_uses_identity_only_for_failed_iqk_phases() {
    for fail_bit in [11, 12] {
        let mut io = mock(Rtl8812au, 0xff, 0xff);
        let mut device = io.hook.take().unwrap();
        io.hook = Some(Box::new(move |mem, rx, reg, data| {
            device(mem, rx, reg, data);
            if reg == 0xeb8 {
                let status = crate::io::mock::get32m(mem, 0xd40);
                put32(mem, 0xd40, status | (1 << fail_bit));
            }
        }));
        let p = Rtl8812auPhy::with_transport(io, Rtl8812au, PhyConfig::default()).unwrap();
        assert_eq!(p.io.get32(0xcd4) & 0x7ff, 0x204);
        assert_eq!(p.io.get32(0xc10) & 0x03ff03ff, 0x03ff0102);
        let tx_b = (p.io.get32(0xed4) & 0x7ff, p.io.get32(0xecc) & 0x7ff);
        assert_eq!(tx_b, if fail_bit == 11 { (0x204, 0x7fe) } else { (0x200, 0) });
        assert_eq!(p.io.get32(0xe10) & 0x03ff03ff, 0x100);
        assert_eq!(p.io.writes_to(0xeb8).contains(&0x00300000u32.to_le_bytes().to_vec()), fail_bit == 11);
    }
}

#[test]
fn host_iqk_restores_registers_when_no_ready_bit_arrives() {
    let mut p = phy(Rtl8812au);
    p.io.hook = None;
    p.io.set32(0xd00, 0);
    p.io.set32(0xd40, 0);
    p.io.set32(0x520, 0x12345678);
    p.io.set32(0xc60, 0x11223344);
    p.io.set32(0xeb8, 0x55667788);
    let start = p.io.writes_to(0x980).len();
    crate::iqk::calibrate(&mut p.io, &p.board, p.tuned.unwrap()).unwrap();
    assert_eq!(p.io.writes_to(0x980).len() - start, 2 * 10);
    assert_eq!(p.io.get32(0x520), 0x12345678);
    assert_eq!(p.io.get32(0xc60), 0x11223344);
    assert_eq!(p.io.get32(0xeb8), 0x55667788);
    assert_eq!(p.io.get32(REG_CCASEL) >> 31, 0);
    for off in [0, 0x200] {
        assert_eq!(p.io.get32(0xcd4 + off) & 0x7ff, 0x200);
        assert_eq!(p.io.get32(0xc10 + off) & 0x03ff03ff, 0x100);
    }
    p.io.set32(0xd40, u32::MAX);
    assert!(matches!(crate::iqk::calibrate(&mut p.io, &p.board, p.tuned.unwrap()),
                     Err(DriverError::Disconnected)));
}

#[test]
fn rtl8821au_requires_an_iqk_completion_from_the_firmware() {
    let p = phy(Rtl8821au);
    assert_eq!(p.io.writes_to(0x1d0), [vec![0x45, 149, 0x21, 0]]);
    let mut io = mock(Rtl8821au, 0xff, 0xff);
    let mut handle = io.hook.take().unwrap();
    io.hook = Some(Box::new(move |mem, rx, reg, data| {
        handle(mem, rx, reg, data);
        if reg == 0x1d0 {
            rx.back_mut().unwrap()[24] = 0x10; // different C2H event
        }
    }));
    assert!(matches!(Rtl8812auPhy::with_transport(io, Rtl8821au, PhyConfig::default()),
        Err(DriverError::Timeout(s)) if s.contains("calibration")));
}

#[test]
fn chip_queue_pages_and_mac_priority_agree_for_all_endpoint_counts(){
    for chip in [Rtl8812au,Rtl8821au]{
        for (n,map) in [(2,0xfaf0u16),(3,0xf5b0),(4,0xc5a0)]{
            let mut io=mock(chip,0xff,0xff);
            io.out_eps=n;
            let p=Rtl8812auPhy::with_transport(io,chip,PhyConfig::default()).unwrap();
            assert_eq!(p.io.get16(REG_TXDMA_PQ_MAP)&0xfff0,map);
            assert_ne!(p.io.get8(REG_TXDMA_PQ_MAP) & 4, 0);
            assert_eq!(p.io.get16(REG_RXDMA_AGG_PG_TH), 0x0100);
            let rqpn=p.io.get32(REG_RQPN);
            let extra=p.io.get32(REG_RQPN_NPQ)>>16;
            let allocated= (rqpn &255)+((rqpn>>8)&255)+((rqpn>>16)&255)+extra+1;
            assert_eq!(allocated,u32::from(p.io.get8(REG_TRXFF_BNDY)));
        }
    }
}

#[test]
fn warm_boot_resets_the_chip_specific_8051_wrapper_before_download(){
    for (chip,wrapper) in [(Rtl8812au,8),(Rtl8821au,1)]{
        let mut io=mock(chip,0xff,0xff);io.set32(0x80,0xc6);
        let p=Rtl8812auPhy::with_transport(io,chip,PhyConfig::default()).unwrap();
        let writes=p.io.writes_to(0x1d);
        assert_eq!((writes[0][0]&wrapper,writes[1][0]&wrapper),(0,wrapper));
    }
}

#[test]
fn firmware_download_resets_the_chip_wrapper_before_upload_and_before_start() {
    for (chip, wrapper) in [(Rtl8812au, 8u8), (Rtl8821au, 1u8)] {
        let mut io = mock(chip, 0xff, 0xff);
        io.set32(REG_RSV_CTRL, 0xa5ff);
        io.set32(REG_SYS_FUNC_EN, 0xb700);
        firmware::download(&mut io, chip, &chip.firmware()[32..]).unwrap();
        let reset = [
            (REG_RSV_CTRL, vec![0xfd]),
            (REG_RSV_CTRL + 1, vec![0xa5 & !wrapper]),
            (REG_SYS_FUNC_EN + 1, vec![0xb3]),
            (REG_RSV_CTRL, vec![0xfd]),
            (REG_RSV_CTRL + 1, vec![0xa5 | wrapper]),
            (REG_SYS_FUNC_EN + 1, vec![0xb7]),
        ];
        assert_eq!(io.writes[..6], reset);
        assert_eq!(io.writes[6], (firmware::MCUFW, vec![1]));
        let end = io.writes.len() - 6;
        assert_eq!(io.writes[end - 1].0, firmware::MCUFW);
        assert_eq!(io.writes[end - 1].1[0] & 0x43, 2);
        assert_eq!(io.writes[end..], reset);
    }
}

#[test]
fn checksum_and_ram_selection_alone_do_not_confirm_firmware_start() {
    let mut io = mock(Rtl8812au, 0xff, 0xff);
    let mut device = io.hook.take().unwrap();
    io.hook = Some(Box::new(move |mem, rx, reg, data| {
        device(mem, rx, reg, data);
        if reg == REG_SYS_FUNC_EN + 1 && mem.get(&firmware::MCUFW) == Some(&0xc6) {
            mem.insert(firmware::MCUFW, 0x86); // Firmware never asserted WINTINI_RDY.
        }
    }));
    let result = firmware::download(&mut io, Rtl8812au, &Rtl8812au.firmware()[32..]);
    assert!(matches!(result, Err(DriverError::Timeout(s)) if s == "8051 firmware start (MCUFWDL=0x86)"));
}

#[test]
fn firmware_reports_and_truncated_buffers_never_become_wlan_frames(){
    let mut event=vec![0;26];event[0]=2;event[11]=0x10;event[24]=0x11;
    assert!(packets::iqk_finished(&event));
    assert!(!packets::iqk_finished(&event[..25]));
    event[11]=0;
    assert!(!packets::iqk_finished(&event));
}

#[test]
fn radio_phy_conformance_for_both_chip_families_and_ht_only_boards() {
    for chip in [Rtl8821au, Rtl8812au] {
        radio_phy::conformance::assert_driver_conformance(&mut phy(chip));
    }
    // An HT-only board must also reject the 80 MHz width it does not advertise.
    let mut ht_only =
        Rtl8812auPhy::with_transport(mock(Rtl8812au, 0x40, 8), Rtl8812au, PhyConfig::default())
            .unwrap();
    assert_eq!(ht_only.capabilities().max_width, Bw40);
    radio_phy::conformance::assert_driver_conformance(&mut ht_only);
}

#[test]
fn tx_backoff_env_value_is_parsed_and_clamped_to_30_half_db_steps() {
    use crate::power_index::parse_tx_backoff;
    for (raw, want) in [
        (None, 0),
        (Some(""), 0),
        (Some("abc"), 0),
        (Some("1.5"), 0),
        (Some("-4"), 0),
        (Some("0"), 0),
        (Some(" 7 "), 7),
        (Some("30"), 30),
        (Some("31"), 30),
        (Some("99999999999"), 30),
    ] {
        assert_eq!(parse_tx_backoff(raw), want, "{raw:?}");
    }
}

#[test]
fn rtl8812au_5ghz_rfe1_defaults_to_twelve_steps_unless_overridden() {
    let mut p = phy(Rtl8812au);
    p.board.rfe = 1;
    let t = Tuning::new(149, Bw80).unwrap();
    let mut gains = |raw: Option<&str>| {
        p.io.writes.clear();
        let backoff = raw.map(|v| crate::power_index::parse_tx_backoff(Some(v)));
        crate::power_index::program_with_backoff(&mut p.io, &p.board, t, backoff).unwrap();
        p.io.writes_to(0xc28).concat()
    };
    let full = gains(Some("0"));
    assert!(full.iter().any(|&g| g >= 12));
    assert_eq!(gains(None), full.iter().map(|g| g.saturating_sub(12)).collect::<Vec<_>>());
}

#[test]
fn tx_backoff_lowers_every_programmed_5ghz_gain_and_saturates_at_zero() {
    let mut p = phy(Rtl8812au);
    let t = Tuning::new(149, Bw80).unwrap();
    let mut programmed = |backoff| {
        p.io.writes.clear();
        crate::power_index::program_with_backoff(&mut p.io, &p.board, t, Some(backoff)).unwrap();
        [0xc24u16, 0xc28, 0xc2c, 0xc30, 0xc34, 0xe24, 0xe34]
            .map(|reg| p.io.writes_to(reg).concat())
    };
    let base = programmed(0);
    assert!(base.iter().flatten().any(|&g| g > 6));
    for backoff in [6, 30, 63] {
        let reduced = programmed(backoff);
        let step = backoff.min(30);
        for (b, r) in base.iter().flatten().zip(reduced.iter().flatten()) {
            assert_eq!(*r, b.saturating_sub(step));
        }
    }
}

#[test]
fn diag_summary_reports_pages_txagc_igi_thermal_and_bulk_out_pending() {
    let mut p = phy(Rtl8812au);
    assert_eq!(p.board.paths, 2);
    p.io.out_pending = vec![Some(0), Some(3), None];
    p.io.set32(REG_RQPN, 0x8010_2030); // rsvd hi=0x30 lo=0x20 pub=0x10
    p.io.set32(REG_FIFOPAGE_CTRL_2, 0x0005_1a2b); // avail hi=0x2b lo=0x1a
    p.io.set32(REG_RQPN_NPQ, 0x0807_0604); // np rsvd 4 avail 6, ex rsvd 7 avail 8
    p.io.set32(0x418, 0x3f00_0000); // REG_TXPKT_EMPTY = 0x3f00
    p.io.set32(0xc24, 0x2a2c_2e30);
    p.io.set32(0xe24, 0x2829_2a2b);
    p.io.set32(0xc50, 0x8000_00a2); // igi_a = 0x22
    p.io.set32(0xe50, 0x24);
    p.io.set32(REG_3WIRE_SWA, 0); // SI read path
    p.io.set32(REG_SI_READ_A, 0x0_9c55); // thermal bits 15:10 = 0x27
    let prefix = "rtl88xxau usb=High out_pend=[0,3,-] pg_free(avail/rsvd) hi=43/48 lo=26/32 np=6/4 ex=8/7 fifo204=0x00051a2b txpkt_empty=0x3f00 txagc_ofdm_a=0x2a2c2e30 igi_a=0x22 txagc_ofdm_b=0x28292a2b igi_b=0x24";
    assert_eq!(p.diag_summary().unwrap(), format!("{prefix} therm=arming"));
    // The meter was triggered with bits 17:16 through LSSI path A.
    assert_eq!(
        p.io.writes_to(REG_LSSI_WRITE_A).last().unwrap(),
        &((0x42u32 << 20) | 0x3_9c55).to_le_bytes().to_vec()
    );
    assert_eq!(p.diag_summary().unwrap(), format!("{prefix} therm=39(+0)"));
    p.io.set32(REG_SI_READ_A, 0x3_a455); // 0x29 after heating
    assert_eq!(p.diag_summary().unwrap(), format!("{prefix} therm=41(+2)"));
    p.io.set32(REG_SI_READ_A, 0x3_9455); // 0x25
    assert_eq!(p.diag_summary().unwrap(), format!("{prefix} therm=37(-2)"));
}
