//! RTL8821C 48바이트 TX 디스크립터 (rtw88 `tx.h`/`tx.c` `rtw_tx_fill_tx_desc`,
//! `fill_txdesc_checksum_common`, usb.c `rtw_usb_fill_tx_checksum`).

use radio_phy::{ChannelWidth, TxRate};

use crate::error::{DriverError, Result};

pub const TX_DESC_SIZE: usize = 48;
/// PKT_OFFSET 단위(8바이트). USB 전송 길이가 MPS 배수가 되면 8바이트 패딩으로 ZLP 를 피한다.
pub const PKT_OFFSET_UNIT: usize = 8;
// The caller supplies an MPDU without the FCS that the MAC appends.
pub const MAX_FRAME_LEN: usize = crate::rx::MAX_RX_PKT_LEN - crate::rx::FCS_LEN;

pub const QSEL_TID0: u8 = 0;
pub const QSEL_BEACON: u8 = 16;
pub const QSEL_HIGH: u8 = 17;
pub const QSEL_MGMT: u8 = 18;
pub const QSEL_H2C: u8 = 19;

pub const DESC_RATE6M: u8 = 0x04;
pub const DESC_RATE12M: u8 = 0x06;
pub const DESC_RATE24M: u8 = 0x08;
pub const DESC_RATE54M: u8 = 0x0B;
pub const DESC_RATEMCS0: u8 = 0x0C;
pub const DESC_RATEVHT1SS_MCS0: u8 = 0x2C;

pub const RATEID_BGN_40M_1SS: u8 = 1;
pub const RATEID_BGN_20M_1SS: u8 = 3;
pub const RATEID_G: u8 = 7;

/// 디스크립터 레이트 필드 값.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DescRate {
    pub rate: u8,
    pub bw: u8,
    pub short_gi: bool,
    pub rate_id: u8,
}

/// `TxRate` → DATARATE / DATA_BW / DATA_SHORT / RATE_ID.
pub fn map_rate(rate: TxRate) -> Result<DescRate> {
    let legacy = |r| DescRate {
        rate: r,
        bw: 0,
        short_gi: false,
        rate_id: RATEID_G,
    };
    Ok(match rate {
        TxRate::Ofdm6M => legacy(DESC_RATE6M),
        TxRate::Ofdm12M => legacy(DESC_RATE12M),
        TxRate::Ofdm24M => legacy(DESC_RATE24M),
        TxRate::Ofdm54M => legacy(DESC_RATE54M),
        TxRate::HtMcs0 => DescRate {
            rate: DESC_RATEMCS0,
            bw: 0,
            short_gi: false,
            rate_id: RATEID_BGN_20M_1SS,
        },
        TxRate::HtMcs7 => DescRate {
            rate: DESC_RATEMCS0 + 7,
            bw: 0,
            short_gi: false,
            rate_id: RATEID_BGN_20M_1SS,
        },
        TxRate::Mcs { mcs, width, short_gi } => {
            if mcs > 7 {
                return Err(DriverError::Unsupported(format!("HT MCS{mcs} (1SS max = MCS7)")));
            }
            let (bw, rate_id) = match width {
                ChannelWidth::Bw20 => (0, RATEID_BGN_20M_1SS),
                ChannelWidth::Bw40 => (1, RATEID_BGN_40M_1SS),
                ChannelWidth::Bw80 => return Err(DriverError::Unsupported("HT MCS supports only 20 or 40 MHz".into())),
            };
            DescRate {
                rate: DESC_RATEMCS0 + mcs,
                bw,
                short_gi,
                rate_id,
            }
        }
    })
}

/// 802.11 frame control 로 QSEL 결정 (`rtw_usb_tx_queue_mapping_to_qsel`): mgmt/ctrl → MGMT,
/// QoS data → TID, 그 외 data → TID0(BE).
pub fn frame_qsel(frame: &[u8]) -> u8 {
    let Some(&fc) = frame.first() else { return QSEL_TID0 };
    let ftype = (fc >> 2) & 0x3;
    match ftype {
        0 | 1 => QSEL_MGMT,
        2 if fc & 0x80 != 0 && frame.len() >= 26 => {
            let hdr_len = if frame[1] & 0x03 == 0x03 { 30 } else { 24 };
            frame.get(hdr_len).map_or(QSEL_TID0, |q| q & 0x0F)
        }
        _ => QSEL_TID0,
    }
}

