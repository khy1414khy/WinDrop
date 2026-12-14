// SPDX-License-Identifier: GPL-2.0-or-later
// Adapted from Linux rtw88. Copyright(c) 2018-2024 Realtek Corporation.
//! Jaguar TXAGC for the CCK, OFDM and HT rates used by the raw MAC.
use crate::{
    Chip, Result,
    channel::Tuning,
    efuse::Board,
    io::RegIo,
    tables::{rtw8812a, rtw8821a},
};
use radio_phy::ChannelWidth::*;
use std::sync::{
    OnceLock,
    atomic::{AtomicU64, Ordering},
};

/// A/B test knob: TXAGC indices (0.5 dB each) subtracted from every programmed rate.
pub(crate) const TX_BACKOFF_ENV: &str = "WINDROP_RTL8812AU_TX_BACKOFF";
pub(crate) const TX_BACKOFF_MAX: u8 = 30;

/// Parse the backoff value. Missing or non-integer values mean 0; integers clamp to `0..=30`.
pub(crate) fn parse_tx_backoff(raw: Option<&str>) -> u8 {
    raw.and_then(|v| v.trim().parse::<i64>().ok())
        .map_or(0, |v| v.clamp(0, i64::from(TX_BACKOFF_MAX)) as u8)
}

fn tx_backoff_override() -> Option<u8> {
    static BACKOFF: OnceLock<Option<u8>> = OnceLock::new();
    *BACKOFF.get_or_init(|| {
        let raw = std::env::var(TX_BACKOFF_ENV).ok();
        let value = parse_tx_backoff(raw.as_deref());
        if raw.is_some() {
            log::info!("{TX_BACKOFF_ENV}={value} ({:.1} dB TXAGC backoff)", f32::from(value) / 2.0);
        }
        raw.map(|_| value)
    })
}

/// Gain indices logged per path: OFDM 6M/24M/54M, HT MCS0/MCS7.
pub(crate) const LOGGED_RATES: [usize; 5] = [4, 8, 11, 12, 19];

/// Log 5 GHz TXAGC once per distinct (channel, width, path, gains); AWDL hops retune often.
fn log_5ghz_gains(b: &Board, t: Tuning, path: usize, backoff: u8, gains: &[u8; 28]) {
    static LAST: [AtomicU64; 2] = [AtomicU64::new(0), AtomicU64::new(0)];
    let picked = LOGGED_RATES.map(|i| gains[i]);
    let seed = (u64::from(t.primary) << 8) | t.width as u64;
    let packed = picked.iter().fold(seed, |k, &g| (k << 6) | u64::from(g));
    let key = (1 << 63) | (packed << 5) | u64::from(backoff);
    if LAST[path & 1].swap(key, Ordering::Relaxed) == key {
        return;
    }
    let [o6, o24, o54, m0, m7] = picked;
    log::info!(
        "RTL88xxAU TXAGC 5G: ch={} center={} bw={:?} path={} rfe={} backoff={} ofdm6={o6} ofdm24={o24} ofdm54={o54} mcs0={m0} mcs7={m7}",
        t.primary,
        t.center,
        t.width,
        path,
        b.rfe,
        backoff,
    );
}

