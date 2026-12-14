//! RX 버퍼 파싱 (Linux `mt76/usb.c` `mt76u_get_rx_entry_len`, `mt76x02_mac.c` `mt76x02_mac_process_rx`).
//!
//! RX bulk aggregation 을 끄므로 USB 버퍼 하나에 프레임 하나가 들어 있다:
//! DMA 헤더(4, `le16` 길이) | RXWI(32) | 802.11 헤더 | (L2PAD 2) | 본문 | FCE info(4).

use thiserror::Error;

use crate::tx::{PHY_CCK, PHY_HT, PHY_HT_GF, PHY_OFDM, PHY_VHT, hdr_len};

pub const DMA_HDR_LEN: usize = 4;
pub const RXWI_SIZE: usize = 32;
pub const FCE_INFO_LEN: usize = 4;

pub const RXINFO_BA: u32 = 1 << 0;
pub const RXINFO_NULL: u32 = 1 << 2;
pub const RXINFO_UNICAST: u32 = 1 << 4;
pub const RXINFO_CRCERR: u32 = 1 << 8;
pub const RXINFO_ICVERR: u32 = 1 << 9;
pub const RXINFO_MICERR: u32 = 1 << 10;
pub const RXINFO_L2PAD: u32 = 1 << 14;
pub const RXINFO_AMPDU: u32 = 1 << 15;
pub const RXINFO_DECRYPT: u32 = 1 << 16;
pub const RXWI_CTL_MPDU_LEN_SHIFT: u32 = 16;
pub const RXWI_CTL_MPDU_LEN_MASK: u32 = 0x3fff;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
pub enum RxError {
    #[error("RX buffer too short: {0} bytes")]
    Short(usize),
    #[error("invalid DMA length {dma_len} in {buf_len}-byte buffer")]
    DmaLen { dma_len: usize, buf_len: usize },
    #[error("MPDU length {mpdu_len} exceeds {available} available bytes")]
    MpduLen { mpdu_len: usize, available: usize },
    #[error("unknown 802.11 frame type")]
    FrameType,
}

/// `struct mt76x02_rxwi`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct RxWi {
    pub rxinfo: u32,
    pub ctl: u32,
    pub tid_sn: u16,
    pub rate: u16,
    pub rssi: [i8; 4],
    pub bbp_rxinfo: [u32; 4],
}

impl RxWi {
    pub fn parse(b: &[u8]) -> Option<Self> {
        let b = b.get(..RXWI_SIZE)?;
        let le32 = |o: usize| u32::from_le_bytes(b[o..o + 4].try_into().unwrap());
        Some(Self {
            rxinfo: le32(0),
            ctl: le32(4),
            tid_sn: u16::from_le_bytes([b[8], b[9]]),
            rate: u16::from_le_bytes([b[10], b[11]]),
            rssi: [b[12] as i8, b[13] as i8, b[14] as i8, b[15] as i8],
            bbp_rxinfo: [le32(16), le32(20), le32(24), le32(28)],
        })
    }

    pub fn to_bytes(&self) -> [u8; RXWI_SIZE] {
        let mut b = [0u8; RXWI_SIZE];
        b[0..4].copy_from_slice(&self.rxinfo.to_le_bytes());
        b[4..8].copy_from_slice(&self.ctl.to_le_bytes());
        b[8..10].copy_from_slice(&self.tid_sn.to_le_bytes());
        b[10..12].copy_from_slice(&self.rate.to_le_bytes());
        for (i, r) in self.rssi.iter().enumerate() {
            b[12 + i] = *r as u8;
        }
        for (i, w) in self.bbp_rxinfo.iter().enumerate() {
            b[16 + 4 * i..20 + 4 * i].copy_from_slice(&w.to_le_bytes());
        }
        b
    }

    pub fn mpdu_len(&self) -> usize {
        ((self.ctl >> RXWI_CTL_MPDU_LEN_SHIFT) & RXWI_CTL_MPDU_LEN_MASK) as usize
    }

    pub fn crc_error(&self) -> bool {
        self.rxinfo & (RXINFO_CRCERR | RXINFO_ICVERR | RXINFO_MICERR) != 0
    }

    pub fn rssi_raw(&self) -> [i8; 2] {
        [self.rssi[0], self.rssi[1]]
    }

