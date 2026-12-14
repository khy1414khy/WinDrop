//! Bulk IN 버퍼(RX 집적, aggregation) 파싱.
//!
//! 버퍼 하나에 `[RX 디스크립터 24B][drvinfo(PHY status) N*8B][shift][프레임+FCS]` 가 반복되며,
//! 각 패킷은 128바이트 경계로 정렬된다. 첫 디스크립터의 `pkt_cnt` 가 집적된 패킷 수다.

use thiserror::Error;

pub const RX_DESC_LEN: usize = 24;
/// 집적 패킷 정렬 단위.
pub const RX_AGG_ALIGN: usize = 128;
pub const FCS_LEN: usize = 4;

// --- dword0 ---
const RXDW0_PKT_LEN_MASK: u32 = 0x3FFF;
const RXDW0_CRC32: u32 = 1 << 14;
const RXDW0_ICV_ERR: u32 = 1 << 15;
const RXDW0_DRVINFO_SHIFT: u32 = 16;
const RXDW0_DRVINFO_MASK: u32 = 0xF;
const RXDW0_SHIFT_SHIFT: u32 = 24;
const RXDW0_SHIFT_MASK: u32 = 0x3;
const RXDW0_PHY_STATUS: u32 = 1 << 26;
// --- dword2 ---
const RXDW2_PKT_CNT_SHIFT: u32 = 16;
// --- dword3 ---
const RXDW3_RXMCS_MASK: u32 = 0x3F;
const RXDW3_RXHT: u32 = 1 << 6;

/// `DESC_RATE_6M` 미만은 CCK.
const DESC_RATE_6M: u8 = 0x04;

#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum RxParseError {
    #[error("truncated RX descriptor at offset {offset}: {remaining} bytes left")]
    TruncatedDescriptor { offset: usize, remaining: usize },
    #[error("RX packet at offset {offset} needs {needed} bytes, only {remaining} left")]
    TruncatedPacket { offset: usize, needed: usize, remaining: usize },
    #[error("RX packet at offset {offset} has invalid length {len}")]
    InvalidLength { offset: usize, len: usize },
}

/// RX 디스크립터에서 추출한 필드.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RxDesc {
    pub pkt_len: usize,
    pub crc_err: bool,
    pub icv_err: bool,
    pub drvinfo_len: usize,
    pub shift: usize,
    pub phy_status: bool,
    pub pkt_cnt: u8,
    pub rate: u8,
    pub ht: bool,
    pub tsfl: u32,
}

impl RxDesc {
    pub fn parse(d: &[u8; RX_DESC_LEN]) -> Self {
        let dw = |i: usize| u32::from_le_bytes([d[i * 4], d[i * 4 + 1], d[i * 4 + 2], d[i * 4 + 3]]);
        let (dw0, dw2, dw3) = (dw(0), dw(2), dw(3));
        Self {
            pkt_len: (dw0 & RXDW0_PKT_LEN_MASK) as usize,
            crc_err: dw0 & RXDW0_CRC32 != 0,
            icv_err: dw0 & RXDW0_ICV_ERR != 0,
            drvinfo_len: (((dw0 >> RXDW0_DRVINFO_SHIFT) & RXDW0_DRVINFO_MASK) * 8) as usize,
            shift: ((dw0 >> RXDW0_SHIFT_SHIFT) & RXDW0_SHIFT_MASK) as usize,
            phy_status: dw0 & RXDW0_PHY_STATUS != 0,
            pkt_cnt: (dw2 >> RXDW2_PKT_CNT_SHIFT) as u8,
            rate: (dw3 & RXDW3_RXMCS_MASK) as u8,
            ht: dw3 & RXDW3_RXHT != 0,
            tsfl: dw(5),
        }
    }

    pub fn is_cck(&self) -> bool {
        !self.ht && self.rate < DESC_RATE_6M
    }
}