fn group(ch: u8) -> usize {
    match ch {
        1..=2 | 36..=42 => 0,
        3..=5 | 44..=50 => 1,
        6..=8 | 52..=58 => 2,
        9..=11 | 60..=64 => 3,
        12..=14 | 100..=106 => 4,
        108..=114 => 5,
        116..=122 => 6,
        124..=130 => 7,
        132..=138 => 8,
        140..=144 => 9,
        149..=155 => 10,
        157..=161 => 11,
        _ => 12,
    }
}
fn nibble(b: u8, high: bool) -> i16 {
    let n = if high { b >> 4 } else { b & 15 };
    i16::from((n << 4) as i8 >> 4)
}
fn base(slot: &[u8; 42], t: Tuning, section: u8) -> i16 {
    let five = t.center > 14;
    let g = group(t.center);
    let level = |i: usize| i16::from(if slot[i] <= 63 { slot[i] } else { 0 });
    if section == 0 {
        return level(if t.primary == 14 { 5 } else { g });
    }
    let mut value = level(if five { 18 + g } else { 6 + g });
    let d = if five { 32 } else { 11 };
    if section == 1 {
        return value + nibble(slot[d], false);
    }
    let two = section == 3;
    match t.width {
        Bw20 => value += nibble(slot[d], true) + if two { nibble(slot[d + 1], false) } else { 0 },
        Bw40 => {
            if two {
                value += nibble(slot[d + 1], true)
            }
        }
        Bw80 => {
            value = (value + level(18 + g + 1)) / 2 + nibble(slot[38], true);
            if two {
                value += nibble(slot[39], true);
            }
        }
    }
    value
}
pub(crate) fn program(io: &mut impl RegIo, b: &Board, t: Tuning) -> Result<()> {
    program_with_backoff(io, b, t, tx_backoff_override())
}

pub(crate) fn program_with_backoff(
    io: &mut impl RegIo,
    b: &Board,
    t: Tuning,
    backoff: Option<u8>,
) -> Result<()> {
    let (profile, limits) = match b.chip {
        Chip::Rtl8812au => (
            if b.rfe == 3 {
                &rtw8812a::BB_PG_RFE3
            } else {
                &rtw8812a::BB_PG
            },
            rtw8812a::LIMITS,
        ),
        Chip::Rtl8821au => (&rtw8821a::BB_PG, rtw8821a::LIMITS),
    };
    let band = usize::from(t.center > 14);
    let default_backoff = if b.chip == Chip::Rtl8812au && band == 1 && b.rfe == 1 { 12 } else { 0 };
    let backoff = i16::from(backoff.unwrap_or(default_backoff).min(TX_BACKOFF_MAX));
    let secondary_center = if t.width == Bw80 {
        if matches!(t.primary_idx, 1 | 3) {
            t.center + 4
        } else {
            t.center - 4
        }
    } else {
        t.center
    };
    for path in 0..usize::from(b.paths) {
        let mut gains = [0u8; 28];
        for (section, (first, last)) in [(0, 3), (4, 11), (12, 19), (20, 27)]
            .into_iter()
            .enumerate()
        {
            if (section == 0 && band == 1) || (section == 3 && b.paths == 1) {
                continue;
            }
            let cap = limits
                .iter()
                .filter(|&&(bw, rs, ch, _)| {
                    usize::from(rs) == section
                        && ((bw == 0 && ch == t.primary)
                            || (section >= 2
                                && bw == 1
                                && t.width != Bw20
                                && ch == secondary_center))
                })
                .map(|row| row.3)
                .min()
                .unwrap_or(63);
            let section_base = base(&b.power[path], t, section as u8);
            for (rate, gain) in gains.iter_mut().enumerate().take(last + 1).skip(first) {
                let rate_offset =
                    i16::from(profile[band][path][rate]) - i16::from(profile[band][path][last]);
                let limit_offset = i16::from(cap) - i16::from(profile[band][0][last]);
                *gain = (section_base + rate_offset.min(limit_offset) - backoff).clamp(0, 63) as u8;
            }
        }
        if band == 1 {
            log_5ghz_gains(b, t, path, backoff as u8, &gains);
        }
        let port = 0xc20 + (path as u16) * 0x200;
        let end = if b.paths == 1 { 20 } else { 28 };
        for i in ((if band == 1 { 4 } else { 0 })..end).step_by(4) {
            io.write_block(port + i as u16, &gains[i..i + 4])?;
        }
        let mut p = gains[19];
        let mut training = [0; 3];
        for (byte, step) in training.iter_mut().zip([10, 8, 6]) {
            p = p.saturating_sub(step).max(2);
            *byte = p;
        }
        io.write_block(if path == 0 { 0xc54 } else { 0xe54 }, &training)?;
    }
    Ok(())
}
