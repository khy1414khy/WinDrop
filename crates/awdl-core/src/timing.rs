//! Map the local radio's wrapping TSF to the host's monotonic QPC clock.

use std::collections::VecDeque;

use radio_phy::RxFrame;

use crate::{ChannelSequence, TU_US, WireError, tlv::SyncParams};

const REGRESSION_SAMPLES: usize = 32;

#[derive(Debug, Default)]
pub struct ClockSynchronizer {
    /// Unwrapped TSF and host QPC, both in microseconds.
    samples: VecDeque<(u64, u64)>,
}

impl ClockSynchronizer {
    pub fn new() -> Self {
        Self::default()
    }

    /// Forget the clock history after a radio reset or a gap of at least half a TSF wrap.
    pub fn reset(&mut self) {
        self.samples.clear();
    }

    /// Add one RX timestamp pair. Returns false for duplicates or out-of-order samples.
    pub fn observe(&mut self, tsf_low_us: u32, host_us: u64) -> bool {
        let tsf_us = if let Some(&(last_tsf, last_host)) = self.samples.back() {
            let Some(host_delta) = host_us.checked_sub(last_host) else {
                return false;
            };
            if host_delta >= (1 << 31) {
                self.reset();
                u64::from(tsf_low_us)
            } else {
                let Some(tsf_us) = self.unwrap_tsf(tsf_low_us) else {
                    return false;
                };
                if tsf_us <= last_tsf {
                    return false;
                }
                // A USB aggregate shares one host timestamp. Keep its newest TSF.
                if host_delta == 0 {
                    self.samples.pop_back();
                }
                tsf_us
            }
        } else {
            u64::from(tsf_low_us)
        };
        if self.samples.len() == REGRESSION_SAMPLES {
            self.samples.pop_front();
        }
        self.samples.push_back((tsf_us, host_us));
        true
    }

    pub fn observe_rx(&mut self, frame: &RxFrame) -> bool {
        self.observe(frame.tsf_us, frame.host_us)
    }

    /// Resolve a low TSF value within half a wrap of the latest sample.
    pub fn unwrap_tsf(&self, tsf_low_us: u32) -> Option<u64> {
        let &(last_tsf, _) = self.samples.back()?;
        let delta = tsf_low_us.wrapping_sub(last_tsf as u32) as i32;
        if delta == i32::MIN {
            return None;
        }
        last_tsf.checked_add_signed(i64::from(delta))
    }

    pub fn tsf_to_host(&self, tsf_us: u64) -> Option<u64> {
        let fit = self.fit()?;
        let offset = difference(tsf_us, fit.tsf_origin).mul_add(fit.slope, fit.intercept);
        add_offset(fit.host_origin, offset)
    }

    pub fn host_to_tsf(&self, host_us: u64) -> Option<u64> {
        let fit = self.fit()?;
        let offset = (difference(host_us, fit.host_origin) - fit.intercept) / fit.slope;
        add_offset(fit.tsf_origin, offset)
    }

    fn fit(&self) -> Option<ClockFit> {
        if self.samples.len() < 2 {
            return None;
        }
        let &(tsf_origin, host_origin) = self.samples.front()?;
        let relative = self.samples.iter().map(|&(tsf, host)| {
            (difference(tsf, tsf_origin), difference(host, host_origin))
        });
        let count = self.samples.len() as f64;
        let (sum_x, sum_y) = relative.clone().fold((0.0, 0.0), |(sx, sy), (x, y)| (sx + x, sy + y));
        let (mean_x, mean_y) = (sum_x / count, sum_y / count);
        let (variance, covariance) = relative.fold((0.0, 0.0), |(var, cov), (x, y)| {
            let dx = x - mean_x;
            (var + dx * dx, cov + dx * (y - mean_y))
        });
        let slope = covariance / variance;
        (slope.is_finite() && slope > 0.0).then_some(ClockFit {
            tsf_origin,
            host_origin,
            slope,
            intercept: mean_y - slope * mean_x,
        })
    }
}

struct ClockFit {
    tsf_origin: u64,
    host_origin: u64,
    slope: f64,
    intercept: f64,
}

fn difference(value: u64, origin: u64) -> f64 {
    (i128::from(value) - i128::from(origin)) as f64
}

fn add_offset(origin: u64, offset: f64) -> Option<u64> {
    let offset = offset.round();
    if !offset.is_finite() || offset.abs() >= (1_u128 << 64) as f64 {
        return None;
    }
    u64::try_from(i128::from(origin) + offset as i128).ok()
}