/// 집적 버퍼에서 잘라낸 패킷 하나.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RxPacket<'a> {
    pub desc: RxDesc,
    /// drvinfo 영역 (PHY status 가 첨부된 경우).
    pub phy_status: Option<&'a [u8]>,
    /// FCS 포함 802.11 프레임.
    pub frame: &'a [u8],
}

impl<'a> RxPacket<'a> {
    /// FCS 를 제거한 MAC 프레임.
    pub fn payload(&self) -> &'a [u8] {
        &self.frame[..self.frame.len().saturating_sub(FCS_LEN)]
    }

    /// PHY status 기반 RSSI (dBm).
    pub fn rssi_dbm(&self) -> Option<i8> {
        let ps = self.phy_status?;
        let dbm: i32 = if self.desc.is_cck() {
            let agc = *ps.get(5)? as i32;
            let gain = agc & 0x3E;
            match agc & 0xC0 {
                0xC0 => -46 - gain,
                0x80 => -26 - gain,
                0x40 => -12 - gain,
                _ => 16 - gain,
            }
        } else {
            ((*ps.get(4)? as i32) >> 1) - 110
        };
        Some(dbm.clamp(i8::MIN as i32, i8::MAX as i32) as i8)
    }
}

/// 집적 버퍼 순회자. 손상된 입력을 만나면 오류를 한 번 반환하고 종료한다.
pub struct RxAggIter<'a> {
    buf: &'a [u8],
    offset: usize,
    remaining: Option<u8>,
    done: bool,
}

pub fn parse_rx_aggregate(buf: &[u8]) -> RxAggIter<'_> {
    RxAggIter { buf, offset: 0, remaining: None, done: false }
}

impl<'a> RxAggIter<'a> {
    fn fail(&mut self, e: RxParseError) -> Option<Result<RxPacket<'a>, RxParseError>> {
        self.done = true;
        Some(Err(e))
    }
}

impl<'a> Iterator for RxAggIter<'a> {
    type Item = Result<RxPacket<'a>, RxParseError>;