fn put(desc: &mut [u8], word: usize, v: u32) {
    let off = word * 4;
    let cur = u32::from_le_bytes(desc[off..off + 4].try_into().unwrap());
    desc[off..off + 4].copy_from_slice(&(cur | v).to_le_bytes());
}

/// 첫 32바이트(16 word) XOR 체크섬을 w7[15:0] 에 채운다 (`fill_txdesc_checksum_common`).
pub fn fill_checksum(desc: &mut [u8]) {
    desc[28] = 0;
    desc[29] = 0;
    let mut sum = 0u16;
    for i in 0..16 {
        sum ^= u16::from_le_bytes([desc[i * 2], desc[i * 2 + 1]]);
    }
    desc[28..30].copy_from_slice(&sum.to_le_bytes());
}

/// TX 디스크립터 필드 묶음 (`struct rtw_tx_pkt_info` 의 사용 부분).
#[derive(Debug, Clone, Copy, Default)]
pub struct TxPktInfo {
    pub tx_pkt_size: u16,
    pub offset: u8,
    pub pkt_offset: u8,
    pub bmc: bool,
    pub ls: bool,
    pub dis_qselseq: bool,
    pub qsel: u8,
    pub rate_id: u8,
    pub use_rate: bool,
    pub dis_rate_fallback: bool,
    pub rate: u8,
    pub short_gi: bool,
    pub bw: u8,
    pub en_hwseq: bool,
    pub seq: u16,
}

/// USB 단일 패킷용 디스크립터. rtw88은 복수 패킷 집계에서만 DMA_TXAGG_NUM을 쓴다.
pub fn fill_tx_desc(info: &TxPktInfo) -> [u8; TX_DESC_SIZE] {
    let mut d = [0u8; TX_DESC_SIZE];
    put(
        &mut d,
        0,
        info.tx_pkt_size as u32
            | (info.offset as u32) << 16
            | (info.bmc as u32) << 24
            | (info.ls as u32) << 26
            | (info.dis_qselseq as u32) << 31,
    );
    let more_data = info.qsel == QSEL_HIGH;
    put(
        &mut d,
        1,
        (info.qsel as u32 & 0x1F) << 8
            | (info.rate_id as u32 & 0x1F) << 16
            | (info.pkt_offset as u32 & 0x1F) << 24
            | (more_data as u32) << 29,
    );
    put(
        &mut d,
        3,
        (info.use_rate as u32) << 8 | (info.dis_rate_fallback as u32) << 10,
    );
    put(&mut d, 4, info.rate as u32 & 0x7F);
    put(&mut d, 5, (info.short_gi as u32) << 4 | (info.bw as u32 & 0x3) << 5);
    put(&mut d, 8, (info.en_hwseq as u32) << 15);
    put(&mut d, 9, (info.seq as u32 & 0xFFF) << 12);
    fill_checksum(&mut d);
    d
}

