use crate::{Chip, DriverError, Result, channel::Tuning, efuse::Board, io::UsbSpeed};
use radio_phy::{ChannelWidth, RxFrame, TxRate};
use std::collections::VecDeque;

const TX_SIZE: usize = 40;
const RX_SIZE: usize = 24;
const MAX_MPDU: usize = 11454;

pub(crate) fn tx(
    frame: &[u8], rate: TxRate, t: Tuning, paths: u8, _chip: Chip, _speed: UsbSpeed,
) -> Result<(u8, Vec<u8>)> {
    if !(10..=MAX_MPDU - 4).contains(&frame.len()) {
        return Err(DriverError::InvalidFrame(frame.len()));
    }
    let kind = (frame[0] >> 2) & 3;
    if matches!(kind,0|2) && frame.len()<24{return Err(DriverError::InvalidFrame(frame.len()))}
    if kind==2 && frame[1]&3==3 && frame.len()<30{return Err(DriverError::InvalidFrame(frame.len()))}
    let qos = kind == 2 && frame[0] & 0x80 != 0;
    let qsel = if qos {
        let pos = if frame[1] & 3 == 3 { 30 } else { 24 };
        frame
            .get(pos..pos + 2)
            .ok_or(DriverError::InvalidFrame(frame.len()))?[0]
            & 15
    } else if kind == 2 {
        0
    } else {
        18
    };
    if (8..16).contains(&qsel) {
        return Err(DriverError::Unsupported(format!("QoS TID {qsel}")));
    }
    let rate = descriptor_rate(rate, t, paths)?;
    Ok((qsel, tx_packet(frame, t, qsel, rate)))
}

type DescriptorRate = (u32, u32, bool, u32);

fn descriptor_rate(rate: TxRate, t: Tuning, paths: u8) -> Result<DescriptorRate> {
    let ht_rate_id = |mcs: u8, wide: bool| {
        // rtw88 get_rate_id(): 5 GHz HT uses the OFDM+HT (GN) tables.
        let two_stream_id = match (t.primary > 14, wide) {
            (true, _) => 4,
            (false, true) => 0,
            (false, false) => 2,
        };
        two_stream_id + u32::from(mcs < 8)
    };
    Ok(match rate {
        TxRate::Ofdm6M => (4, 0, false, 7),
        TxRate::Ofdm12M => (6, 0, false, 7),
        TxRate::Ofdm24M => (8, 0, false, 7),
        TxRate::Ofdm54M => (11, 0, false, 7),
        TxRate::HtMcs0 => (12, 0, false, ht_rate_id(0, false)),
        TxRate::HtMcs7 => (19, 0, false, ht_rate_id(7, false)),
        TxRate::Mcs {
            mcs,
            width,
            short_gi,
        } => {
            if mcs >= paths * 8
                || width == ChannelWidth::Bw80
                || (width == ChannelWidth::Bw40 && t.width == ChannelWidth::Bw20)
            {
                return Err(DriverError::Unsupported(format!(
                    "HT MCS{mcs} {width:?}, {paths} paths on {:?}",
                    t.width
                )));
            }
            let wide = width == ChannelWidth::Bw40;
            (
                12 + u32::from(mcs),
                u32::from(wide),
                short_gi,
                ht_rate_id(mcs, wide),
            )
        }
    })
}

fn tx_packet(
    frame: &[u8], t: Tuning, qsel: u8, rate: DescriptorRate,
) -> Vec<u8> {
    let (code, bw, short, id) = rate;
    let seq = frame
        .get(22..24)
        .map_or(0, |s| u16::from_le_bytes([s[0], s[1]]) >> 4);
    let mut packet = vec![0; TX_SIZE + frame.len()];
    let bmc = u32::from(frame[4] & 1);
    // Legacy OFDM uses REG_DATA_SC as in rtw88. Keep explicit HT subchannel selection.
    let sc = if code < 12 {
        0
    } else if bw == 1 {
        t.sidebands() >> 4
    } else {
        t.primary_idx
    };
    let words = [
        frame.len() as u32
            | ((TX_SIZE as u32) << 16)
            | (bmc << 24)
            | (1 << 26)
            | (u32::from(qsel == 18) << 31),
        (u32::from(qsel) << 8) | (id << 16),
        0,
        (1 << 8) | (bmc << 10), // USE_RATE; only group frames disable data-rate fallback.
        code | (31 << 8),
        u32::from(sc) | (u32::from(short) << 4) | (bw << 5),
        0,
        0,
        0,
        u32::from(seq) << 12,
    ];
    for (dest, word) in packet[..TX_SIZE]
        .as_chunks_mut::<4>()
        .0
        .iter_mut()
        .zip(words)
    {
        dest.copy_from_slice(&word.to_le_bytes());
    }
    let checksum = packet[..32]
        .as_chunks::<2>()
        .0
        .iter()
        .fold(0u16, |v, x| v ^ u16::from_le_bytes(*x));
    packet[28..30].copy_from_slice(&checksum.to_le_bytes());
    packet[TX_SIZE..].copy_from_slice(frame);
    packet
}
fn signal(chip: Chip, paths: u8, phy: &[u8], rate: u8) -> i8 {
    if phy.len() < 8 {
        return 0;
    }
    if rate > 3 {
        let gain = phy[..usize::from(paths)]
            .iter()
            .map(|b| b & 0x7f)
            .max()
            .unwrap_or(0);
        return (i16::from(gain) - 110) as i8;
    }
    let vga = i16::from(phy[5] & 31);
    let lna = phy[5] >> 5;
    let base = match chip {
        Chip::Rtl8821au => match lna {
            0 => 15,
            1 => -1,
            2 => -17,
            4 => -30,
            5 => -38,
            _ => return 0,
        },
        Chip::Rtl8812au => match lna {
            0 => 20,
            1 => 14,
            2 => 10,
            3 => -4,
            4 => -16,
            5 => -22,
            6 => -38,
            _ => return (-40 - 2 * vga.min(27)) as i8,
        },
    };
    (base - 2 * vga) as i8
}

