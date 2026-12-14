//! 32바이트 TX 디스크립터(`txdesc32`) 생성, 체크섬 및 bulk OUT ZLP guard 패딩.
//!
//! 패킷 레이아웃: `[TX 디스크립터 32B][ZLP guard 패딩 0/8B][802.11 MAC 프레임 (FCS 제외)]`.
//! 전체 길이가 bulk OUT max packet size 의 배수가 되면 호스트가 ZLP 를 보내야 하므로,
//! 벤더 드라이버와 동일하게 디스크립터 뒤에 8바이트를 끼워 넣고 `PKT_OFFSET` 으로 알린다.

use radio_phy::{ChannelWidth, TxRate};

use crate::error::{DriverError, Result};

pub const TX_DESC_LEN: usize = 32;
/// `PKT_OFFSET` 단위 (8바이트).
pub const TX_PKT_OFFSET_UNIT: usize = 8;
/// 가장 짧은 802.11 프레임(ACK/CTS = FC + duration + RA, FCS 제외).
pub const TX_MIN_FRAME_LEN: usize = 10;
/// 802.11 MPDU 최대 길이(FCS 제외) 근사치.
pub const TX_MAX_FRAME_LEN: usize = 2346;

// --- dword0 ---
pub const TXDW0_PKT_SIZE_MASK: u32 = 0xFFFF;
pub const TXDW0_OFFSET_SHIFT: u32 = 16;
pub const TXDW0_BMC: u32 = 1 << 24;
pub const TXDW0_LAST_SEG: u32 = 1 << 26;
pub const TXDW0_FIRST_SEG: u32 = 1 << 27;
pub const TXDW0_OWN: u32 = 1 << 31;
// --- dword1 ---
pub const TXDW1_AGG_BREAK: u32 = 1 << 6;
pub const TXDW1_QSEL_SHIFT: u32 = 8;
pub const TXDW1_QSEL_MASK: u32 = 0x1F << TXDW1_QSEL_SHIFT;
pub const TXDW1_RATE_ID_SHIFT: u32 = 16;
pub const TXDW1_PKT_OFFSET_SHIFT: u32 = 26;
// --- dword3 ---
pub const TXDW3_SEQ_SHIFT: u32 = 16;
// --- dword4 ---
pub const TXDW4_USE_DRIVER_RATE: u32 = 1 << 8;
pub const TXDW4_DISABLE_FB: u32 = 1 << 10;
// --- dword5 ---
const TXDW5_SHORT_GI: u32 = 1 << 6;
pub const TXDW5_DATA_RATE_FB_LIMIT: u32 = 0x1F << 8;
pub const TXDW5_RTS_RATE_FB_LIMIT: u32 = 0x0F << 13;
// --- dword7 ---
/// `csum` 필드 바이트 오프셋 (dword7 하위 16비트).
pub const TX_DESC_CSUM_OFFSET: usize = 28;

/// 하드웨어 TX 큐 선택값 (`QUEUE_SEL`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum TxQueue {
    Bk = 0x02,
    Be = 0x00,
    Vi = 0x05,
    Vo = 0x07,
    Beacon = 0x10,
    High = 0x11,
    Mgnt = 0x12,
}

impl TxQueue {
    pub fn from_qsel(v: u8) -> Option<Self> {
        Some(match v {
            0x00 | 0x03 => TxQueue::Be,
            0x01 | 0x02 => TxQueue::Bk,
            0x04 | 0x05 => TxQueue::Vi,
            0x06 | 0x07 => TxQueue::Vo,
            0x10 => TxQueue::Beacon,
            0x11 => TxQueue::High,
            0x12 => TxQueue::Mgnt,
            _ => return None,
        })
    }
}

/// 디스크립터 `DESC_RATE` 코드.
pub fn desc_rate(rate: TxRate) -> u8 {
    match rate {
        TxRate::Ofdm6M => 0x04,
        TxRate::Mcs { mcs: mcs @ 0..=7, width: ChannelWidth::Bw20, .. } => 0x0C + mcs,
        // 지원 범위 밖의 MCS 요청은 기존 OFDM 12M 폴백을 사용한다.
        TxRate::Ofdm12M | TxRate::Mcs { .. } => 0x06,
        TxRate::Ofdm24M => 0x08,
        TxRate::Ofdm54M => 0x0B,
        TxRate::HtMcs0 => 0x0C,
        TxRate::HtMcs7 => 0x13,
    }
}

