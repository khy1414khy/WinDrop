//! RTL8821C 24바이트 RX 디스크립터 + USB RX 집적 파싱 (`rx.h`, `rx.c`, usb.c `rtw_usb_rx_handler`,
//! rtw8821c.c `query_phy_status`).

use thiserror::Error;

use crate::regs::PHY_STATUS_SIZE;

pub const RX_DESC_SIZE: usize = 24;
/// FCS를 포함한 VHT MPDU 최대 길이.
pub const MAX_RX_PKT_LEN: usize = 11_454;
pub const FCS_LEN: usize = 4;
const DESC_RATE_MAX: u8 = 0x36; // VHT 1SS MCS9 + 1

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct RxDesc {
    pub pkt_len: usize,
    pub crc_err: bool,
    pub icv_err: bool,
    /// 8바이트 단위를 바이트로 환산한 drv-info(phy status) 크기.
    pub drv_info_size: usize,
    pub shift: usize,
    pub phy_status: bool,
    pub swdec: bool,
    pub is_c2h: bool,
    pub rate: u8,
    pub tsfl: u32,
}

#[derive(Debug, Error, PartialEq, Eq)]
pub enum RxError {
    #[error("RX buffer too short ({0} bytes)")]
    Short(usize),
    #[error("RX packet length {0} out of range")]
    BadLength(usize),
    #[error("invalid RX driver info size ({0} bytes)")]
    BadDriverInfo(usize),
    #[error("unknown RX descriptor rate {0:#x}")]
    BadRate(u8),
}

fn w(buf: &[u8], i: usize) -> u32 {
    u32::from_le_bytes(buf[i * 4..i * 4 + 4].try_into().unwrap())
}

impl RxDesc {
    pub fn parse(b: &[u8]) -> Result<Self, RxError> {
        if b.len() < RX_DESC_SIZE {
            return Err(RxError::Short(b.len()));
        }
        let w0 = w(b, 0);
        let desc = Self {
            pkt_len: (w0 & 0x3FFF) as usize,
            crc_err: w0 & (1 << 14) != 0,
            icv_err: w0 & (1 << 15) != 0,
            drv_info_size: (((w0 >> 16) & 0xF) as usize) * 8,
            shift: ((w0 >> 24) & 0x3) as usize,
            phy_status: w0 & (1 << 26) != 0,
            swdec: w0 & (1 << 27) != 0,
            is_c2h: w(b, 2) & (1 << 28) != 0,
            rate: (w(b, 3) & 0x7F) as u8,
            tsfl: w(b, 5),
        };
        if !desc.is_c2h && (desc.rate >= DESC_RATE_MAX || (0x14..0x2c).contains(&desc.rate)) {
            return Err(RxError::BadRate(desc.rate));
        }
        if (desc.drv_info_size != 0 && desc.drv_info_size != usize::from(PHY_STATUS_SIZE) * 8)
            || (desc.phy_status && desc.drv_info_size == 0)
        {
            return Err(RxError::BadDriverInfo(desc.drv_info_size));
        }
        if desc.pkt_len == 0 || desc.pkt_len > MAX_RX_PKT_LEN || (!desc.is_c2h && desc.pkt_len <= FCS_LEN) {
            return Err(RxError::BadLength(desc.pkt_len));
        }
        Ok(desc)
    }
}

/// 하나의 RX 패킷 (집적 버퍼 내 위치 포함).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RxPacket<'a> {
    pub desc: RxDesc,
    pub phy_status: &'a [u8],
    /// FCS를 포함한 802.11 프레임 또는 펌웨어의 C2H 메시지.
    pub frame: &'a [u8],
}

impl RxPacket<'_> {
    /// 802.11 MAC 프레임에서 FCS를 제거한다. C2H 메시지는 전체를 반환한다.
    pub fn payload(&self) -> &[u8] {
        if self.desc.is_c2h {
            self.frame
        } else {
            &self.frame[..self.frame.len().saturating_sub(FCS_LEN)]
        }
    }

    /// Linux rtw8821c query_phy_status_page0/page1, RF path A only.
    pub fn rssi_dbm(&self, rfe: u8) -> Option<i8> {
        if !self.desc.phy_status {
            return None;
        }
        let p = self.phy_status;
        match p.first()? & 15 {
            0 => {
                let gain: &[i8] = if rfe == 0 {
                    &[22, 8, -6, -22, -31, -40, -46, -52]
                } else {
                    &[10, 6, 2, -2, -6, -10, -14, -17, -20, -24, -28, -31, -34, -37, -40, -44]
                };
                let v = *p.get(13)?;
                let lna = (v >> 5) | ((p.get(14)? >> 4) & 8);
                Some(gain.get(usize::from(lna)).map_or(-120, |g| g - 2 * (v & 31) as i8))
            }
            1 => Some((i16::from(*p.get(1)?) - 110).clamp(-120, 127) as i8),
            _ => None,
        }
    }
}