fn records(mut buf: &[u8], mut visit: impl FnMut(&[u8], &[u8], &[u8])) {
    while let Some(desc) = buf.get(..RX_SIZE) {
        let w0 = u32::from_le_bytes(desc[..4].try_into().unwrap());
        let n = (w0 & 0x3fff) as usize;
        let drv = ((w0 >> 16) & 15) as usize * 8;
        let phy_start = RX_SIZE + ((w0 >> 24) & 3) as usize;
        let offset = phy_start + drv;
        let Some(frame) = buf.get(offset..offset + n) else {
            break;
        };
        if w0 & 0xc000 == 0 {
            let phy = if w0 & (1 << 26) != 0 {
                &buf[phy_start..offset]
            } else {
                &[]
            };
            visit(desc, phy, frame);
        }
        buf = buf
            .get((offset + n).next_multiple_of(8)..)
            .unwrap_or_default();
    }
}

pub(crate) fn iqk_finished(buf: &[u8]) -> bool {
    let mut done = false;
    records(buf, |desc, _, frame| {
        done |= desc[11] & 0x10 != 0 && frame.len() >= 2 && frame[0] == 0x11;
    });
    done
}

pub(crate) fn receive(
    buf: &[u8],
    board: &Board,
    rx_rssi: bool,
    channel: u8,
    now: u64,
    queue: &mut VecDeque<RxFrame>,
) {
    records(buf, |desc, phy, frame| {
        let rate = desc[12] & 0x7f;
        let n = frame.len();
        if (14..=MAX_MPDU).contains(&n) && desc[11] & 0x10 == 0 {
            queue.push_back(RxFrame {
                payload: frame[..n - 4].to_vec(),
                tsf_us: u32::from_le_bytes(desc[20..24].try_into().unwrap()),
                host_us: now,
                rssi_dbm: if rx_rssi { signal(board.chip, board.paths, phy, rate) } else { 0 },
                channel,
                rx_rate: Some(rate),
            });
        }
    });
}

#[cfg(test)]
mod descriptor_tests {
    use super::*;

    #[test]
    fn tx_uses_fixed_40_byte_descriptor_across_bulk_boundaries() {
        let t = Tuning::new(149, ChannelWidth::Bw80).unwrap();
        for (chip, speed, len) in [
            (Chip::Rtl8812au, UsbSpeed::High, 471),
            (Chip::Rtl8812au, UsbSpeed::High, 472),
            (Chip::Rtl8812au, UsbSpeed::High, 473),
            (Chip::Rtl8812au, UsbSpeed::High, 1496),
            (Chip::Rtl8812au, UsbSpeed::Super, 984),
            (Chip::Rtl8812au, UsbSpeed::Full, 472),
            (Chip::Rtl8821au, UsbSpeed::High, 472),
        ] {
            let mut frame = vec![0x5a; len];
            frame[0] = 0x08;
            let (_, packet) = tx(&frame, TxRate::Ofdm54M, t, 2, chip, speed).unwrap();
            assert_eq!(u16::from_le_bytes([packet[0], packet[1]]) as usize, len);
            assert_eq!(packet[2], 40);
            assert_eq!(packet[7] & 0x1f, 0);
            assert_eq!(&packet[TX_SIZE..], &frame);
            let checksum = packet[..32].as_chunks::<2>().0.iter()
                .fold(0u16, |xor, word| xor ^ u16::from_le_bytes(*word));
            assert_eq!(checksum, 0);
        }
    }

