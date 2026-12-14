//! IEEE 802.11n/ac Block Ack (A-MPDU) RX 순서 재정렬 버퍼.
//!
//! 하드웨어 Immediate Block Ack으로 A-MPDU 버스트를 수신할 때 중간 MPDU 하나가 CRC 오류로
//! 빠져 재전송되면 시퀀스 번호(`SN`, 12비트 mod 4096)가 뒤섞여 도착한다. 이 버퍼는
//! `(peer_mac, tid)`별로 최대 64슬롯 슬라이딩 윈도우를 유지해 상위 TCP 스택(smoltcp)에
//! 항상 순서대로 전달하고, 중복 프레임은 버리며, `BAR`·`DELBA`·타임아웃으로 구멍을 해제한다.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use crate::MacAddr;

/// 12비트 802.11 시퀀스 번호 공간(`0..4096`).
const SEQ_MOD: u16 = 4096;
const SEQ_MASK: u16 = SEQ_MOD - 1;
const SEQ_HALF: u16 = SEQ_MOD / 2;
/// 802.11n/ac 압축 Block Ack 최대 윈도우 크기.
pub const MAX_BA_WIN: u16 = 64;
pub const BA_REORDER_TIMEOUT: Duration = Duration::from_millis(40);
const MAX_BA_SESSIONS: usize = 32;

/// 버퍼에 보관할 재정렬 항목: 하나의 MPDU에서 풀린 `(dst, src, ethernet_ipv6)` 서브프레임 묶음.
pub type ReorderItem = (MacAddr, MacAddr, Vec<u8>);

struct BaSession {
    head_sn: u16,
    win_size: u16,
    slots: Vec<Option<(Vec<ReorderItem>, Instant)>>,
    buffered: usize,
    last_active: Instant,
    inactivity: Duration,
}

impl BaSession {
    fn new(ssn: u16, win_size: u16, now: Instant, inactivity: Duration) -> Self {
        let win = win_size.clamp(1, MAX_BA_WIN);
        Self {
            head_sn: ssn & SEQ_MASK,
            win_size: win,
            slots: (0..MAX_BA_WIN as usize).map(|_| None).collect(),
            buffered: 0,
            last_active: now,
            inactivity,
        }
    }

    #[inline]
    fn slot_idx(sn: u16) -> usize {
        (sn & (MAX_BA_WIN - 1)) as usize
    }

    #[inline]
    fn seq_diff(sn: u16, base: u16) -> u16 {
        sn.wrapping_sub(base) & SEQ_MASK
    }

    fn flush_consecutive(&mut self, out: &mut Vec<ReorderItem>) {
        while let Some((items, _)) = self.slots[Self::slot_idx(self.head_sn)].take() {
            self.buffered = self.buffered.saturating_sub(1);
            out.extend(items);
            self.head_sn = (self.head_sn + 1) & SEQ_MASK;
        }
    }

    fn advance_head_to(&mut self, new_head: u16, out: &mut Vec<ReorderItem>) {
        let new_head = new_head & SEQ_MASK;
        let steps = Self::seq_diff(new_head, self.head_sn);
        if steps == 0 || steps >= SEQ_HALF {
            return;
        }
        let flush_count = steps.min(self.win_size);
        for _ in 0..flush_count {
            if let Some((items, _)) = self.slots[Self::slot_idx(self.head_sn)].take() {
                self.buffered = self.buffered.saturating_sub(1);
                out.extend(items);
            }
            self.head_sn = (self.head_sn + 1) & SEQ_MASK;
        }
        self.head_sn = new_head;
        self.flush_consecutive(out);
    }

    fn flush_all(&mut self, out: &mut Vec<ReorderItem>) {
        for _ in 0..self.win_size {
            if let Some((items, _)) = self.slots[Self::slot_idx(self.head_sn)].take() {
                self.buffered = self.buffered.saturating_sub(1);
                out.extend(items);
            }
            self.head_sn = (self.head_sn + 1) & SEQ_MASK;
        }
        self.buffered = 0;
    }

    fn receive(&mut self, sn: u16, items: Vec<ReorderItem>, now: Instant, out: &mut Vec<ReorderItem>) {
        let sn = sn & SEQ_MASK;
        self.last_active = now;
        let diff = Self::seq_diff(sn, self.head_sn);

        // 이미 전달 완료된 오래된 중복 프레임 → 폐기.
        if diff >= SEQ_HALF {
            return;
        }

        // 기대한 바로 다음 시퀀스 번호 → 버퍼링 없이 즉시 전달 후 뒤따르는 연속 슬롯 방출.
        if diff == 0 {
            out.extend(items);
            self.head_sn = (self.head_sn + 1) & SEQ_MASK;
            self.flush_consecutive(out);
            return;
        }

        // 윈도우 바깥 앞쪽 시퀀스 → 윈도우를 전진시켜 구멍 이전 항목을 모두 방출.
        if diff >= self.win_size {
            let new_head = sn.wrapping_add(1).wrapping_sub(self.win_size) & SEQ_MASK;
            self.advance_head_to(new_head, out);
        }

        // 이제 `sn`은 윈도우 내부. `head_sn`과 같아졌다면 즉시 방출.
        if sn == self.head_sn {
            out.extend(items);
            self.head_sn = (self.head_sn + 1) & SEQ_MASK;
            self.flush_consecutive(out);
            return;
        }

        let idx = Self::slot_idx(sn);
        if self.slots[idx].is_none() {
            self.slots[idx] = Some((items, now));
            self.buffered += 1;
        }
    }