/// 체크섬: `csum` 을 0 으로 둔 디스크립터 32바이트를 16비트 LE 워드 단위로 XOR.
/// 결과를 `csum` 필드에 기록하고 반환한다.
pub fn calc_tx_desc_csum(desc: &mut [u8; TX_DESC_LEN]) -> u16 {
    desc[TX_DESC_CSUM_OFFSET..TX_DESC_CSUM_OFFSET + 2].fill(0);
    let csum = desc.as_chunks::<2>().0.iter().fold(0u16, |acc, w| acc ^ u16::from_le_bytes(*w));
    desc[TX_DESC_CSUM_OFFSET..TX_DESC_CSUM_OFFSET + 2].copy_from_slice(&csum.to_le_bytes());
    csum
}

/// 디스크립터 끝 + payload 가 bulk OUT max packet size 의 배수이면 ZLP guard 가 필요.
pub fn needs_zlp_guard(frame_len: usize, max_packet_size: usize) -> bool {
    frame_len.checked_add(TX_DESC_LEN).is_some_and(|len| len.is_multiple_of(max_packet_size))
}

/// 프레임 헤더 기반 TX 파라미터.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TxParams {
    pub rate: TxRate,
    pub queue: TxQueue,
    pub broadcast: bool,
    pub seq: u16,
}

impl TxParams {
    /// 802.11 헤더에서 큐/브로드캐스트/시퀀스 번호를 유도한다.
    pub fn from_frame(frame: &[u8], rate: TxRate) -> Self {
        let ftype = frame.first().map_or(0, |fc| (fc >> 2) & 0x3);
        let queue = match ftype {
            2 => TxQueue::Be,
            _ => TxQueue::Mgnt, // mgmt / ctrl
        };
        let broadcast = frame.get(4).is_some_and(|a1| a1 & 0x01 != 0);
        let seq = if ftype != 1 && frame.len() >= 24 {
            u16::from_le_bytes([frame[22], frame[23]]) >> 4
        } else {
            0
        };
        Self { rate, queue, broadcast, seq }
    }
}

/// TX 디스크립터 생성 (체크섬 포함). `zlp_guard` 면 `PKT_OFFSET=1`.
/// `OFFSET` 은 항상 디스크립터 길이(32)이며, HW 가 `PKT_OFFSET * 8` 을 더해 패딩을 건너뛴다
/// (`rtl8192cu_xmit.c` 동일; `OFFSET` 에 패딩을 더하면 이중 계산).
pub fn build_tx_desc(frame_len: usize, p: &TxParams, zlp_guard: bool) -> [u8; TX_DESC_LEN] {
    let pad = if zlp_guard { TX_PKT_OFFSET_UNIT } else { 0 };
    let rate = desc_rate(p.rate);
    let ht = rate >= 0x0C;
    let rate_id = if ht { 5 } else { 7 }; // GN 1SS / G
    let mut dw = [0u32; 8];
    dw[0] = (frame_len as u32 & TXDW0_PKT_SIZE_MASK)
        | ((TX_DESC_LEN as u32) << TXDW0_OFFSET_SHIFT)
        | TXDW0_FIRST_SEG
        | TXDW0_LAST_SEG
        | TXDW0_OWN;
    if p.broadcast {
        dw[0] |= TXDW0_BMC;
    }
    dw[1] = TXDW1_AGG_BREAK
        | (((p.queue as u32) << TXDW1_QSEL_SHIFT) & TXDW1_QSEL_MASK)
        | (rate_id << TXDW1_RATE_ID_SHIFT)
        | (((pad / TX_PKT_OFFSET_UNIT) as u32) << TXDW1_PKT_OFFSET_SHIFT);
    dw[3] = ((p.seq & 0x0FFF) as u32) << TXDW3_SEQ_SHIFT;
    dw[4] = TXDW4_USE_DRIVER_RATE | TXDW4_DISABLE_FB;
    dw[5] = u32::from(rate) | TXDW5_DATA_RATE_FB_LIMIT | TXDW5_RTS_RATE_FB_LIMIT;
    if ht && matches!(p.rate, TxRate::Mcs { short_gi: true, .. }) {
        dw[5] |= TXDW5_SHORT_GI;
    }

    let mut desc = [0u8; TX_DESC_LEN];
    for (chunk, v) in desc.as_chunks_mut::<4>().0.iter_mut().zip(dw) {
        *chunk = v.to_le_bytes();
    }
    calc_tx_desc_csum(&mut desc);
    desc
}