    fn next(&mut self) -> Option<Self::Item> {
        if self.done || self.buf.is_empty() || self.remaining == Some(0) {
            return None;
        }
        let offset = self.offset;
        let rest = self.buf.get(offset..).unwrap_or_default();
        let Some(raw) = rest.first_chunk::<RX_DESC_LEN>() else {
            return self.fail(RxParseError::TruncatedDescriptor { offset, remaining: rest.len() });
        };
        let desc = RxDesc::parse(raw);
        // pkt_cnt 는 첫 디스크립터에서만 유효하다. 0 은 단일 패킷으로 취급.
        let remaining = *self.remaining.get_or_insert(desc.pkt_cnt.max(1));

        if desc.pkt_len < FCS_LEN {
            return self.fail(RxParseError::InvalidLength { offset, len: desc.pkt_len });
        }
        let info_end = RX_DESC_LEN + desc.drvinfo_len;
        let start = info_end + desc.shift;
        let end = start + desc.pkt_len;
        if end > rest.len() {
            return self.fail(RxParseError::TruncatedPacket { offset, needed: end, remaining: rest.len() });
        }

        let packet = RxPacket {
            desc,
            phy_status: (desc.phy_status && desc.drvinfo_len > 0).then(|| &rest[RX_DESC_LEN..info_end]),
            frame: &rest[start..end],
        };
        self.remaining = Some(remaining - 1);
        self.offset += end.next_multiple_of(RX_AGG_ALIGN);
        Some(Ok(packet))
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// 테스트용 RX 패킷 인코더 (128B 정렬 패딩 포함).
    pub(crate) struct RxBuilder {
        pub buf: Vec<u8>,
        count: u8,
    }

    impl RxBuilder {
        pub fn new() -> Self {
            Self { buf: Vec::new(), count: 0 }
        }

        /// `frame` 은 FCS 제외; 더미 FCS 4바이트를 붙인다.
        pub fn push(&mut self, frame: &[u8], pwdb: Option<u8>, crc_err: bool, tsfl: u32, rate: u8) -> &mut Self {
            let start = self.buf.len().next_multiple_of(RX_AGG_ALIGN);
            self.buf.resize(start, 0);
            let pkt_len = frame.len() + FCS_LEN;
            let drvinfo_units = if pwdb.is_some() { 4u32 } else { 0 };
            let mut dw0 = pkt_len as u32 | (drvinfo_units << RXDW0_DRVINFO_SHIFT);
            if pwdb.is_some() {
                dw0 |= RXDW0_PHY_STATUS;
            }
            if crc_err {
                dw0 |= RXDW0_CRC32;
            }
            let mut dws = [0u32; 6];
            dws[0] = dw0;
            dws[3] = rate as u32;
            dws[5] = tsfl;
            for v in dws {
                self.buf.extend_from_slice(&v.to_le_bytes());
            }
            if let Some(p) = pwdb {
                let mut info = [0u8; 32];
                info[4] = p;
                info[5] = p;
                self.buf.extend_from_slice(&info);
            }
            self.buf.extend_from_slice(frame);
            self.buf.extend_from_slice(&[0xDE, 0xAD, 0xBE, 0xEF]);
            self.count += 1;
            self
        }

        /// 첫 디스크립터에 `pkt_cnt` 기록 후 버퍼 반환.
        pub fn finish(&mut self) -> Vec<u8> {
            let mut b = std::mem::take(&mut self.buf);
            if b.len() >= RX_DESC_LEN {
                b[8 + 2] = self.count;
            }
            b
        }
    }

    fn frame(tag: u8, len: usize) -> Vec<u8> {
        (0..len).map(|i| tag.wrapping_add(i as u8)).collect()
    }

    #[test]
    fn single_packet_with_phy_status() {
        let f = frame(0x80, 40);
        let buf = RxBuilder::new().push(&f, Some(100), false, 0x1234_5678, 0x0B).finish();
        let pkts: Vec<_> = parse_rx_aggregate(&buf).collect::<Result<_, _>>().unwrap();
        assert_eq!(pkts.len(), 1);
        let p = pkts[0];
        assert_eq!(p.payload(), &f[..]);
        assert_eq!(p.frame.len(), 44);
        assert_eq!(p.desc.tsfl, 0x1234_5678);
        assert_eq!(p.desc.drvinfo_len, 32);
        assert!(!p.desc.is_cck());
        assert_eq!(p.rssi_dbm(), Some(50 - 110));
    }

    #[test]
    fn aggregated_multi_frame_buffer() {
        let (a, b, c) = (frame(1, 30), frame(2, 200), frame(3, 10));
        let buf = RxBuilder::new()
            .push(&a, Some(120), false, 10, 0x04)
            .push(&b, None, true, 20, 0x0C)
            .push(&c, Some(0x80 | 0x10), false, 30, 0x00)
            .finish();
        // 두 번째 패킷은 128, 세 번째는 정렬 경계(128 + 24 + 204 → 384)에서 시작.
        assert_eq!(buf[8 + 2], 3);
        let pkts: Vec<_> = parse_rx_aggregate(&buf).collect::<Result<_, _>>().unwrap();
        assert_eq!(pkts.len(), 3);
        assert_eq!(pkts[0].payload(), &a[..]);
        assert_eq!(pkts[1].payload(), &b[..]);
        assert_eq!(pkts[2].payload(), &c[..]);
        assert_eq!(pkts.iter().map(|p| p.desc.tsfl).collect::<Vec<_>>(), [10, 20, 30]);
        assert!(pkts[1].desc.crc_err);
        assert_eq!(pkts[1].rssi_dbm(), None);
        assert_eq!(pkts[0].rssi_dbm(), Some(-50));
        // CCK (rate 0): agc 0x90 → 0x80 그룹, gain 0x10 → -26 - 16
        assert!(pkts[2].desc.is_cck());
        assert_eq!(pkts[2].rssi_dbm(), Some(-42));
    }

    #[test]
    fn pkt_cnt_limits_iteration_and_trailing_padding_ignored() {
        let mut b = RxBuilder::new();
        b.push(&frame(1, 20), None, false, 0, 4).push(&frame(2, 20), None, false, 0, 4);
        let mut buf = b.finish();
        buf[8 + 2] = 1; // HW 가 1개만 보고
        assert_eq!(parse_rx_aggregate(&buf).count(), 1);

        // pkt_cnt=0 은 단일 패킷
        buf[8 + 2] = 0;
        assert_eq!(parse_rx_aggregate(&buf).count(), 1);
        assert_eq!(parse_rx_aggregate(&[]).count(), 0);
    }

    #[test]
    fn malformed_truncated_descriptor() {
        let r: Vec<_> = parse_rx_aggregate(&[0u8; 10]).collect();
        assert_eq!(r, vec![Err(RxParseError::TruncatedDescriptor { offset: 0, remaining: 10 })]);
    }

    #[test]
    fn malformed_length_exceeds_buffer() {
        let mut buf = RxBuilder::new().push(&frame(1, 100), Some(1), false, 0, 4).finish();
        buf.truncate(RX_DESC_LEN + 32 + 50);
        let r: Vec<_> = parse_rx_aggregate(&buf).collect();
        assert_eq!(r.len(), 1);
        assert!(matches!(r[0], Err(RxParseError::TruncatedPacket { offset: 0, needed: 160, remaining: 106 })));
    }

    #[test]
    fn malformed_zero_and_short_length() {
        let mut buf = vec![0u8; 64];
        buf[8 + 2] = 2;
        let r: Vec<_> = parse_rx_aggregate(&buf).collect();
        assert_eq!(r, vec![Err(RxParseError::InvalidLength { offset: 0, len: 0 })]);
        buf[0] = 3; // FCS 보다 짧음
        assert!(matches!(parse_rx_aggregate(&buf).next(), Some(Err(RxParseError::InvalidLength { len: 3, .. }))));
    }

    #[test]
    fn malformed_second_packet_keeps_first() {
        let mut b = RxBuilder::new();
        b.push(&frame(1, 40), None, false, 0, 4).push(&frame(2, 40), None, false, 0, 4);
        let mut buf = b.finish();
        buf.truncate(RX_AGG_ALIGN + 12); // 두 번째 디스크립터가 잘림
        let r: Vec<_> = parse_rx_aggregate(&buf).collect();
        assert_eq!(r.len(), 2);
        assert!(r[0].is_ok());
        assert_eq!(r[1], Err(RxParseError::TruncatedDescriptor { offset: 128, remaining: 12 }));
    }

    #[test]
    fn missing_second_descriptor_reports_one_error_with_or_without_padding() {
        let payload = frame(1, 40);
        let mut buf = RxBuilder::new().push(&payload, None, false, 0, 4).finish();
        buf[10] = 2;
        for len in [buf.len(), RX_AGG_ALIGN - 1, RX_AGG_ALIGN] {
            buf.resize(len, 0);
            let mut packets = parse_rx_aggregate(&buf);
            assert_eq!(packets.next().unwrap().unwrap().payload(), payload.as_slice());
            assert_eq!(packets.next(), Some(Err(RxParseError::TruncatedDescriptor {
                offset: RX_AGG_ALIGN,
                remaining: 0,
            })));
            assert_eq!(packets.next(), None);
        }
    }

    #[test]
    fn garbage_input_never_panics() {
        let mut seed = 0x1234_5678u32;
        for len in 0..600 {
            let buf: Vec<u8> = (0..len)
                .map(|_| {
                    seed ^= seed << 13;
                    seed ^= seed >> 17;
                    seed ^= seed << 5;
                    seed as u8
                })
                .collect();
            for p in parse_rx_aggregate(&buf).flatten() {
                let _ = (p.payload(), p.rssi_dbm());
            }
        }
    }
}
