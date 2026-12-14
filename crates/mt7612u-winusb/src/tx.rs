//! TXWI (20바이트) + USB TXINFO (Linux `mt76x02_mac.c` `mt76x02_mac_write_txwi`,
//! `mt76x02_usb_core.c` `mt76x02u_tx_prepare_skb`).
//!
//! 패킷: TXINFO | TXWI | 802.11 헤더 | (헤더 4바이트 정렬 패딩) | 본문 | 0 패딩 | 4바이트 0.

use radio_phy::{ChannelWidth, TxRate};

use crate::error::{DriverError, Result};
use crate::io::TxEp;
use crate::mcu::{WLAN_PORT, dma_packet_parts};
use crate::regs::{REV_E3, REV_E4};

pub const TXWI_SIZE: usize = 20;
pub const MAX_FRAME_LEN: usize = 0xfff;
pub const PHY_CCK: u16 = 0;
pub const PHY_OFDM: u16 = 1;
pub const PHY_HT: u16 = 2;
pub const PHY_HT_GF: u16 = 3;
pub const PHY_VHT: u16 = 4;

pub const TXWI_FLAGS_TS: u16 = 1 << 3;
pub const TXWI_FLAGS_TXOP_BACKOFF: u16 = 3 << 8;
pub const TXWI_ACK_CTL_REQ: u8 = 1 << 0;
pub const TXINFO_80211: u32 = 1 << 19;
pub const TXINFO_WIV: u32 = 1 << 24;
pub const QSEL_EDCA: u32 = 2;

/// `MT_RXWI_RATE_*` 와 같은 레이트 필드: index[5:0], bw[8:7], sgi[9], phy[15:13].
pub fn encode_rate(phy: u16, index: u8, bw: u8, sgi: bool) -> u16 {
    u16::from(index & 0x3f) | (u16::from(bw & 3) << 7) | (u16::from(sgi) << 9) | (phy << 13)
}

pub fn tx_rate_value(rate: TxRate) -> Result<u16> {
    Ok(match rate {
        TxRate::Ofdm6M => encode_rate(PHY_OFDM, 0, 0, false),
        TxRate::Ofdm12M => encode_rate(PHY_OFDM, 2, 0, false),
        TxRate::Ofdm24M => encode_rate(PHY_OFDM, 4, 0, false),
        TxRate::Ofdm54M => encode_rate(PHY_OFDM, 7, 0, false),
        TxRate::HtMcs0 => encode_rate(PHY_HT, 0, 0, false),
        TxRate::HtMcs7 => encode_rate(PHY_HT, 7, 0, false),
        TxRate::Mcs { mcs, width, short_gi } => {
            if mcs > 15 {
                return Err(DriverError::Unsupported(format!("HT MCS{mcs} (2SS max = MCS15)")));
            }
            let bw = match width {
                ChannelWidth::Bw20 => 0,
                ChannelWidth::Bw40 => 1,
                ChannelWidth::Bw80 => return Err(DriverError::Unsupported("HT MCS supports only 20 or 40 MHz".into())),
            };
            encode_rate(PHY_HT, mcs, bw, short_gi)
        }
    })
}