    #[test]
    fn tx_leaves_retry_limit_to_mac() {
        let five = Tuning::new(149, ChannelWidth::Bw80).unwrap();
        let two = Tuning::new(6, ChannelWidth::Bw20).unwrap();
        for (t, fc, tid, addr) in [
            (five, 0x08, 0, 0x02),
            (five, 0x88, 0, 0x02),
            (two, 0x88, 0, 0x02),
            (five, 0x88, 3, 0x02),
            (five, 0x88, 6, 0x02),
            (five, 0x88, 0, 0x33),
            (five, 0x08, 0, 0xff),
            (five, 0xd0, 0, 0x02),
        ] {
            let mut frame = [0; 26];
            frame[0] = fc;
            frame[4] = addr;
            frame[24] = tid;
            for (rate, code) in [(TxRate::Ofdm24M, 8), (TxRate::Ofdm54M, 11), (TxRate::HtMcs7, 19)] {
                let (_, packet) = tx(&frame, rate, t, 2, Chip::Rtl8812au, UsbSpeed::High).unwrap();
                let word = u32::from_le_bytes(packet[16..20].try_into().unwrap());
                assert_eq!(word, code | 0x1f00);
            }
        }
    }

    #[test]
    fn ch149_ofdm_uses_the_mac_subchannel_for_short_and_long_frames() {
        let tuning = Tuning::new(149, ChannelWidth::Bw80).unwrap();
        assert_eq!((tuning.center, tuning.sidebands()), (155, 0xa4));
        for len in [60, 1496, 1500] {
            let mut frame = vec![0u8; len];
            frame[0] = 0x88; // QoS data, TID 0
            frame[4] = 0x02;
            for (rate, code) in [(TxRate::Ofdm24M, 8), (TxRate::Ofdm54M, 11)] {
                let (qsel, packet) = tx(&frame, rate, tuning, 2, Chip::Rtl8812au, UsbSpeed::High).unwrap();
                assert_eq!(qsel, 0);
                assert_eq!(packet[16], code);
                assert_eq!(packet[20], 0); // Legacy 20 MHz, DATA_SC from REG_DATA_SC
                assert_eq!(&packet[usize::from(packet[2])..], &frame);
                let checksum = packet[..32].as_chunks::<2>().0.iter()
                    .fold(0u16, |xor, word| xor ^ u16::from_le_bytes(*word));
                assert_eq!(checksum, 0);
            }
        }
    }

    #[test]
    fn ht_rate_id_respects_band_and_stream_count() {
        use ChannelWidth::{Bw20, Bw40, Bw80};

        let five = Tuning::new(149, Bw80).unwrap();
        let two = Tuning::new(6, Bw40).unwrap();
        for (t, width, mcs, id, w5) in [
            (five, Bw20, 7, 5, 0x14),
            (five, Bw40, 15, 4, 0x3a),
            (two, Bw20, 7, 3, 0x12),
            (two, Bw40, 15, 0, 0x30),
        ] {
            let rate = TxRate::Mcs {
                mcs,
                width,
                short_gi: true,
            };
            let mut frame = [0; 24];
            frame[0] = 0x08;
            let (_, packet) = tx(&frame, rate, t, 2, Chip::Rtl8812au, UsbSpeed::High).unwrap();
            assert_eq!(packet[6] & 0x1f, id);
            assert_eq!(packet[20], w5);
        }
        for rate in [TxRate::HtMcs0, TxRate::HtMcs7] {
            assert_eq!(descriptor_rate(rate, five, 2).unwrap().3, 5);
        }
    }

    #[test]
    fn only_group_frames_disable_rate_fallback() {
        let tuning = Tuning::new(149, ChannelWidth::Bw80).unwrap();
        let mut frame = [0; 24];
        frame[0] = 0x08;
        for addr in [0x02, 0x33, 0xff] {
            frame[4] = addr;
            let (_, packet) = tx(&frame, TxRate::Ofdm24M, tuning, 2, Chip::Rtl8812au, UsbSpeed::High).unwrap();
            let flags = u32::from_le_bytes(packet[12..16].try_into().unwrap());
            assert_ne!(flags & (1 << 8), 0);
            assert_eq!(flags & (1 << 10) != 0, addr & 1 != 0);
            assert_eq!(packet[16] & 0x7f, 8);
        }
    }

    #[test]
    fn ofdm48_hardware_rate_in_unicast_descriptor() {
        let mut frame = [0; 24];
        frame[0] = 0x08;
        let tuning = Tuning::new(6, ChannelWidth::Bw20).unwrap();
        let packet = tx_packet(&frame, tuning, 0, (0x0a, 0, false, 7));
        assert_eq!(packet[16] & 0x7f, 0x0a);
    }
}