/// USB bulk IN 집적 버퍼를 8바이트 정렬 단위로 분리 (`rtw_usb_rx_handler` 루프).
pub fn parse_rx_aggregate(buf: &[u8]) -> Vec<Result<RxPacket<'_>, RxError>> {
    rx_packets(buf).collect()
}

pub(crate) fn rx_packets(mut buf: &[u8]) -> impl Iterator<Item = Result<RxPacket<'_>, RxError>> {
    std::iter::from_fn(move || {
        if buf.is_empty() {
            return None;
        }
        let packet = (|| {
            let desc = RxDesc::parse(buf)?;
            let phy_start = RX_DESC_SIZE + desc.shift;
            let frame_start = phy_start + desc.drv_info_size;
            let end = frame_start + desc.pkt_len;
            let frame = buf.get(frame_start..end).ok_or(RxError::BadLength(desc.pkt_len))?;
            let phy_status = &buf[phy_start..frame_start];
            buf = buf.get(end.next_multiple_of(8)..).unwrap_or_default();
            Ok(RxPacket { desc, phy_status, frame })
        })();
        if packet.is_err() {
            buf = &[];
        }
        Some(packet)
    })
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;

    /// 테스트용 RX 집적 버퍼 생성기.
    pub struct RxBuilder(pub Vec<u8>);

    impl RxBuilder {
        pub fn new() -> Self {
            Self(Vec::new())
        }
        /// `frame` 뒤에 FCS 4바이트를 붙여 기록. `pwdb` 가 있으면 page1 phy status(32B) 포함.
        pub fn push(&mut self, frame: &[u8], pwdb: Option<(u8, u8)>, crc: bool, tsf: u32, rate: u8) -> &mut Self {
            while !self.0.len().is_multiple_of(8) {
                self.0.push(0);
            }
            let len = frame.len() + FCS_LEN;
            let drv = if pwdb.is_some() { 4u32 } else { 0 };
            let mut w0 = len as u32 | (drv << 16) | ((crc as u32) << 14);
            if pwdb.is_some() {
                w0 |= 1 << 26;
            }
            let mut d = [0u8; RX_DESC_SIZE];
            d[0..4].copy_from_slice(&w0.to_le_bytes());
            d[12] = rate;
            d[20..24].copy_from_slice(&tsf.to_le_bytes());
            self.0.extend_from_slice(&d);
            if let Some((a, b)) = pwdb {
                let mut p = [0u8; 32];
                p[0] = 1;
                p[1] = a;
                p[2] = b;
                self.0.extend_from_slice(&p);
            }
            self.0.extend_from_slice(frame);
            self.0.extend_from_slice(&[0xDE, 0xAD, 0xBE, 0xEF]);
            self
        }
        pub fn finish(&self) -> Vec<u8> {
            self.0.clone()
        }
    }

    #[test]
    fn aggregate_split_with_phy_status_and_alignment() {
        let mut b = RxBuilder::new();
        b.push(&[0x80; 37], Some((60, 50)), false, 1000, 0x04)
            .push(&[0x08; 20], None, true, 2000, 0x0C);
        let buf = b.finish();
        let pkts = parse_rx_aggregate(&buf);
        assert_eq!(pkts.len(), 2);
        let a = pkts[0].as_ref().unwrap();
        assert_eq!(a.payload(), &[0x80; 37][..]);
        assert_eq!(a.desc.drv_info_size, 32);
        assert_eq!(a.desc.tsfl, 1000);
        assert_eq!(a.rssi_dbm(0), Some(-50));
        let c = pkts[1].as_ref().unwrap();
        assert!(c.desc.crc_err);
        assert_eq!((c.desc.rate, c.rssi_dbm(0)), (0x0C, None));
    }

    #[test]
    fn cck_rssi_uses_the_board_lna_table_and_both_index_fields() {
        let mut b = RxBuilder::new();
        b.push(&[0; 24], Some((99, 99)), false, 0, 1);
        b.0[RX_DESC_SIZE] = 0;
        b.0[RX_DESC_SIZE + 13] = (1 << 5) | 3;
        let read = |bytes: &[u8], rfe| parse_rx_aggregate(bytes)[0].as_ref().unwrap().rssi_dbm(rfe);
        assert_eq!(read(&b.0, 0), Some(2));
        assert_eq!(read(&b.0, 2), Some(0));
        b.0[RX_DESC_SIZE + 14] = 0x80;
        assert_eq!(read(&b.0, 0), Some(-120));
        assert_eq!(read(&b.0, 2), Some(-30));
    }

    #[test]
    fn truncated_buffer_reports_error() {
        let mut b = RxBuilder::new();
        b.push(&[1; 100], None, false, 0, 4);
        let buf = b.finish();
        assert!(matches!(
            parse_rx_aggregate(&buf[..60])[0],
            Err(RxError::BadLength(104))
        ));
        assert!(matches!(parse_rx_aggregate(&buf[..7])[0], Err(RxError::Short(7))));
    }

    #[test]
    fn partial_second_descriptor_is_reported_after_alignment_padding() {
        let mut b = RxBuilder::new();
        b.push(&[1; 23], None, false, 0, 4);
        let aligned = b.0.len().next_multiple_of(8);
        while b.0.len() < aligned {
            assert_eq!(parse_rx_aggregate(&b.0).len(), 1);
            b.0.push(0);
        }
        b.0.extend_from_slice(&[0; RX_DESC_SIZE - 1]);
        let records = parse_rx_aggregate(&b.0);
        assert_eq!(records.len(), 2);
        assert_eq!(records[0].as_ref().unwrap().payload(), &[1; 23]);
        assert_eq!(records[1], Err(RxError::Short(RX_DESC_SIZE - 1)));
    }

    #[test]
    fn descriptor_validates_mpdu_length_rate_and_driver_info() {
        let mut d = [0; RX_DESC_SIZE];
        d[..2].copy_from_slice(&(MAX_RX_PKT_LEN as u16).to_le_bytes());
        d[12] = DESC_RATE_MAX - 1;
        assert!(RxDesc::parse(&d).is_ok());
        d[..2].copy_from_slice(&(MAX_RX_PKT_LEN as u16 + 1).to_le_bytes());
        assert_eq!(RxDesc::parse(&d), Err(RxError::BadLength(MAX_RX_PKT_LEN + 1)));
        d[..2].copy_from_slice(&28u16.to_le_bytes());
        d[12] = DESC_RATE_MAX;
        assert_eq!(RxDesc::parse(&d), Err(RxError::BadRate(DESC_RATE_MAX)));
        d[12] = 4;
        d[2] = 1;
        assert_eq!(RxDesc::parse(&d), Err(RxError::BadDriverInfo(8)));
        d[2] = 0;
        d[3] = 1 << 2;
        assert_eq!(RxDesc::parse(&d), Err(RxError::BadDriverInfo(0)));
    }

    #[test]
    fn short_firmware_event_has_no_fcs() {
        let mut b = vec![0; RX_DESC_SIZE];
        b[0] = 2;
        b.extend_from_slice(&[0x12, 0x34]);
        assert_eq!(parse_rx_aggregate(&b), [Err(RxError::BadLength(2))]);
        b[11] = 1 << 4;
        let packets = parse_rx_aggregate(&b);
        assert_eq!(packets[0].as_ref().unwrap().payload(), &[0x12, 0x34]);
    }

    #[test]
    fn shift_precedes_phy_status_for_cck_ofdm_ht_and_vht() {
        for (page, rate, expected) in [(0, 1, 22), (1, 4, -60), (1, 0x13, -60), (1, 0x2c, -60)] {
            let mut b = RxBuilder::new();
            b.push(&[0xd0; 24], Some((50, 68)), false, 89, rate);
            b.0[RX_DESC_SIZE] = page;
            b.0[3] |= 2;
            b.0.splice(RX_DESC_SIZE..RX_DESC_SIZE, [0xff; 2]);
            let p = parse_rx_aggregate(&b.0).pop().unwrap().unwrap();
            assert_eq!(p.rssi_dbm(0), Some(expected));
            assert_eq!(p.payload(), &[0xd0; 24]);
        }
    }
}