/// A peer's AW sequence anchored to the local unwrapped TSF clock.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AwSchedule {
    boundary_tsf_us: u64,
    boundary_sequence: u16,
    period_us: i128,
    presence: u16,
    aws_per_channel_slot: u16,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TxWindow {
    pub aw_sequence: u16,
    pub earliest_tsf_us: u64,
    pub midpoint_tsf_us: u64,
    pub latest_tsf_us: u64,
}

impl AwSchedule {
    /// Anchor from a sync frame's timing reference, expressed on the local TSF clock.
    /// The down-counter ends at the next extended AW. It does not count to each base AW.
    pub fn from_sync(reference_tsf_us: u64, sync: &SyncParams) -> Result<Self, WireError> {
        let presence = u16::from(sync.presence_mode);
        let extended_period_tu = u32::from(sync.aw_period_tu) * u32::from(presence);
        if extended_period_tu == 0 || u32::from(sync.tx_down_counter_tu) > extended_period_tu {
            return Err(WireError::Invalid("AW schedule"));
        }
        let boundary_tsf_us = reference_tsf_us
            .checked_add(u64::from(sync.tx_down_counter_tu) * TU_US)
            .ok_or(WireError::Invalid("AW timestamp"))?;
        let boundary_sequence = (sync.aw_sequence - sync.aw_sequence % presence).wrapping_add(presence);
        let period_us = i128::from(sync.aw_period_tu) * i128::from(TU_US);
        let aws_per_channel_slot = sync.channel_sequence.as_ref()
            .map_or(presence, |sequence| u16::from(sequence.step_count) + 1);
        Ok(Self { boundary_tsf_us, boundary_sequence, period_us, presence, aws_per_channel_slot })
    }

    fn elapsed_us(&self, now_tsf_us: u64) -> i128 {
        i128::from(now_tsf_us) - i128::from(self.boundary_tsf_us)
    }

    pub fn aw_sequence_at(&self, now_tsf_us: u64) -> u16 {
        let index = self.elapsed_us(now_tsf_us).div_euclid(self.period_us);
        self.boundary_sequence.wrapping_add(index as u16)
    }

    pub fn channel_slot_at(&self, now_tsf_us: u64) -> usize {
        usize::from(self.aw_sequence_at(now_tsf_us) / self.aws_per_channel_slot % 16)
    }

    /// Round the time to the next extended AW up to a whole TU.
    pub fn tx_down_counter_tu(&self, tx_tsf_us: u64) -> Option<u16> {
        let period = self.period_us * i128::from(self.presence);
        let remaining = period - self.elapsed_us(tx_tsf_us).rem_euclid(period);
        u16::try_from((remaining as u64).div_ceil(TU_US)).ok()
    }

    pub fn current_tx_window(&self, now_tsf_us: u64, guard_tu: u16) -> Option<TxWindow> {
        let index = self.elapsed_us(now_tsf_us).div_euclid(self.period_us);
        let window = self.tx_window(index, guard_tu)?;
        (window.earliest_tsf_us..=window.latest_tsf_us).contains(&now_tsf_us).then_some(window)
    }

    /// Guard only channel changes. Without a sequence, guard both edges of each AW.
    pub fn is_in_channel_tx_window(
        &self,
        now_tsf_us: u64,
        sequence: Option<&ChannelSequence>,
        target_channel: u8,
        guard_tu: u16,
    ) -> bool {
        let offset = self.elapsed_us(now_tsf_us).rem_euclid(self.period_us);
        let guard = i128::from(guard_tu) * i128::from(TU_US);
        let first = (offset - guard).div_euclid(self.period_us);
        let last = (offset + guard) / self.period_us;
        let Some(sequence) = sequence else { return first == 0 && last == 0 };

        let aw = self.aw_sequence_at(now_tsf_us);
        let start = i128::from(aw.wrapping_add(first as u16));
        let end = start + (last - first);
        let wrap = i128::from(u16::MAX) + 1;
        let step = i128::from(sequence.step_count) + 1;
        let slots_match = |first_aw: i128, last_aw: i128| {
            let first_slot = first_aw / step;
            let last_slot = (last_aw / step).min(first_slot + 15);
            (first_slot..=last_slot).all(|slot| {
                sequence.resolved_channel((slot % 16) as usize) == Some(target_channel)
            })
        };
        // An AW counter wrap restarts slot zero even when the step does not divide 65536.
        slots_match(start, end.min(wrap - 1))
            && (end < wrap || slots_match(0, (end - wrap).min(wrap - 1)))
    }