/// 완성된 bulk OUT 패킷 생성: 디스크립터 + (ZLP guard 패딩) + 프레임.
pub fn build_tx_packet(frame: &[u8], rate: TxRate, max_packet_size: usize) -> Result<Vec<u8>> {
    if !(TX_MIN_FRAME_LEN..=TX_MAX_FRAME_LEN).contains(&frame.len()) {
        return Err(DriverError::InvalidFrame(frame.len()));
    }
    let params = TxParams::from_frame(frame, rate);
    let guard = needs_zlp_guard(frame.len(), max_packet_size);
    let desc = build_tx_desc(frame.len(), &params, guard);
    let pad = if guard { TX_PKT_OFFSET_UNIT } else { 0 };
    let mut out = Vec::with_capacity(TX_DESC_LEN + pad + frame.len());
    out.extend_from_slice(&desc);
    out.resize(TX_DESC_LEN + pad, 0);
    out.extend_from_slice(frame);
    Ok(out)
}

/// 패킷 디스크립터의 `QUEUE_SEL` 값.
pub fn packet_queue(packet: &[u8]) -> Option<TxQueue> {
    let dw1 = u32::from_le_bytes(packet.get(4..8)?.try_into().ok()?);
    TxQueue::from_qsel(((dw1 & TXDW1_QSEL_MASK) >> TXDW1_QSEL_SHIFT) as u8)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn dword(d: &[u8], i: usize) -> u32 {
        u32::from_le_bytes(d[i * 4..i * 4 + 4].try_into().unwrap())
    }

    #[test]
    fn csum_golden_raw_bytes() {
        // bytes = 0x00..0x1F. 전체 16워드 XOR = 0 이므로, csum 워드(0x1D1C)를 0 으로 두면 결과는 0x1D1C.
        let mut d: [u8; 32] = std::array::from_fn(|i| i as u8);
        assert_eq!(calc_tx_desc_csum(&mut d), 0x1D1C);
        assert_eq!(&d[28..30], &[0x1C, 0x1D]);
        // 기존 csum 필드 값은 무시되어야 한다.
        d[28] = 0xAA;
        d[29] = 0x55;
        assert_eq!(calc_tx_desc_csum(&mut d), 0x1D1C);
        // 체크섬 기록 후 전체 워드 XOR 은 0.
        let all = d.as_chunks::<2>().0.iter().fold(0u16, |a, w| a ^ u16::from_le_bytes(*w));
        assert_eq!(all, 0);
    }

    #[test]
    fn csum_all_zero_descriptor() {
        let mut d = [0u8; 32];
        assert_eq!(calc_tx_desc_csum(&mut d), 0);
    }

    /// 브로드캐스트 mgmt, 24B, OFDM 6M, seq 0x123 → 손으로 계산한 디스크립터 전체 비교.
    #[test]
    fn tx_desc_golden_broadcast_mgmt() {
        let mut frame = vec![0u8; 24];
        frame[0] = 0xD0; // action
        frame[4..10].fill(0xFF);
        frame[22..24].copy_from_slice(&(0x123u16 << 4).to_le_bytes());
        let p = TxParams::from_frame(&frame, TxRate::Ofdm6M);
        assert_eq!(p, TxParams { rate: TxRate::Ofdm6M, queue: TxQueue::Mgnt, broadcast: true, seq: 0x123 });

        let d = build_tx_desc(frame.len(), &p, false);
        #[rustfmt::skip]
        let expected: [u8; 32] = [
            0x18, 0x00, 0x20, 0x8D, // dw0: size 24, offset 32, BMC|LS|FS|OWN
            0x40, 0x12, 0x07, 0x00, // dw1: AGG_BREAK, QSEL=MGNT, RATE_ID=7
            0x00, 0x00, 0x00, 0x00, // dw2
            0x00, 0x00, 0x23, 0x01, // dw3: seq 0x123
            0x00, 0x05, 0x00, 0x00, // dw4: USE_DRIVER_RATE | DISABLE_FB
            0x04, 0xFF, 0x01, 0x00, // dw5: DESC_RATE_6M | FB_LIMITS
            0x00, 0x00, 0x00, 0x00, // dw6
            0x59, 0x64, 0x00, 0x00, // dw7: csum 0x6459
        ];
        assert_eq!(d, expected);
    }

    #[test]
    fn unsupported_mcs_uses_the_ofdm12_descriptor() {
        let frame = [0x08; 30];
        let fallback = build_tx_packet(&frame, TxRate::Ofdm12M, 512).unwrap();
        for (mcs, width) in [(8, ChannelWidth::Bw20), (0, ChannelWidth::Bw40), (9, ChannelWidth::Bw80)] {
            let rate = TxRate::Mcs { mcs, width, short_gi: true };
            assert_eq!(build_tx_packet(&frame, rate, 512).unwrap(), fallback);
        }
    }

    #[test]
    fn ht20_single_stream_descriptor_encodes_requested_mcs_and_guard_interval() {
        for mcs in 0..=7 {
            for short_gi in [false, true] {
                let rate = TxRate::Mcs { mcs, width: ChannelWidth::Bw20, short_gi };
                let pkt = build_tx_packet(&[0x08; 30], rate, 512).unwrap();
                assert_eq!(dword(&pkt, 1) >> 16 & 0xF, 5);
                assert_eq!(dword(&pkt, 5) & 0x3F, 0x0C + u32::from(mcs));
                assert_eq!(dword(&pkt, 5) & (1 << 6) != 0, short_gi);
            }
        }
    }

    #[test]
    fn unicast_data_goes_to_be_queue() {
        let mut frame = vec![0u8; 30];
        frame[0] = 0x08; // data
        frame[4] = 0x02;
        let pkt = build_tx_packet(&frame, TxRate::HtMcs7, 512).unwrap();
        assert_eq!(packet_queue(&pkt), Some(TxQueue::Be));
        assert_eq!(dword(&pkt, 0) & TXDW0_BMC, 0);
        assert_eq!(dword(&pkt, 5) & 0x3F, 0x13);
    }

    #[test]
    fn zlp_guard_padding_on_exact_multiple() {
        // 32 + 480 = 512 → 8바이트 패딩, PKT_OFFSET=1, OFFSET=32 (패딩은 PKT_OFFSET 으로만 표시).
        let frame: Vec<u8> = (0..480).map(|i| i as u8).collect();
        let pkt = build_tx_packet(&frame, TxRate::Ofdm24M, 512).unwrap();
        assert_eq!(pkt.len(), 520);
        assert_ne!(pkt.len() % 512, 0);
        assert_eq!(dword(&pkt, 0) & TXDW0_PKT_SIZE_MASK, 480);
        assert_eq!((dword(&pkt, 0) >> TXDW0_OFFSET_SHIFT) & 0xFF, 32);
        assert_eq!((dword(&pkt, 1) >> TXDW1_PKT_OFFSET_SHIFT) & 0x1F, 1);
        assert!(pkt[32..40].iter().all(|&b| b == 0));
        assert_eq!(&pkt[40..], &frame[..]);

        // full-speed(64) 에서도 동일 규칙: 32 + 96 = 128.
        assert!(needs_zlp_guard(96, 64));
        assert_eq!(build_tx_packet(&[0x80; 96], TxRate::Ofdm6M, 64).unwrap().len(), 136);
        // 1024 경계 (992B payload)
        assert!(needs_zlp_guard(992, 512));
    }

    #[test]
    fn no_padding_when_not_multiple() {
        let frame = vec![0x80u8; 100];
        let pkt = build_tx_packet(&frame, TxRate::Ofdm6M, 512).unwrap();
        assert_eq!(pkt.len(), 132);
        assert_eq!((dword(&pkt, 0) >> TXDW0_OFFSET_SHIFT) & 0xFF, 32);
        assert_eq!((dword(&pkt, 1) >> TXDW1_PKT_OFFSET_SHIFT) & 0x1F, 0);
        assert_eq!(&pkt[32..], &frame[..]);
        assert!(!needs_zlp_guard(100, 0));
        assert!(!needs_zlp_guard(usize::MAX, 512));
    }

    #[test]
    fn checksum_valid_for_padded_descriptor() {
        let pkt = build_tx_packet(&vec![0u8; 480], TxRate::Ofdm6M, 512).unwrap();
        let all = pkt[..32].as_chunks::<2>().0.iter().fold(0u16, |a, w| a ^ u16::from_le_bytes(*w));
        assert_eq!(all, 0);
    }

    #[test]
    fn rejects_bad_lengths() {
        assert!(matches!(build_tx_packet(&[0u8; 9], TxRate::Ofdm6M, 512), Err(DriverError::InvalidFrame(9))));
        let big = vec![0u8; TX_MAX_FRAME_LEN + 1];
        assert!(matches!(build_tx_packet(&big, TxRate::Ofdm6M, 512), Err(DriverError::InvalidFrame(_))));
    }
}
