//! Directed OTA check. Run the ignored test under an external 60-second timeout.
use mt7921au_winusb::Mt7921auPhy;
use radio_phy::{ChannelWidth, RadioPhy, RxFrame, TxRate};
use std::time::{Duration, Instant};

#[test]
#[ignore = "requires a WinUSB 0E8D:7961"]
fn live_rx_ba_mcu_roundtrip() {
    let mut radio = Mt7921auPhy::open_device_interface(0x0e8d, 0x7961, None)
        .expect("open and initialize 0E8D:7961");
    let peer = [0x02, 0xba, 0, 0, 0, 1];
    assert!(radio.capabilities().supports_hw_ba, "set WINDROP_MT7921_HW_BA=1 to exercise hardware RX BA");
    radio.start_rx_ba(peer, 0, 4094, 32, true).expect("start RX BA");
    println!("0E8D:7961 start_rx_ba: STA add, WTBL_BA, STA_REC_BA status=0");
    radio.stop_rx_ba(peer, 0).expect("stop RX BA");
    println!("0E8D:7961 stop_rx_ba: WTBL_BA, STA_REC_BA, STA remove status=0");
}

fn listen(radio: &mut Mt7921auPhy, ch: u8, ms: u64, mut visit: impl FnMut(RxFrame)) {
    let until = Instant::now() + Duration::from_millis(ms);
    while Instant::now() < until {
        match radio.rx().expect("USB RX") {
            Some(frame) if frame.channel == ch => visit(frame),
            Some(_) => {}
            None => std::thread::sleep(Duration::from_millis(1)),
        }
    }
}

#[test]
#[ignore = "requires WinUSB 0E8D:7961 and ambient Data traffic"]
fn live_native_data_rx() {
    let mut radio = Mt7921auPhy::open_device_interface(0x0e8d, 0x7961, None)
        .expect("open and initialize 0E8D:7961");
    let mut total = 0;
    for (ch, width) in [(36, ChannelWidth::Bw20), (1, ChannelWidth::Bw20), (149, ChannelWidth::Bw80)] {
        radio.set_channel_width(ch, width).expect("tune");
        let mut data = 0;
        let (mut qos, mut group_ra, mut no_ds) = (0, 0, 0);
        listen(&mut radio, ch, 2000, |frame| {
            if frame.payload.len() >= 24 && (frame.payload[0] >> 2) & 3 == 2 {
                data += 1;
                qos += usize::from(frame.payload[0] & 0x80 != 0);
                group_ra += usize::from(frame.payload[4] & 1 != 0);
                no_ds += usize::from(frame.payload[1] & 3 == 0);
            }
        });
        println!("0E8D:7961 ch={ch} data_frames_rx={data} qos={qos} group_ra={group_ra} no_ds={no_ds}");
        total += data;
    }
    assert!(total > 0, "no native Data frames received");
}

fn request(me: [u8; 6], ap: [u8; 6], ssid: &[u8], ch: u8, seq: u16) -> Vec<u8> {
    let hidden = ssid.iter().all(|&b| b == 0);
    let mut p = vec![if hidden { 0xb0 } else { 0x40 }, 0, 0, 0];
    p.extend(ap);
    p.extend(me);
    p.extend(ap);
    p.extend((seq << 4).to_le_bytes());
    if hidden {
        p.extend([0, 0, 1, 0, 0, 0]); // Open System, transaction 1.
    } else {
        p.extend([0, ssid.len() as u8]);
        p.extend(ssid);
        if ch > 14 {
            p.extend([1, 8, 0x8c, 18, 0x98, 36, 0xb0, 72, 96, 108]);
        } else {
            p.extend([
                1, 8, 0x82, 0x84, 0x8b, 0x96, 12, 18, 24, 36, 50, 4, 48, 72, 96, 108,
            ]);
        }
    }
    p
}

#[test]
#[ignore = "requires WinUSB 0E8D:7961 and responding APs on both bands"]
fn live_directed_ap_response_and_ack() {
    assert_eq!(
        directed_ap_checks(&[36, 44, 48, 149, 1, 6, 11], ChannelWidth::Bw20),
        [true, true],
        "response and ACK required on each band [2.4, 5 GHz]"
    );
}

#[test]
#[ignore = "requires WinUSB 0E8D:7961 and a responding AP on channel 149"]
fn live_channel_149_bw80_response_and_ack() {
    assert!(directed_ap_checks(&[149], ChannelWidth::Bw80)[1]);
}

fn directed_ap_checks(channels: &[u8], width: ChannelWidth) -> [bool; 2] {
    let mut radio = Mt7921auPhy::open_device_interface(0x0e8d, 0x7961, None)
        .expect("open and initialize 0E8D:7961");
    let me = radio.mac_addr();
    let mut proven = [false; 2];
    let mut seq = 0;
    for &ch in channels {
        radio.set_channel_width(ch, width).expect("tune to primary channel");
        let mut strongest = None;
        listen(&mut radio, ch, 650, |frame| {
            let p = &frame.payload;
            if p.len() < 38 || p[0] != 0x80 || p[10..16] != p[16..22] || p[36] != 0 {
                return;
            }
            let len = usize::from(p[37]);
            // Zero means RX supplied no usable RCPI.
            let signal = if frame.rssi_dbm == 0 { i8::MIN } else { frame.rssi_dbm };
            if len <= 32
                && p.len() >= 38 + len
                && strongest.as_ref().is_none_or(|(rssi, _, _)| signal > *rssi)
            {
                let ap: [u8; 6] = p[16..22].try_into().unwrap();
                strongest = Some((signal, ap, p[38..38 + len].to_vec()));
            }
        });
        let Some((_, ap, ssid)) = strongest else {
            println!("ch={ch} no beacon; requests=0");
            continue;
        };
        let (mut probes, mut auth, mut acks) = (0, 0, 0);
        for _ in 0..3 {
            seq += 1;
            let req = request(me, ap, &ssid, ch, seq);
            radio.tx(&req, TxRate::Ofdm6M).expect("submit request");
            let (mut response, mut ack) = (false, false);
            listen(&mut radio, ch, 100, |frame| {
                let p = &frame.payload;
                if p.get(4..10) != Some(&me) {
                    return;
                }
                if p[0] == 0xd4 && p.len() == 10 {
                    acks += 1;
                    ack = true;
                } else if p.get(10..16) == Some(&ap) && p.get(16..22) == Some(&ap) {
                    match (req[0], p[0]) {
                        (0x40, 0x50) if p.len() >= 36 => probes += 1,
                        (0xb0, 0xb0) if p.len() >= 30 && p[24..28] == [0, 0, 2, 0] => auth += 1,
                        _ => return,
                    }
                    response = true;
                }
            });
            proven[usize::from(ch > 14)] |= response && ack;
        }
        println!("ch={ch} ap={ap:02x?} requests=3 probe_responses={probes} auth_responses={auth} acks={acks}");
    }
    proven
}
