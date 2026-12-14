//! Live over-the-air TX proof for a plugged-in RTL8811CU/RTL8821CU (0BDA:C811).
//!
//! Run the ignored test binary with an external 60-second timeout.

use std::collections::BTreeMap;
use std::time::{Duration, Instant};

use radio_phy::{ChannelWidth, RadioPhy, TxRate};
use rtl8821cu_winusb::io::RegIo;
use rtl8821cu_winusb::{PhyConfig, Rtl8821cuPhy};

// A hidden SSID cannot be used in a directed SSID probe. Request Open System
// transaction 1 only. Either status in transaction 2 proves reception by the AP.
fn auth_request(src: [u8; 6], bssid: [u8; 6], seq: u16) -> Vec<u8> {
    let mut f = vec![0xb0, 0, 0, 0];
    f.extend(bssid);
    f.extend(src);
    f.extend(bssid);
    f.extend((seq << 4).to_le_bytes());
    f.extend([0, 0, 1, 0, 0, 0]);
    f
}

fn probe_request(src: [u8; 6], bssid: [u8; 6], ssid: &[u8], seq: u16, five_ghz: bool) -> Vec<u8> {
    let mut f = vec![0x40, 0, 0, 0];
    f.extend(bssid);
    f.extend(src);
    f.extend(bssid);
    f.extend((seq << 4).to_le_bytes());
    f.extend([0, ssid.len() as u8]);
    f.extend(ssid);
    if five_ghz {
        f.extend([1, 8, 0x8c, 0x12, 0x98, 0x24, 0xb0, 0x48, 0x60, 0x6c]);
    } else {
        f.extend([1, 8, 0x82, 0x84, 0x8b, 0x96, 0x0c, 0x12, 0x18, 0x24]);
    }
    f
}

/// Beacon IEs start after the 24-byte header and 12 fixed bytes; returns the SSID IE body.
fn beacon_ssid(p: &[u8]) -> Vec<u8> {
    match p.get(36..38) {
        Some(&[0, len]) => p.get(38..38 + usize::from(len)).map_or_else(Vec::new, <[u8]>::to_vec),
        _ => Vec::new(),
    }
}

fn survey(radio: &mut Rtl8821cuPhy, channel: u8, dwell: Duration) -> BTreeMap<[u8; 6], (i8, Vec<u8>)> {
    let mut aps = BTreeMap::new();
    let start = Instant::now();
    while start.elapsed() < dwell {
        match radio.rx().unwrap() {
            Some(f) if f.channel == channel && f.payload.len() >= 36 && f.payload[0] == 0x80 => {
                let bssid: [u8; 6] = f.payload[16..22].try_into().unwrap();
                let e = aps.entry(bssid).or_insert((i8::MIN, beacon_ssid(&f.payload)));
                e.0 = e.0.max(f.rssi_dbm);
            }
            Some(_) => {}
            None => std::thread::sleep(Duration::from_millis(1)),
        }
    }
    aps
}

#[test]
#[ignore = "requires a WinUSB-bound 0BDA:C811 and a responding AP"]
fn live_directed_ap_response_and_ack() {
    let mut cfg = PhyConfig::bundled().unwrap();
    cfg.usb_ids = Some((0x0bda, 0xc811));
    let mut radio = Rtl8821cuPhy::open(cfg).unwrap();
    let me = radio.mac_addr();
    radio.transport().write32_set(rtl8821cu_winusb::regs::REG_RCR, 1 << 12).unwrap(); // RCR_ACF for ACK capture.
    println!("MAC {me:02x?} RFE {}", radio.efuse().rfe_option);
    let mut proven = false;
    let mut seq = 0;
    for (ch, width) in [
        (149, ChannelWidth::Bw80), (44, ChannelWidth::Bw80), (36, ChannelWidth::Bw80),
        (149, ChannelWidth::Bw20), (44, ChannelWidth::Bw20), (36, ChannelWidth::Bw20),
        (40, ChannelWidth::Bw20), (48, ChannelWidth::Bw20),
        (153, ChannelWidth::Bw20), (157, ChannelWidth::Bw20), (161, ChannelWidth::Bw20),
        (1, ChannelWidth::Bw20), (6, ChannelWidth::Bw20), (11, ChannelWidth::Bw20),
    ] {
        radio.set_channel_width(ch, width).unwrap();
        let aps = survey(&mut radio, ch, Duration::from_millis(550));
        let strongest = aps.into_iter()
            .filter(|(_, (_, ssid))| ssid.len() <= 32)
            .max_by_key(|(_, (rssi, ssid))| (ssid.iter().any(|&b| b != 0), *rssi));
        let Some((bssid, (_, ssid))) = strongest else {
            println!("ch={ch} width={width:?} no beacon");
            continue;
        };
        let hidden = ssid.iter().all(|&b| b == 0);
        let mut probe_responses = 0;
        let mut auth_responses = 0;
        let mut acks = 0;
        for _ in 0..4 {
            seq += 1;
            let request = if hidden {
                auth_request(me, bssid, seq)
            } else {
                probe_request(me, bssid, &ssid, seq, ch > 14)
            };
            radio.tx(&request, TxRate::Ofdm6M).unwrap();
            let until = Instant::now() + Duration::from_millis(75);
            while Instant::now() < until {
                if let Some(frame) = radio.rx().unwrap() {
                    let p = &frame.payload;
                    if frame.channel == ch && p.get(4..10) == Some(&me) {
                        let from_ap = p.get(10..16) == Some(&bssid) && p.get(16..22) == Some(&bssid);
                        match p[0] {
                            0x50 if !hidden && p.len() >= 36 && from_ap => probe_responses += 1,
                            0xb0 if hidden && p.len() >= 30 && from_ap
                                && p[24..28] == [0, 0, 2, 0] => auth_responses += 1,
                            0xd4 if p.len() == 10 => acks += 1,
                            _ => {}
                        }
                    }
                } else {
                    std::thread::sleep(Duration::from_millis(1));
                }
            }
        }
        println!("ch={ch} width={width:?} AP={bssid:02x?} requests=4 probe_responses={probe_responses} auth_responses={auth_responses} acks={acks}");
        proven |= probe_responses + auth_responses > 0 && acks > 0;
    }
    assert!(proven, "no channel yielded both a directed AP response and an ACK");
}