/// `ieee80211_get_hdrlen_from_skb`.
pub fn hdr_len(frame: &[u8]) -> Option<usize> {
    let fc = u16::from_le_bytes([*frame.first()?, *frame.get(1)?]);
    let (ftype, subtype) = ((fc >> 2) & 3, (fc >> 4) & 0xf);
    let htc = fc & 0x8000 != 0;
    match ftype {
        0 => Some(if htc { 28 } else { 24 }),
        1 => Some(if matches!(subtype, 0xc | 0xd) { 10 } else { 16 }),
        2 => {
            let mut len = 24;
            if fc & 0x0300 == 0x0300 {
                len += 6;
            }
            if subtype & 0x8 != 0 {
                len += 2;
                if htc {
                    len += 4;
                }
            }
            Some(len)
        }
        _ => None,
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct TxWi {
    pub flags: u16,
    pub rate: u16,
    pub ack_ctl: u8,
    pub wcid: u8,
    pub len_ctl: u16,
    pub iv: u32,
    pub eiv: u32,
    pub aid: u8,
    pub txstream: u8,
    pub ctl2: u8,
    pub pktid: u8,
}

impl TxWi {
    pub fn to_bytes(&self) -> [u8; TXWI_SIZE] {
        let mut b = [0u8; TXWI_SIZE];
        b[0..2].copy_from_slice(&self.flags.to_le_bytes());
        b[2..4].copy_from_slice(&self.rate.to_le_bytes());
        b[4] = self.ack_ctl;
        b[5] = self.wcid;
        b[6..8].copy_from_slice(&self.len_ctl.to_le_bytes());
        b[8..12].copy_from_slice(&self.iv.to_le_bytes());
        b[12..16].copy_from_slice(&self.eiv.to_le_bytes());
        b[16..20].copy_from_slice(&[self.aid, self.txstream, self.ctl2, self.pktid]);
        b
    }

    pub fn from_bytes(b: &[u8]) -> Option<Self> {
        let b = b.get(..TXWI_SIZE)?;
        let le16 = |o: usize| u16::from_le_bytes([b[o], b[o + 1]]);
        let le32 = |o: usize| u32::from_le_bytes(b[o..o + 4].try_into().unwrap());
        Some(Self {
            flags: le16(0),
            rate: le16(2),
            ack_ctl: b[4],
            wcid: b[5],
            len_ctl: le16(6),
            iv: le32(8),
            eiv: le32(12),
            aid: b[16],
            txstream: b[17],
            ctl2: b[18],
            pktid: b[19],
        })
    }
}

/// 관리/제어 → VO, QoS 데이터 → TID 의 AC, 그 외 데이터 → BE.
pub fn frame_ep(frame: &[u8]) -> TxEp {
    let fc = frame[0];
    match (fc >> 2) & 3 {
        0 | 1 => TxEp::AcVo,
        // The QoS control precedes any optional HT control.
        2 if fc & 0x80 != 0 => match frame.get(1)
            .and_then(|flags| frame.get(if flags & 3 == 3 { 30 } else { 24 }))
            .map(|q| q & 7) {
            Some(1 | 2) => TxEp::AcBk,
            Some(4 | 5) => TxEp::AcVi,
            Some(6 | 7) => TxEp::AcVo,
            _ => TxEp::AcBe,
        },
        _ => TxEp::AcBe,
    }
}

/// 원시 802.11 프레임(FCS 제외)을 USB bulk OUT 패킷으로 만든다.
pub fn build_tx_packet(frame: &[u8], rate: TxRate, nstreams: u8, rev: u16) -> Result<(TxEp, Vec<u8>)> {
    let hdr = hdr_len(frame).ok_or(DriverError::InvalidFrame(frame.len()))?;
    if frame.len() < hdr.clamp(10, 24) || frame.len() > MAX_FRAME_LEN || hdr > frame.len() {
        return Err(DriverError::InvalidFrame(frame.len()));
    }
    let rate = tx_rate_value(rate)?;
    if rate >> 13 == PHY_HT && (rate & 0x3f) / 8 >= u16::from(nstreams) {
        return Err(DriverError::Unsupported("HT rate exceeds available TX chains".into()));
    }
    let fc = u16::from_le_bytes([frame[0], frame[1]]);
    let ftype = (fc >> 2) & 3;
    let unicast = ftype != 1 && frame.get(4).is_some_and(|a1| a1 & 1 == 0);
    let beacon_or_probe_resp = ftype == 0 && matches!((fc >> 4) & 0xf, 5 | 8);
    let ht = rate >> 13 >= PHY_HT;
    let txstream = match nstreams {
        2.. if rev >= REV_E4 => 0x13,
        2.. if rev >= REV_E3 && !ht => 0x93,
        _ => 0,
    };
    let txwi = TxWi {
        flags: if beacon_or_probe_resp { TXWI_FLAGS_TS } else { 0 },
        rate,
        ack_ctl: if unicast { TXWI_ACK_CTL_REQ } else { 0 },
        wcid: 0xff,
        len_ctl: frame.len() as u16,
        txstream,
        ..Default::default()
    };
    let pad: &[u8] = if hdr % 4 != 0 { &[0, 0] } else { &[] };
    let txwi = txwi.to_bytes();
    let parts: &[&[u8]] = &[&txwi, &frame[..hdr], pad, &frame[hdr..]];
    let flags = (QSEL_EDCA << 25) | TXINFO_80211 | TXINFO_WIV;
    Ok((frame_ep(frame), dma_packet_parts(parts, WLAN_PORT, flags)))
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    pub fn action_frame(len: usize) -> Vec<u8> {
        let mut f = vec![0xd0, 0, 0, 0, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 2, 1, 2, 3, 4, 5, 0, 0x25, 0, 0xff, 0x94, 0x73, 0, 0];
        f.resize(len, 0x7f);
        f
    }

    #[test]
    fn txwi_round_trip() {
        let w = TxWi { flags: 0x0308, rate: 0x2007, ack_ctl: 1, wcid: 0xff, len_ctl: 99, iv: 1, eiv: 2, aid: 3, txstream: 0x13, ctl2: 4, pktid: 5 };
        let b = w.to_bytes();
        assert_eq!(&b[..8], &[0x08, 0x03, 0x07, 0x20, 1, 0xff, 99, 0]);
        assert_eq!(TxWi::from_bytes(&b), Some(w));
        assert_eq!(TxWi::from_bytes(&b[..19]), None);
    }

    #[test]
    fn unicast_rate_in_usb_txwi() {
        let mut frame = [0u8; 24];
        frame[0] = 0x08;
        frame[4] = 0x02;
        let check = |rate, expected: u16| {
            let (_, pkt) = build_tx_packet(&frame, rate, 1, REV_E4).unwrap();
            // Four bytes of TXINFO precede the TXWI flags and little-endian rate.
            assert_eq!(&pkt[6..8], &expected.to_le_bytes(), "{rate:?}");
            assert_eq!(pkt[8] & 1, 1);
        };
        check(TxRate::Ofdm24M, 0x2004);
        check(TxRate::Ofdm54M, 0x2007);
        check(TxRate::HtMcs0, 0x4000);
        check(TxRate::HtMcs7, 0x4007);
        for mcs in 0..=7 {
            for (width, bw) in [(ChannelWidth::Bw20, 0), (ChannelWidth::Bw40, 0x80)] {
                for (short_gi, gi) in [(false, 0), (true, 0x200)] {
                    check(TxRate::Mcs { mcs, width, short_gi }, 0x4000 | u16::from(mcs) | bw | gi);
                }
            }
        }
    }

    #[test]
    fn rate_values() {
        assert_eq!(tx_rate_value(TxRate::Ofdm6M).unwrap(), 0x2000);
        assert_eq!(tx_rate_value(TxRate::Ofdm54M).unwrap(), 0x2007);
        assert_eq!(tx_rate_value(TxRate::HtMcs7).unwrap(), 0x4007);
        let m = TxRate::Mcs { mcs: 15, width: ChannelWidth::Bw40, short_gi: true };
        assert_eq!(tx_rate_value(m).unwrap(), 0x4000 | 15 | (1 << 7) | (1 << 9));
        assert!(tx_rate_value(TxRate::Mcs { mcs: 16, width: ChannelWidth::Bw20, short_gi: false }).is_err());
        assert!(tx_rate_value(TxRate::Mcs { mcs: 1, width: ChannelWidth::Bw80, short_gi: false }).is_err());
    }

    #[test]
    fn header_lengths() {
        assert_eq!(hdr_len(&[0xd0, 0]), Some(24));
        assert_eq!(hdr_len(&[0xd4, 0]), Some(10));
        assert_eq!(hdr_len(&[0x88, 0x00]), Some(26));
        assert_eq!(hdr_len(&[0x88, 0x03]), Some(32));
        assert_eq!(hdr_len(&[0x08, 0x03]), Some(30));
        assert_eq!(hdr_len(&[0x88, 0x80]), Some(30));
        assert_eq!(hdr_len(&[0x0c, 0]), None);
        assert_eq!(hdr_len(&[0x08]), None);
    }

    #[test]
    fn builds_broadcast_action_packet() {
        let f = action_frame(37);
        let (ep, p) = build_tx_packet(&f, TxRate::Ofdm6M, 2, 0x0044).unwrap();
        assert_eq!(ep, TxEp::AcVo);
        let info = u32::from_le_bytes(p[..4].try_into().unwrap());
        assert_eq!(info & 0xffff, 60); // 20 + 37 rounded up to 4
        assert_eq!(info >> 25 & 3, QSEL_EDCA);
        assert_ne!(info & TXINFO_80211, 0);
        assert_eq!((info >> 27) & 7, 0);
        let w = TxWi::from_bytes(&p[4..]).unwrap();
        assert_eq!((w.rate, w.ack_ctl, w.wcid, w.len_ctl, w.txstream), (0x2000, 0, 0xff, 37, 0x13));
        assert_eq!(&p[24..24 + 37], &f[..]);
        assert_eq!(p.len(), 4 + 60 + 4);
        assert!(p[61..].iter().all(|&b| b == 0));
    }

    #[test]
    fn qos_data_gets_header_pad_ack_and_queue() {
        let mut f = vec![0x88, 0x01, 0, 0, 0x02, 1, 2, 3, 4, 5];
        f.resize(24, 0);
        f.extend([6, 0]); // QoS TID 6
        f.extend([0xaa; 8]);
        let (ep, p) = build_tx_packet(&f, TxRate::HtMcs0, 2, 0x0022).unwrap();
        assert_eq!(ep, TxEp::AcVo);
        let w = TxWi::from_bytes(&p[4..]).unwrap();
        assert_eq!((w.ack_ctl, w.len_ctl, w.txstream), (1, 34, 0));
        assert_eq!(w.flags & (3 << 8), 0, "use the queue's normal TXOP");
        assert_eq!(&p[24..50], &f[..26]);
        assert_eq!(&p[50..52], &[0, 0]);
        assert_eq!(&p[52..60], &[0xaa; 8]);
        f[24] = 1;
        assert_eq!(frame_ep(&f), TxEp::AcBk);
        f[24] = 0;
        assert_eq!(frame_ep(&f), TxEp::AcBe);
        f[1] |= 0x80;
        f[24] = 6;
        assert_eq!(frame_ep(&f), TxEp::AcVo);
        let two_streams = TxRate::Mcs { mcs: 8, width: ChannelWidth::Bw20, short_gi: false };
        assert!(build_tx_packet(&f, two_streams, 1, 0x44).is_err());
        assert!(build_tx_packet(&f, two_streams, 2, 0x44).is_ok());
    }

    #[test]
    fn rejects_bad_lengths() {
        assert!(matches!(build_tx_packet(&[0xd0], TxRate::Ofdm6M, 2, 0), Err(DriverError::InvalidFrame(1))));
        assert!(build_tx_packet(&action_frame(20), TxRate::Ofdm6M, 2, 0).is_err());
        assert!(build_tx_packet(&action_frame(MAX_FRAME_LEN + 1), TxRate::Ofdm6M, 2, 0).is_err());
        assert!(build_tx_packet(&action_frame(MAX_FRAME_LEN), TxRate::Ofdm6M, 2, 0).is_ok());
    }
}