/// raw 802.11 프레임(FCS 제외) → `(qsel, 디스크립터 + [8B 패딩] + 프레임)`.
pub fn build_tx_packet(frame: &[u8], rate: TxRate, mps: usize) -> Result<(u8, Vec<u8>)> {
    if frame.len() < 10 || frame.len() > MAX_FRAME_LEN {
        return Err(DriverError::InvalidFrame(frame.len()));
    }
    let r = map_rate(rate)?;
    let qsel = frame_qsel(frame);
    if (8..16).contains(&qsel) {
        return Err(DriverError::Unsupported(format!("no TX queue for QoS TID {qsel}")));
    }
    let seq = if frame.len() >= 24 {
        u16::from_le_bytes([frame[22], frame[23]]) >> 4
    } else {
        0
    };
    let pad = mps > 0 && (TX_DESC_SIZE + frame.len()).is_multiple_of(mps);
    let bmc = frame[4] & 0x01 != 0;
    let info = TxPktInfo {
        tx_pkt_size: frame.len() as u16,
        offset: (TX_DESC_SIZE + if pad { PKT_OFFSET_UNIT } else { 0 }) as u8,
        pkt_offset: pad as u8,
        bmc,
        ls: true,
        dis_qselseq: qsel == QSEL_MGMT,
        qsel,
        rate_id: r.rate_id,
        use_rate: true,
        // 브로드캐스트/멀티캐스트는 고정 레이트를 유지하고, 유니캐스트는 ACK 실패 시 하드웨어 레이트 폴백을 허용한다.
        dis_rate_fallback: bmc,
        rate: r.rate,
        short_gi: r.short_gi,
        bw: r.bw,
        en_hwseq: false,
        seq,
    };
    let mut pkt = Vec::with_capacity(TX_DESC_SIZE + PKT_OFFSET_UNIT + frame.len());
    pkt.extend_from_slice(&fill_tx_desc(&info));
    if pad {
        pkt.extend_from_slice(&[0u8; PKT_OFFSET_UNIT]);
    }
    pkt.extend_from_slice(frame);
    Ok((qsel, pkt))
}

/// 예약 페이지(펌웨어 청크) 패킷: QSEL_BEACON, OFFSET = 48, LS (`rtw_usb_write_data_rsvd_page`).
pub fn build_rsvd_page_packet(data: &[u8]) -> Vec<u8> {
    let info = TxPktInfo {
        tx_pkt_size: data.len() as u16,
        offset: TX_DESC_SIZE as u8,
        ls: true,
        qsel: QSEL_BEACON,
        ..Default::default()
    };
    let mut pkt = Vec::with_capacity(TX_DESC_SIZE + data.len());
    pkt.extend_from_slice(&fill_tx_desc(&info));
    pkt.extend_from_slice(data);
    pkt
}