    /// Realtek `DESC_RATE` 와 같은 코드 공간으로 정규화한 수신 레이트:
    /// CCK 0x00..=0x03, OFDM 0x04..=0x0B, HT MCS0..31 0x0C..=0x2B, VHT nSS MCS0..9 0x2C + 10 * (n - 1).
    pub fn rate_code(&self) -> Option<u8> {
        let idx = (self.rate & 0x3f) as u8;
        match self.rate >> 13 {
            PHY_CCK => Some(idx & 3),
            PHY_OFDM if idx < 8 => Some(0x04 + idx),
            PHY_HT | PHY_HT_GF if idx < 32 => Some(0x0c + idx),
            PHY_VHT if idx & 0xf < 10 => Some(0x2c + 10 * ((idx >> 4) & 3) + (idx & 0xf)),
            _ => None,
        }
    }
}

/// 파싱된 RX 프레임. `payload` 는 L2 패딩을 제거한 802.11 MPDU (FCS 없음).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RxPacket {
    pub rxwi: RxWi,
    pub payload: Vec<u8>,
}

/// `mt76u_get_rx_entry_len` 검증 후 RXWI 와 MPDU 를 꺼낸다.
pub fn parse_rx_buffer(buf: &[u8]) -> Result<RxPacket, RxError> {
    if buf.len() < DMA_HDR_LEN + RXWI_SIZE + FCE_INFO_LEN {
        return Err(RxError::Short(buf.len()));
    }
    let dma_len = usize::from(u16::from_le_bytes([buf[0], buf[1]]));
    if dma_len < RXWI_SIZE || dma_len + DMA_HDR_LEN > buf.len() || dma_len % 4 != 0 {
        return Err(RxError::DmaLen { dma_len, buf_len: buf.len() });
    }
    let data = &buf[DMA_HDR_LEN..DMA_HDR_LEN + dma_len];
    let rxwi = RxWi::parse(data).ok_or(RxError::Short(buf.len()))?;
    let mut frame = &data[RXWI_SIZE..];
    let mpdu_len = rxwi.mpdu_len();
    let mut payload = Vec::with_capacity(mpdu_len);
    if rxwi.rxinfo & RXINFO_L2PAD != 0 {
        // mt76x02_remove_hdr_pad: the 2-byte pad follows the 802.11 header.
        let hdr = hdr_len(frame).ok_or(RxError::FrameType)?;
        if frame.len() < hdr + 2 {
            return Err(RxError::MpduLen { mpdu_len, available: frame.len().saturating_sub(2) });
        }
        payload.extend_from_slice(&frame[..hdr]);
        frame = &frame[hdr + 2..];
    }
    let rest = mpdu_len.checked_sub(payload.len()).filter(|&n| n <= frame.len());
    let Some(rest) = rest else {
        return Err(RxError::MpduLen { mpdu_len, available: payload.len() + frame.len() });
    };
    payload.extend_from_slice(&frame[..rest]);
    Ok(RxPacket { rxwi, payload })
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::tx::encode_rate;

    /// USB RX 버퍼를 만든다 (DMA 헤더 + RXWI + 프레임[+L2PAD] + 정렬 + FCE info).
    pub fn rx_buffer(frame: &[u8], rate: u16, rssi: [i8; 2], rxinfo: u32) -> Vec<u8> {
        let mut body = Vec::new();
        if rxinfo & RXINFO_L2PAD != 0 {
            let hdr = hdr_len(frame).unwrap();
            body.extend_from_slice(&frame[..hdr]);
            body.extend([0, 0]);
            body.extend_from_slice(&frame[hdr..]);
        } else {
            body.extend_from_slice(frame);
        }
        let rxwi = RxWi {
            rxinfo,
            ctl: 0xff | ((frame.len() as u32) << RXWI_CTL_MPDU_LEN_SHIFT),
            rate,
            rssi: [rssi[0], rssi[1], 0, 0],
            ..Default::default()
        };
        let mut data = rxwi.to_bytes().to_vec();
        data.extend(body);
        data.resize(data.len().next_multiple_of(4), 0);
        let mut buf = (data.len() as u32).to_le_bytes().to_vec();
        buf.extend(data);
        buf.extend([0, 0, 0, 0x08]); // FCE info
        buf
    }

    pub fn beacon(len: usize) -> Vec<u8> {
        let mut f = vec![0x80, 0, 0, 0, 0xff, 0xff, 0xff, 0xff, 0xff, 0xff, 2, 9, 8, 7, 6, 5, 2, 9, 8, 7, 6, 5, 0x10, 0];
        f.resize(len, 0x5a);
        f
    }

    #[test]
    fn rxwi_round_trip_and_rate_codes() {
        let w = RxWi {
            rxinfo: 0x4010,
            ctl: 37 << 16,
            tid_sn: 0x1230,
            rate: 0x4007,
            rssi: [-40, -50, 0, 0],
            bbp_rxinfo: [1, 2, 3, 4],
        };
        assert_eq!(RxWi::parse(&w.to_bytes()), Some(w));
        assert_eq!(RxWi::parse(&[0; 31]), None);
        assert_eq!(w.mpdu_len(), 37);
        let code = |rate| RxWi { rate, ..Default::default() }.rate_code();
        assert_eq!(code(encode_rate(PHY_CCK, 3, 0, false)), Some(0x03));
        assert_eq!(code(encode_rate(PHY_CCK, 9, 0, false)), Some(0x01));
        assert_eq!(code(encode_rate(PHY_OFDM, 0, 0, false)), Some(0x04));
        assert_eq!(code(encode_rate(PHY_OFDM, 7, 0, false)), Some(0x0b));
        assert_eq!(code(encode_rate(PHY_HT, 15, 1, true)), Some(0x1b));
        assert_eq!(code(encode_rate(PHY_VHT, 0x19, 2, false)), Some(0x2c + 10 + 9));
        assert_eq!(code(encode_rate(PHY_OFDM, 8, 0, false)), None);
        assert_eq!(code(encode_rate(PHY_VHT, 0x0a, 2, false)), None);
    }

    #[test]
    fn parses_frame_and_trims_alignment() {
        let f = beacon(37);
        let buf = rx_buffer(&f, 0x2000, [-40, -50], RXINFO_UNICAST);
        let p = parse_rx_buffer(&buf).unwrap();
        assert_eq!(p.payload, f);
        assert_eq!(p.rxwi.rate_code(), Some(0x04));
        assert_eq!(p.rxwi.rssi_raw(), [-40, -50]);
        assert!(!p.rxwi.crc_error());
    }

    #[test]
    fn removes_l2_pad_after_qos_header() {
        let mut f = vec![0x88, 0x02, 0, 0, 0x02, 1, 2, 3, 4, 5];
        f.resize(24, 0x11);
        f.extend([5, 0]);
        f.extend([0xab; 9]);
        let buf = rx_buffer(&f, 0x4003, [-60, 0], RXINFO_L2PAD);
        assert_eq!(parse_rx_buffer(&buf).unwrap().payload, f);
    }

    #[test]
    fn rejects_malformed_buffers() {
        let good = rx_buffer(&beacon(40), 0x2000, [-40, -40], 0);
        assert_eq!(parse_rx_buffer(&good[..39]), Err(RxError::Short(39)));
        let mut bad = good.clone();
        bad[0] = 0;
        bad[1] = 0;
        assert!(matches!(parse_rx_buffer(&bad), Err(RxError::DmaLen { .. })));
        let mut bad = good.clone();
        bad[0] += 2;
        assert!(matches!(parse_rx_buffer(&bad), Err(RxError::DmaLen { .. })));
        let mut bad = good.clone();
        bad[0] = 0xfc;
        bad[1] = 0x0f;
        assert!(matches!(parse_rx_buffer(&bad), Err(RxError::DmaLen { .. })));
        let mut bad = good.clone();
        bad[4 + 6..4 + 8].copy_from_slice(&200u16.to_le_bytes());
        assert!(matches!(parse_rx_buffer(&bad), Err(RxError::MpduLen { mpdu_len: 200, .. })));
        let mut bad = good;
        bad[4] = (RXINFO_L2PAD & 0xff) as u8;
        bad[5] = (RXINFO_L2PAD >> 8) as u8;
        bad[4 + RXWI_SIZE] = 0x0c; // reserved frame type
        assert_eq!(parse_rx_buffer(&bad), Err(RxError::FrameType));
    }
}