    /// Find the first midpoint at or after now. Guard time is deducted at both edges.
    /// The caller selects a shared channel before using the window.
    pub fn next_tx_window(&self, now_tsf_us: u64, guard_tu: u16) -> Option<TxWindow> {
        let until_midpoint = self.period_us / 2 - self.elapsed_us(now_tsf_us);
        let index = -until_midpoint.div_euclid(self.period_us);
        self.tx_window(index, guard_tu)
    }

    fn tx_window(&self, index: i128, guard_tu: u16) -> Option<TxWindow> {
        let period = self.period_us;
        let guard = i128::from(guard_tu) * i128::from(TU_US);
        if guard * 2 >= period {
            return None;
        }
        let start = i128::from(self.boundary_tsf_us) + index * period;
        Some(TxWindow {
            aw_sequence: self.boundary_sequence.wrapping_add(index as u16),
            earliest_tsf_us: u64::try_from((start + guard).max(0)).ok()?,
            midpoint_tsf_us: u64::try_from(start + period / 2).ok()?,
            latest_tsf_us: u64::try_from((start + period - guard - 1).min(i128::from(u64::MAX))).ok()?,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const PERIOD: u64 = 16 * TU_US;
    const BOUNDARY: u64 = 2 * PERIOD;

    fn schedule() -> AwSchedule {
        let sync = SyncParams::channel_6([2; 6], u16::MAX, 4);
        AwSchedule::from_sync(BOUNDARY - 4 * TU_US, &sync).unwrap()
    }

    #[test]
    fn usb_batch_crosses_wrap_and_long_idle_restarts_fit() {
        let mut clock = ClockSynchronizer::new();
        assert!(clock.observe(u32::MAX - 2, 10));
        assert!(clock.observe(4, 10));
        assert_eq!(clock.unwrap_tsf(4), Some((1u64 << 32) + 4));
        assert!(!clock.observe(3, 11));
        assert!(!clock.observe(4, 12));
        assert!(clock.observe(9, 10 + (1 << 31)));
        assert_eq!(clock.unwrap_tsf(9), Some(9));
        assert!(clock.tsf_to_host(9).is_none());
        assert!(schedule().current_tx_window(BOUNDARY + PERIOD - TU_US, 1).is_none());
    }

    #[test]
    fn consecutive_channel_6_slots_have_one_continuous_tx_window() {
        let schedule = schedule();
        let mut seq = ChannelSequence::channel_6();
        seq.slots = std::array::from_fn(|i| [[149, 0x80], [6, 0x51], [6, 0x51], [149, 0x80]][i % 4]);
        for aws_per_slot in [1, 4] {
            seq.step_count = aws_per_slot - 1;
            let slot_us = u64::from(aws_per_slot) * PERIOD;
            let usable = (slot_us + 2 * TU_US)..(3 * slot_us - 2 * TU_US);
            for delta in 0..4 * slot_us {
                assert_eq!(schedule.is_in_channel_tx_window(BOUNDARY + delta, Some(&seq), 6, 2),
                           usable.contains(&delta), "slot length {slot_us}, offset {delta}");
            }
        }
    }

    #[test]
    fn channel_slots_follow_the_advertised_step_independently_of_the_down_counter() {
        let mut sync = SyncParams::channel_6([2; 6], u16::MAX, 4);
        sync.channel_sequence.as_mut().unwrap().step_count = 0;
        let schedule = AwSchedule::from_sync(BOUNDARY - 4 * TU_US, &sync).unwrap();
        assert_eq!(schedule.channel_slot_at(BOUNDARY + PERIOD), 1);
        assert_eq!(schedule.tx_down_counter_tu(BOUNDARY + PERIOD), Some(48));

        sync.channel_sequence = None;
        let fallback = AwSchedule::from_sync(BOUNDARY - 4 * TU_US, &sync).unwrap();
        assert_eq!(fallback.channel_slot_at(BOUNDARY + PERIOD), 0);
    }

    #[test]
    fn long_guards_cover_each_channel_change_within_the_guard() {
        let schedule = schedule();
        let mut sequence = ChannelSequence::channel_6();
        sequence.step_count = 0;
        sequence.slots[3] = [149, 0x80];
        let can_send = |time| schedule.is_in_channel_tx_window(time, Some(&sequence), 6, 20);
        let leaving = BOUNDARY + 3 * PERIOD;
        let returning = leaving + PERIOD;
        assert!(can_send(leaving - 20 * TU_US - 1));
        assert!(!can_send(leaving - 20 * TU_US));
        assert!(!can_send(returning + 20 * TU_US - 1));
        assert!(can_send(returning + 20 * TU_US));

        sequence.step_count = 2;
        sequence.slots[0] = [149, 0x80];
        assert!(!schedule.is_in_channel_tx_window(BOUNDARY - 20 * TU_US, Some(&sequence), 6, 20));
    }

    #[test]
    fn window_with_representable_midpoint_ends_at_max_tsf() {
        let sync = SyncParams::channel_6([2; 6], u16::MAX, 0);
        let boundary = u64::MAX - PERIOD / 2;
        let schedule = AwSchedule::from_sync(boundary, &sync).unwrap();
        let window = schedule.next_tx_window(boundary, 1).unwrap();
        assert_eq!(window.midpoint_tsf_us, u64::MAX);
        assert_eq!(window.latest_tsf_us, u64::MAX);
        assert_eq!(schedule.current_tx_window(u64::MAX, 1), Some(window));
        assert!(AwSchedule::from_sync(u64::MAX, &SyncParams::channel_6([2; 6], 0, 1)).is_err());
    }

    #[test]
    fn guard_follows_channels_across_aw_counter_wrap_and_null_slots() {
        let schedule = schedule();
        let mut seq = ChannelSequence::channel_6();
        seq.step_count = 0;
        // fill_channel == 0xFFFF (AWDL_CHANSEQ_FILL_REPEAT): [0, 0] repeats slot 15 across AW wrap.
        seq.slots[0] = [0, 0];
        for now in [BOUNDARY - 1, BOUNDARY, BOUNDARY + 1] {
            assert!(schedule.is_in_channel_tx_window(now, Some(&seq), 6, u16::MAX));
        }

        // Explicit CHAN_NULL (fill_channel == 0): [0, 0] marks an unavailable slot where the peer is off-channel.
        seq.fill_channel = 0;
        assert!(!schedule.is_in_channel_tx_window(BOUNDARY, Some(&seq), 6, 0));
        assert!(!schedule.is_in_channel_tx_window(BOUNDARY + 4 * TU_US, Some(&seq), 6, 0));
        // Transition from slot 15 (ch 6) into slot 0 (CHAN_NULL) enforces the trailing guard.
        assert!(!schedule.is_in_channel_tx_window(BOUNDARY - 1, Some(&seq), 6, 2));
        assert!(schedule.is_in_channel_tx_window(BOUNDARY - 2 * TU_US - 1, Some(&seq), 6, 2));
        // Transition from slot 0 (CHAN_NULL) into slot 1 (ch 6) enforces the leading guard.
        assert!(!schedule.is_in_channel_tx_window(BOUNDARY + PERIOD, Some(&seq), 6, 2));
        assert!(schedule.is_in_channel_tx_window(BOUNDARY + PERIOD + 2 * TU_US, Some(&seq), 6, 2));

        // Adjacent identical channel slots across the AW counter wrap stay continuous without guard.
        seq.fill_channel = 0xFFFF;
        seq.slots[0] = [6, 0x51];
        for now in [BOUNDARY - 1, BOUNDARY, BOUNDARY + 1] {
            assert!(schedule.is_in_channel_tx_window(now, Some(&seq), 6, u16::MAX));
        }

        seq.slots[0] = [149, 0x80];
        assert!(!schedule.is_in_channel_tx_window(BOUNDARY - 1, Some(&seq), 6, 2));
        assert!(!schedule.is_in_channel_tx_window(BOUNDARY, Some(&seq), 149, 2));
        assert!(schedule.is_in_channel_tx_window(BOUNDARY + 2 * TU_US, Some(&seq), 149, 2));
        assert!(!schedule.is_in_channel_tx_window(BOUNDARY, Some(&seq), 6, 0));
    }

    #[test]
    fn unknown_sequence_guards_both_edges() {
        let schedule = schedule();
        for offset in [0, 2 * TU_US - 1, 2 * TU_US, PERIOD - 2 * TU_US - 1, PERIOD - 2 * TU_US, PERIOD - 1] {
            assert_eq!(schedule.is_in_channel_tx_window(BOUNDARY + offset, None, 149, 2),
                       (2 * TU_US..PERIOD - 2 * TU_US).contains(&offset));
            assert!(schedule.is_in_channel_tx_window(BOUNDARY + offset, None, 149, 0));
            assert!(!schedule.is_in_channel_tx_window(BOUNDARY + offset, None, 149, 8));
        }
    }
}