/// 디스크립터 word 읽기 (테스트/디버그용).
pub fn desc_word(pkt: &[u8], word: usize) -> u32 {
    u32::from_le_bytes(pkt[word * 4..word * 4 + 4].try_into().unwrap())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn beacon(len: usize) -> Vec<u8> {
        let mut f = vec![0u8; len];
        f[0] = 0x80;
        f[4..10].fill(0xFF);
        f[22..24].copy_from_slice(&(0x123u16 << 4).to_le_bytes());
        f
    }

    #[test]
    fn descriptor_fields_and_checksum() {
        let (qsel, pkt) = build_tx_packet(&beacon(100), TxRate::Ofdm6M, 512).unwrap();
        assert_eq!(qsel, QSEL_MGMT);
        assert_eq!(pkt.len(), TX_DESC_SIZE + 100);
        let w0 = desc_word(&pkt, 0);
        assert_eq!(w0 & 0xFFFF, 100);
        assert_eq!((w0 >> 16) & 0xFF, 48);
        assert_ne!(w0 & (1 << 24), 0, "BMC");
        assert_ne!(w0 & (1 << 26), 0, "LS");
        assert_eq!((desc_word(&pkt, 1) >> 8) & 0x1F, QSEL_MGMT as u32);
        let w3 = desc_word(&pkt, 3);
        assert_ne!(w3 & (1 << 8), 0, "USE_RATE");
        assert_ne!(w3 & (1 << 10), 0, "DISDATAFB");
        assert_eq!(desc_word(&pkt, 4) & 0x7F, DESC_RATE6M as u32);
        assert_eq!((desc_word(&pkt, 9) >> 12) & 0xFFF, 0x123);
        assert_eq!(desc_word(&pkt, 7) >> 24, 0);
        let mut x = 0u16;
        for i in 0..16 {
            x ^= u16::from_le_bytes([pkt[2 * i], pkt[2 * i + 1]]);
        }
        assert_eq!(x, 0, "XOR over 32 bytes including checksum must be zero");
    }

    #[test]
    fn unicast_initial_rate_on_wire() {
        let mut frame = [0u8; 24];
        frame[0] = 0x08;
        frame[4] = 0x02;
        for (rate, expected) in [
            (TxRate::Ofdm24M, 0x08), (TxRate::Ofdm54M, 0x0b),
            (TxRate::HtMcs0, 0x0c), (TxRate::HtMcs7, 0x13),
        ] {
            let (_, pkt) = build_tx_packet(&frame, rate, 512).unwrap();
            assert_eq!(desc_word(&pkt, 3) & 0x500, 0x100, "{rate:?}");
            assert_eq!(desc_word(&pkt, 4) & 0x7f, expected, "{rate:?}");
        }
    }

    #[test]
    fn rate_mapping() {
        assert_eq!(map_rate(TxRate::Ofdm54M).unwrap().rate, 0x0B);
        assert_eq!(map_rate(TxRate::HtMcs7).unwrap().rate, 0x13);
        let r = map_rate(TxRate::Mcs {
            mcs: 7,
            width: ChannelWidth::Bw40,
            short_gi: true,
        })
        .unwrap();
        assert_eq!(
            (r.rate, r.bw, r.short_gi, r.rate_id),
            (0x13, 1, true, RATEID_BGN_40M_1SS)
        );
        assert!(
            map_rate(TxRate::Mcs {
                mcs: 8,
                width: ChannelWidth::Bw20,
                short_gi: false
            })
            .is_err()
        );
    }

    #[test]
    fn ht_descriptors_use_only_20_or_40_mhz() {
        let frame = beacon(48);
        for mcs in 0..=7 {
            for short_gi in [false, true] {
                for (width, bw) in [(ChannelWidth::Bw20, 0), (ChannelWidth::Bw40, 1)] {
                    let rate = TxRate::Mcs { mcs, width, short_gi };
                    let (_, pkt) = build_tx_packet(&frame, rate, 512).unwrap();
                    assert_eq!(desc_word(&pkt, 4) & 0x7F, u32::from(0x0C + mcs));
                    assert_eq!((desc_word(&pkt, 5) >> 4) & 7, (bw << 1) | u32::from(short_gi));
                }
                let rate = TxRate::Mcs {
                    mcs,
                    width: ChannelWidth::Bw80,
                    short_gi,
                };
                assert!(matches!(
                    build_tx_packet(&frame, rate, 512),
                    Err(DriverError::Unsupported(_))
                ));
            }
        }
    }

    #[test]
    fn rejects_all_second_stream_ht_rates() {
        for mcs in 8..=15 {
            assert!(
                map_rate(TxRate::Mcs {
                    mcs,
                    width: ChannelWidth::Bw40,
                    short_gi: true
                })
                .is_err()
            );
        }
    }

    #[test]
    fn mps_multiple_gets_pkt_offset_padding() {
        let (_, pkt) = build_tx_packet(&beacon(464), TxRate::Ofdm24M, 512).unwrap();
        assert_eq!(pkt.len(), TX_DESC_SIZE + 8 + 464);
        assert_eq!((desc_word(&pkt, 0) >> 16) & 0xFF, 56);
        assert_eq!((desc_word(&pkt, 1) >> 24) & 0x1F, 1);
        assert_eq!(pkt[56], 0x80);
    }

    #[test]
    fn qos_data_uses_tid_and_invalid_lengths_rejected() {
        let mut f = vec![0u8; 40];
        f[0] = 0x88;
        f[24] = 5;
        assert_eq!(frame_qsel(&f), 5);
        f[1] = 3; // Four-address QoS header.
        f[30] = 0x19;
        assert_eq!(frame_qsel(&f), 9);
        assert!(matches!(
            build_tx_packet(&f, TxRate::Ofdm6M, 512),
            Err(DriverError::Unsupported(_))
        ));
        f[0] = 0x08;
        assert_eq!(frame_qsel(&f), QSEL_TID0);
        assert!(matches!(
            build_tx_packet(&[0u8; 4], TxRate::Ofdm6M, 512),
            Err(DriverError::InvalidFrame(4))
        ));
        assert!(build_tx_packet(&beacon(11_450), TxRate::Ofdm6M, 512).is_ok());
        assert!(matches!(
            build_tx_packet(&beacon(11_451), TxRate::Ofdm6M, 512),
            Err(DriverError::InvalidFrame(11_451))
        ));
    }
}