    fn flush_expired(&mut self, now: Instant, timeout: Duration, out: &mut Vec<ReorderItem>) {
        if self.buffered == 0 {
            return;
        }
        // 낮은 SN이 늦게 도착해도 먼저 만료된 높은 SN까지 순서대로 방출한다.
        for off in (1..self.win_size).rev() {
            let sn = (self.head_sn + off) & SEQ_MASK;
            if self.slots[Self::slot_idx(sn)]
                .as_ref()
                .is_some_and(|(_, ts)| now.saturating_duration_since(*ts) >= timeout)
            {
                self.advance_head_to(sn, out);
                break;
            }
        }
    }
}

/// 피어별·TID별 802.11 Block Ack RX 재정렬 버퍼.
#[derive(Default)]
pub struct BaReorderBuffer {
    sessions: HashMap<(MacAddr, u8), BaSession>,
}

impl BaReorderBuffer {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn session_keys(&self) -> impl Iterator<Item = (MacAddr, u8)> + '_ {
        self.sessions.keys().copied()
    }

    pub fn expired_sessions(&self, now: Instant) -> Vec<(MacAddr, u8)> {
        self.sessions.iter().filter(|(_, session)| {
            !session.inactivity.is_zero()
                && now.saturating_duration_since(session.last_active) >= session.inactivity
        }).map(|(&key, _)| key).collect()
    }

    pub fn has_session(&self, peer: MacAddr, tid: u8) -> bool {
        self.sessions.contains_key(&(peer, tid & 0x0f))
    }

    /// Check admission before programming hardware so no negotiated agreement is evicted.
    pub fn can_start_session(&self, peer: MacAddr, tid: u8) -> bool {
        self.sessions.len() < MAX_BA_SESSIONS || self.has_session(peer, tid)
    }

    /// ADDBA 수락 시 세션을 시작(또는 재설정)한다. 기존 세션에 남아 있던 프레임은 순서대로 방출한다.
    pub fn start_session(
        &mut self,
        peer: MacAddr,
        tid: u8,
        ssn: u16,
        win_size: u16,
        now: Instant,
    ) -> Vec<ReorderItem> {
        self.start_session_with_timeout(peer, tid, ssn, win_size, now, Duration::ZERO)
    }

    /// Zero inactivity disables the negotiated agreement timeout.
    pub fn start_session_with_timeout(
        &mut self, peer: MacAddr, tid: u8, ssn: u16, win_size: u16, now: Instant, inactivity: Duration,
    ) -> Vec<ReorderItem> {
        let mut out = Vec::new();
        let key = (peer, tid & 0x0f);
        if let Some(mut old) = self.sessions.remove(&key) {
            old.flush_all(&mut out);
        }
        if self.sessions.len() >= MAX_BA_SESSIONS
            && let Some(oldest_key) = self
                .sessions
                .iter()
                .min_by_key(|(_, s)| s.last_active)
                .map(|(k, _)| *k)
            && let Some(mut evicted) = self.sessions.remove(&oldest_key)
        {
            evicted.flush_all(&mut out);
        }
        self.sessions.insert(key, BaSession::new(ssn, win_size, now, inactivity));
        out
    }

    /// DELBA 수신 시 세션을 종료하고 보류 중인 프레임을 순서대로 방출한다.
    pub fn stop_session(&mut self, peer: MacAddr, tid: u8) -> Vec<ReorderItem> {
        let mut out = Vec::new();
        if let Some(mut session) = self.sessions.remove(&(peer, tid & 0x0f)) {
            session.flush_all(&mut out);
        }
        out
    }

    /// Block Ack Request(BAR) 수신 시 윈도우 시작 시퀀스(`ssn`)로 전진하며 보류 프레임을 방출한다.
    pub fn on_bar(&mut self, peer: MacAddr, tid: u8, ssn: u16, now: Instant) -> Vec<ReorderItem> {
        let mut out = Vec::new();
        if let Some(session) = self.sessions.get_mut(&(peer, tid & 0x0f)) {
            session.last_active = now;
            session.advance_head_to(ssn, &mut out);
        }
        out
    }

    /// QoS Data MPDU에서 풀린 서브프레임을 넣는다. 활성 BA 세션이 없으면 즉시 그대로 돌려준다.
    pub fn receive(
        &mut self,
        peer: MacAddr,
        tid: u8,
        sn: u16,
        items: Vec<ReorderItem>,
        now: Instant,
    ) -> Vec<ReorderItem> {
        let Some(session) = self.sessions.get_mut(&(peer, tid & 0x0f)) else {
            return items;
        };
        let mut out = Vec::new();
        session.receive(sn, items, now, &mut out);
        out
    }

    /// 지정 시간(`timeout`) 이상 빠진 구멍 뒤에 대기 중인 프레임을 방출해 TCP 정체를 막는다.
    pub fn flush_expired(&mut self, now: Instant, timeout: Duration) -> Vec<ReorderItem> {
        let mut out = Vec::new();
        for session in self.sessions.values_mut() {
            session.flush_expired(now, timeout, &mut out);
        }
        out
    }

    pub fn active_sessions(&self) -> usize {
        self.sessions.len()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const PEER: MacAddr = [0xde, 0x6e, 0xe6, 0xd8, 0xe5, 0xe4];
    const LOCAL: MacAddr = [0x90, 0xde, 0x80, 0x0a, 0xe6, 0xfd];

    fn pkt(tag: u8) -> Vec<ReorderItem> {
        vec![(LOCAL, PEER, vec![tag])]
    }

    fn tags(items: Vec<ReorderItem>) -> Vec<u8> {
        items.into_iter().map(|(_, _, b)| b[0]).collect()
    }

    #[test]
    fn full_window_reorders_only_the_agreed_peer_tid_and_flushes_at_40ms() {
        let now = Instant::now();
        let mut buf = BaReorderBuffer::new();
        buf.start_session(PEER, 0, 4095, 64, now);
        assert_eq!(tags(buf.receive(LOCAL, 0, 0, pkt(8), now)), vec![8]);
        assert_eq!(tags(buf.receive(PEER, 1, 0, pkt(9), now)), vec![9]);
        for sn in (0..63).rev() {
            assert!(buf.receive(PEER, 0, sn, pkt(sn as u8), now).is_empty());
        }
        assert!(buf.receive(PEER, 0, 0, pkt(99), now).is_empty());
        assert!(buf.flush_expired(now + Duration::from_millis(39), BA_REORDER_TIMEOUT).is_empty());
        assert_eq!(tags(buf.flush_expired(now + Duration::from_millis(40), BA_REORDER_TIMEOUT)), (0..63).collect::<Vec<_>>());
        assert!(buf.receive(PEER, 0, 4095, pkt(99), now).is_empty());
        for sn in 63..67 {
            assert_eq!(tags(buf.receive(PEER, 0, sn, pkt(sn as u8), now)), vec![sn as u8]);
        }
    }

    #[test]
    fn only_inactive_agreements_with_a_negotiated_timeout_expire() {
        let now = Instant::now();
        let timeout = Duration::from_millis(10);
        let mut buf = BaReorderBuffer::new();
        buf.start_session(PEER, 0, 0, 8, now);
        buf.start_session_with_timeout(PEER, 1, 0, 8, now, timeout);
        let last = now + Duration::from_millis(3);
        buf.receive(PEER, 1, 0, pkt(0), last);
        assert!(buf.expired_sessions(now + timeout).is_empty());
        assert_eq!(buf.expired_sessions(last + timeout), vec![(PEER, 1)]);
    }

    #[test]
    fn reorders_out_of_order_burst_drops_duplicates_and_wraps_12bit_sn() {
        let now = Instant::now();
        let mut buf = BaReorderBuffer::new();
        // 세션 없으면 패스스루
        assert_eq!(tags(buf.receive(PEER, 0, 10, pkt(10), now)), vec![10]);

        buf.start_session(PEER, 0, 4094, 32, now);
        // 4095, 0, 1 먼저 도착 (4094 누락) → 버퍼링
        assert!(buf.receive(PEER, 0, 4095, pkt(1), now).is_empty());
        assert!(buf.receive(PEER, 0, 0, pkt(2), now).is_empty());
        assert!(buf.receive(PEER, 0, 1, pkt(3), now).is_empty());
        // 중복 0 → 무시
        assert!(buf.receive(PEER, 0, 0, pkt(99), now).is_empty());
        // 4094 도착 → 4094, 4095, 0, 1 순서대로 한꺼번에 방출!
        assert_eq!(tags(buf.receive(PEER, 0, 4094, pkt(0), now)), vec![0, 1, 2, 3]);
        // 이미 지난 4095 재전송 도착 → 중복 폐기
        assert!(buf.receive(PEER, 0, 4095, pkt(88), now).is_empty());
        // 다음 순차 2 → 즉시 방출
        assert_eq!(tags(buf.receive(PEER, 0, 2, pkt(4), now)), vec![4]);
    }

    #[test]
    fn bar_timeout_and_delba_release_stalled_frames_in_order() {
        let t0 = Instant::now();
        let mut buf = BaReorderBuffer::new();
        buf.start_session(PEER, 0, 100, 16, t0);
        // 100 누락, 101·102 도착
        assert!(buf.receive(PEER, 0, 101, pkt(1), t0).is_empty());
        assert!(buf.receive(PEER, 0, 102, pkt(2), t0).is_empty());
        // 아직 타임아웃 전
        assert!(buf.flush_expired(t0 + Duration::from_millis(10), Duration::from_millis(30)).is_empty());
        // 35ms 경과 → 구멍 100을 건너뛰고 101, 102 방출
        assert_eq!(
            tags(buf.flush_expired(t0 + Duration::from_millis(35), Duration::from_millis(30))),
            vec![1, 2]
        );

        // BAR로 구멍 103 건너뛰기
        assert!(buf.receive(PEER, 0, 104, pkt(4), t0).is_empty());
        assert_eq!(tags(buf.on_bar(PEER, 0, 104, t0)), vec![4]);

        // DELBA로 잔여 방출 후 세션 종료
        assert!(buf.receive(PEER, 0, 106, pkt(6), t0).is_empty());
        assert_eq!(tags(buf.stop_session(PEER, 0)), vec![6]);
        assert_eq!(buf.active_sessions(), 0);
    }

    #[test]
    fn older_frame_expires_despite_a_newer_arrival_with_a_lower_sequence() {
        let start = Instant::now();
        let timeout = Duration::from_millis(30);
        let recent = start + Duration::from_millis(29);
        let mut buf = BaReorderBuffer::new();
        buf.start_session(PEER, 0, 4092, 9, start);

        assert!(buf.receive(PEER, 0, 0, pkt(2), start).is_empty());
        assert!(buf.receive(PEER, 0, 2, pkt(3), start).is_empty());
        assert!(buf.receive(PEER, 0, 4094, pkt(1), recent).is_empty());
        assert!(buf.receive(PEER, 0, 4, pkt(4), recent).is_empty());
        assert!(buf.flush_expired(recent, timeout).is_empty());
        assert_eq!(tags(buf.flush_expired(start + timeout, timeout)), vec![1, 2, 3]);
        assert!(buf.receive(PEER, 0, 4094, pkt(99), start + timeout).is_empty());
        assert_eq!(tags(buf.flush_expired(recent + timeout, timeout)), vec![4]);
    }

    #[test]
    fn window_slide_across_wrap_releases_old_slots_before_their_indices_are_reused() {
        let now = Instant::now();
        let mut buf = BaReorderBuffer::new();
        buf.start_session(PEER, 0, 4091, 5, now);
        assert!(buf.receive(PEER, 0, 4094, pkt(1), now).is_empty());
        assert!(buf.receive(PEER, 0, 4092, pkt(0), now).is_empty());
        // 62와 4094는 같은 물리 슬롯에 대응한다.
        assert_eq!(tags(buf.receive(PEER, 0, 62, pkt(2), now)), vec![0, 1]);
        assert!(buf.on_bar(PEER, 0, 4092, now).is_empty());
        assert_eq!(tags(buf.on_bar(PEER, 0, 62, now)), vec![2]);
        assert!(buf.receive(PEER, 0, 62, pkt(99), now).is_empty());
    }

    #[test]
    fn session_limit_evicts_the_least_recently_active_peer_and_flushes_in_order() {
        let start = Instant::now();
        let peer = |id| [0x02, 0, 0, 0, 0, id];
        let mut buf = BaReorderBuffer::new();
        buf.start_session(peer(0), 0, 0, 8, start);
        let second = start + Duration::from_millis(1);
        buf.start_session(PEER, 0, 0, 8, second);
        assert!(buf.receive(PEER, 0, 3, pkt(3), second).is_empty());
        assert!(buf.receive(PEER, 0, 1, pkt(1), second).is_empty());
        for id in 1u8..31 {
            let now = second + Duration::from_millis(u64::from(id));
            assert!(buf.start_session(peer(id), 0, 0, 8, now).is_empty());
        }
        assert_eq!(buf.active_sessions(), 32);

        let now = start + Duration::from_millis(32);
        assert!(buf.on_bar(peer(0), 0, 1, now).is_empty());
        let flushed = buf.start_session(peer(31), 0, 0, 8, now);
        assert_eq!(tags(flushed), vec![1, 3]);
        assert_eq!(buf.active_sessions(), 32);
        assert!(buf.stop_session(peer(31), 0).is_empty());
        assert_eq!(buf.active_sessions(), 31);
    }
}
