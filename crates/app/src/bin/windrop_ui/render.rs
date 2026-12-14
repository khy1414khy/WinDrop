//! iOS Dynamic Island 풍 AirDrop 상태 렌더링.

use std::f32::consts::PI;
use std::path::PathBuf;

use windrop::pipeline::PeerInfo;
use crate::dongle::{DongleEntry, DriverMode, RowAction, SupportLevel};
use crate::gfx::{Align, Canvas, fade, rgba};
use crate::model::{DONGLE_NOTICE_H, DONGLE_ROW_H, DONGLE_ROWS, PEER_ROWS, dongle_action_rect, dongle_actions, Button, ErrorKind, Island, Link, Rect, View};
use crate::strings::{Lang, Strings};
use std::time::Duration;

const OBSIDIAN: u32 = 0x0A0A0E;
const BLUE: u32 = 0x0A84FF;
const CYAN: u32 = 0x64D2FF;
const GREEN: u32 = 0x30D158;
const RED: u32 = 0xFF453A;
const ORANGE: u32 = 0xFF9F0A;
const WHITE: u32 = 0xFFFFFF;
const SECONDARY: u32 = 0xEBEBF5;

pub fn island(c: &Canvas, s: &Island) {
    let p = s.bar();
    let radius = p.island_radius();
    shadow(c, &p, radius);
    c.fill_round_rect_vgradient(p.x, p.y, p.w, p.h, radius, rgba(0x15151A, 1.0), rgba(OBSIDIAN, 1.0));
    c.clip_round_rect(p.x, p.y, p.w, p.h, radius);
    let a = s.anim.content;
    let layout = s.content_rect();
    if s.drag_hover && matches!(s.view, View::Idle | View::Awake) {
        drag_hover_bar(c, s, &layout, a);
    } else {
        let p = &layout;
        match &s.view {
            View::Idle => idle(c, s, p, a),
            View::Awake => awake(c, s, p, a),
            View::Ask { title, summary } => ask(c, s, p, a, title, summary),
            View::Uploading { bytes, kbps, total } => uploading(c, s, p, a, *bytes, *kbps, *total),
            View::Completed { count, first, bytes, elapsed } => {
                completed(c, s, p, a, *count, first);
                completion_speed(c, s, p, a, *bytes, *elapsed);
            }
            View::ItemCompleted { is_url, value, count, copied } => {
                let t = s.strings();
                let title = if *is_url { t.fmt_link_received(*count, *copied) } else { t.fmt_text_copied(*count) };
                item_completed(c, s, p, a, &title, value);
            }
            View::SendPick { files, peers } => send_pick(c, s, p, a, files, peers),
            View::Sending { peer_name, waiting_accept, bytes, kbps, total } => {
                sending(c, s, p, a, peer_name, *waiting_accept, *bytes, *kbps, *total)
            }
            View::SendCompleted { peer_name, count, bytes, elapsed } => {
                send_completed(c, s, p, a, peer_name, *count);
                completion_speed(c, s, p, a, *bytes, *elapsed);
            }
            View::DongleSettings { dongles, scanning, busy, notice, ble_wakeup } => {
                dongle_settings(c, s, p, a, dongles, *scanning, *busy, notice.as_deref(), *ble_wakeup)
            }
            View::Error { kind, msg } => error(c, s, p, a, *kind, msg),
        }
    }
    c.reset_clip();
    let border = if s.drag_hover && matches!(s.view, View::Idle | View::Awake) {
        rgba(CYAN, 0.85)
    } else if s.hovered_button() == Some(Button::OpenSendPicker) {
        rgba(BLUE, 0.55)
    } else {
        rgba(WHITE, 0.14)
    };
    let border_w = if s.drag_hover && matches!(s.view, View::Idle | View::Awake) { 2.0 } else { 1.0 };
    c.stroke_round_rect(p.x + 0.5, p.y + 0.5, p.w - 1.0, p.h - 1.0, radius - 0.5, border_w, border);
}

fn shadow(c: &Canvas, p: &Rect, radius: f32) {
    for i in 1..=5 {
        let grow = i as f32 * 1.6;
        c.fill_round_rect(p.x - grow, p.y - grow * 0.4 + 2.0, p.w + grow * 2.0, p.h + grow * 2.0, radius + grow, rgba(0, 0.05));
    }
}

/// WinDrop 엠블럼 (#21 전파 한 칸): 둥근 파란 타일 3칸 + 우하단 시안 전파 호 2겹.
pub fn emblem(c: &Canvas, cx: f32, cy: f32, r: f32, alpha: f32, glow: f32) {
    if glow > 0.0 {
        c.fill_circle(cx, cy, r * (1.18 + 0.12 * glow), rgba(BLUE, 0.22 * glow * alpha));
    }
    let side = r * 1.80;
    let x0 = cx - side / 2.0;
    let y0 = cy - side / 2.0;
    let gap = (side * (3.0 / 22.0)).max(1.8);
    let tile = (side - gap) / 2.0;
    let rx = (tile * 0.22).max(1.4);
    let top_col = rgba(0x289BFF, alpha);
    let bot_col = rgba(BLUE, alpha);

    // 좌상단 · 우상단 · 좌하단 3개 타일
    c.fill_round_rect_vgradient(x0, y0, tile, tile, rx, top_col, bot_col);
    c.fill_round_rect_vgradient(x0 + tile + gap, y0, tile, tile, rx, top_col, bot_col);
    c.fill_round_rect_vgradient(x0, y0 + tile + gap, tile, tile, rx, top_col, bot_col);

    // 우하단 1칸: 우하단 모서리에서 좌상단으로 퍼지는 시안 전파 호 2겹
    let inset = side * (0.5 / 22.0);
    let (acx, acy) = (x0 + side - inset, y0 + side - inset);
    let stroke = (side * (2.4 / 22.0)).max(1.5);
    c.arc(acx, acy, side * (8.5 / 22.0), 180.0, 90.0, stroke, rgba(0x22D3EE, alpha));
    c.arc(acx, acy, side * (5.0 / 22.0), 180.0, 90.0, stroke, rgba(0x67E8F9, alpha));
}

/// 엠블럼 주변으로 퍼져 나가는 물결.
fn ripples(c: &Canvas, cx: f32, cy: f32, r: f32, phase: f32, alpha: f32) {
    for i in 0..3 {
        let t = (phase * 0.7 + i as f32 / 3.0).fract();
        c.stroke_circle(cx, cy, r * (1.0 + t * 0.9), 1.6, rgba(CYAN, (1.0 - t) * 0.55 * alpha));
    }
}

fn hide_button(c: &Canvas, s: &Island, alpha: f32) -> bool {
    let Some((_, r)) = s.buttons().into_iter().find(|(b, _)| *b == Button::Hide) else { return false };
    let hot = s.hovered_button() == Some(Button::Hide);
    let (cx, cy) = (r.x + r.w / 2.0, r.y + r.h / 2.0);
    c.fill_circle(cx, cy, r.w / 2.0, rgba(WHITE, if hot { 0.20 } else { 0.10 } * alpha));
    let d = 4.2;
    let col = rgba(WHITE, if hot { 0.95 } else { 0.7 } * alpha);
    c.line(cx - d, cy - d, cx + d, cy + d, 1.6, col);
    c.line(cx + d, cy - d, cx - d, cy + d, 1.6, col);
    true
}

fn status_dot(c: &Canvas, s: &Island, p: &Rect, color: u32, alpha: f32) {
    let (cx, cy) = (p.right() - 24.0, p.y + p.h / 2.0);
    let wave = 0.5 + 0.5 * (s.anim.pulse * PI * 0.8).sin();
    c.fill_circle(cx, cy, 4.0 + 3.0 * wave, rgba(color, 0.18 * alpha));
    c.fill_circle(cx, cy, 4.0, rgba(color, alpha));
}

/// `"{name}"`는 흰색, `" · {rest}"`는 보조색으로 이어 그린다.
#[allow(clippy::too_many_arguments)]
fn two_tone(c: &Canvas, x: f32, y: f32, w: f32, h: f32, name: &str, rest: &str, rest_color: u32, alpha: f32) {
    let size = 13.5;
    let rest_w = c.text_width(rest, size, false).ceil();
    let name_w = c.text_width(name, size, true).ceil().min((w - rest_w).max(0.0));
    c.text(name, x, y, name_w, h, size, true, rgba(WHITE, 0.96 * alpha), Align::Left);
    c.text(rest, x + name_w, y, w - name_w, h, size, false, fade(rest_color, alpha), Align::Left);
}

fn idle(c: &Canvas, s: &Island, p: &Rect, a: f32) {
    let glow = 0.35 + 0.35 * (s.anim.pulse * PI * 0.5).sin();
    let r = (p.h / 2.0 - 10.0).max(6.0);
    emblem(c, p.x + 12.0 + r, p.y + p.h / 2.0, r, a, glow);
    let tx = p.x + 24.0 + r * 2.0;
    let rest = format!(" · {}", s.status_label());
    two_tone(c, tx, p.y, p.right() - tx - 44.0, p.h, &s.name, &rest, rgba(SECONDARY, 0.62), a);
    if !hide_button(c, s, a) {
        let color = match s.link {
            Link::Starting => 0x8E8E93,
            Link::Ready => GREEN,
            Link::Offline(_) => ORANGE,
            Link::Stopped(_) => RED,
        };
        status_dot(c, s, p, color, a);
    }
}

fn awake(c: &Canvas, s: &Island, p: &Rect, a: f32) {
    let t = s.strings();
    let r = (p.h / 2.0 - 11.0).max(6.0);
    let (cx, cy) = (p.x + 14.0 + r, p.y + p.h / 2.0);
    ripples(c, cx, cy, r, s.anim.pulse, a);
    emblem(c, cx, cy, r, a, 0.6 + 0.4 * (s.anim.pulse * PI * 1.4).sin());
    let tx = p.x + 28.0 + r * 2.0;
    let rest = format!(" · {}", t.fmt_channel(s.channel));
    two_tone(c, tx, p.y, p.right() - tx - 44.0, p.h, t.iphone_detected, &rest, rgba(CYAN, 1.0), a);
    if !hide_button(c, s, a) {
        status_dot(c, s, p, CYAN, a);
    }
}

fn action_button(c: &Canvas, r: &Rect, label: &str, bg: u32, fg: u32, bold: bool, alpha: f32) {
    c.fill_round_rect(r.x, r.y, r.w, r.h, r.h / 2.0, fade(bg, alpha));
    c.text(label, r.x, r.y, r.w, r.h, 14.0, bold, fade(fg, alpha), Align::Center);
}

/// 버튼 상태별 배경: 기본 / 마우스 오버 / 누름.
fn button_bg(s: &Island, b: Button, normal: u32, hover: u32, pressed: u32) -> u32 {
    if s.pressed == Some(b) {
        pressed
    } else if s.hovered_button() == Some(b) {
        hover
    } else {
        normal
    }
}

fn ask(c: &Canvas, s: &Island, p: &Rect, a: f32, title: &str, summary: &str) {
    let t = s.strings();
    let r = 20.0;
    let (cx, cy) = (p.x + 18.0 + r, p.y + 18.0 + r);
    ripples(c, cx, cy, r, s.anim.pulse * 0.8, a * 0.8);
    emblem(c, cx, cy, r, a, 0.5 + 0.5 * (s.anim.pulse * PI).sin());
    let tx = cx + r + 14.0;
    let tw = p.right() - tx - 18.0;
    c.text("WinDrop", tx, p.y + 13.0, tw, 16.0, 11.5, false, rgba(SECONDARY, 0.55 * a), Align::Left);
    c.text(title, tx, p.y + 28.0, tw, 22.0, 15.5, true, rgba(WHITE, a), Align::Left);
    c.text_with_middle_ellipsis(summary, Rect { x: tx, y: p.y + 50.0, w: tw, h: 20.0 }, 12.5, false, rgba(SECONDARY, 0.62 * a));
    for (b, rect) in s.buttons() {
        match b {
            Button::Decline => {
                let bg = button_bg(s, b, rgba(0x3B1A1E, 1.0), rgba(0x4C2227, 1.0), rgba(0x2A1215, 1.0));
                action_button(c, &rect, t.ask_decline, bg, rgba(0xFF6961, 1.0), true, a);
            }
            Button::Accept => {
                let bg = button_bg(s, b, rgba(BLUE, 1.0), rgba(0x2D97FF, 1.0), rgba(0x0062CC, 1.0));
                action_button(c, &rect, t.ask_accept, bg, rgba(WHITE, 1.0), true, a);
            }
            _ => {}
        }
    }
}

fn transfer_percent(bytes: u64, total: Option<u64>) -> Option<u8> {
    let total = total.filter(|&n| n > 0)?;
    Some((u128::from(bytes.min(total)) * 100 / u128::from(total)) as u8)
}

fn transfer_amount(bytes: u64) -> (String, &'static str) {
    let (divisor, unit) = match bytes {
        0 => (1024, "KB"),
        1..1024 => (1, "B"),
        1024..1_048_576 => (1024, "KB"),
        1_048_576..1_073_741_824 => (1_048_576, "MB"),
        _ => (1_073_741_824, "GB"),
    };
    let value = format!("{:.1}", bytes as f64 / f64::from(divisor));
    (value.trim_end_matches(".0").to_owned(), unit)
}

fn transfer_detail(bytes: u64, total: Option<u64>, kbps: f64, t: &Strings) -> String {
    let (done, unit) = transfer_amount(bytes);
    let total = total.filter(|&n| n > 0);
    let amount = match total {
        Some(n) => {
            let (size, total_unit) = transfer_amount(n);
            if unit == total_unit || bytes == 0 {
                format!("{done} / {size} {total_unit}")
            } else {
                format!("{done} {unit} / {size} {total_unit}")
            }
        }
        None => format!("{done} {unit}"),
    };
    let rate = if kbps.is_finite() && kbps > 0.0 { kbps } else { 0.0 };
    let speed = if rate >= 1024.0 {
        format!("{:.1} MB/s", rate / 1024.0)
    } else if rate > 0.0 && rate < 1.0 {
        "<1 KB/s".to_owned()
    } else {
        format!("{rate:.0} KB/s")
    };
    let mut detail = format!("{amount} · {speed}");
    if let Some(n) = total.filter(|&n| bytes < n && rate > 0.0) {
        let seconds = ((n - bytes) as f64 / 1024.0 / rate).ceil() as u64;
        detail.push_str(" · ");
        detail.push_str(&t.fmt_eta(seconds));
    }
    detail
}

const DETAIL_FONT: f32 = 12.5;
const PERCENT_WIDTH: f32 = 52.0;

fn transfer_lines(detail: &str) -> (&str, Option<&str>) {
    // Keep amount and rate on fixed rows as the ETA and digit counts change.
    match detail.split_once(" · ") {
        Some((amount, rate_eta)) => (amount, Some(rate_eta)),
        None => (detail, None),
    }
}

fn transfer_labels(c: &Canvas, p: &Rect, a: f32, title: &str, detail: &str, percent: Option<u8>, cancelling: bool) {
    let x = p.x + 71.0; // 링 오른쪽 끝에서 16만큼 띄운다.
    let w = p.right() - 18.0 - x;
    let (first, second) = transfer_lines(detail);
    let title_y = p.y + if second.is_some() { 6.0 } else { 14.0 };
    let title_w = if percent.is_some() { w - PERCENT_WIDTH } else { w };
    let title_color = if cancelling { 0xFF6961 } else { WHITE };
    c.text(title, x, title_y, title_w, 22.0, 14.5, true, rgba(title_color, a), Align::Left);
    if let Some(pct) = percent {
        c.text(&format!("{pct}%"), x + title_w, title_y, PERCENT_WIDTH, 22.0, 14.0, true, rgba(BLUE, a), Align::Right);
    }
    let color = rgba(SECONDARY, 0.62 * a);
    let y = p.y + if second.is_some() { 28.0 } else { 36.0 };
    c.text(first, x, y, w, 20.0, DETAIL_FONT, false, color, Align::Left);
    if let Some(line) = second {
        c.text(line, x, y + 20.0, w, 20.0, DETAIL_FONT, false, color, Align::Left);
    }
}

fn uploading(c: &Canvas, s: &Island, p: &Rect, a: f32, bytes: u64, kbps: f64, total: Option<u64>) {
    let t = s.strings();
    let r = 19.0;
    let (cx, cy) = (p.x + 17.0 + r, p.y + p.h / 2.0);
    let cancel_hover = s.hovered_button() == Some(Button::CancelUpload);
    let cancel_press = s.pressed == Some(Button::CancelUpload);
    progress_ring(c, s, cx, cy, r, a);
    if cancel_hover || cancel_press {
        // 호버/클릭 시 다운로드 화살표가 빨간 중지 네모(■)로 전환된다.
        let bg_a = if cancel_press { 0.34 } else { 0.20 };
        c.fill_circle(cx, cy, r - 3.0, rgba(RED, bg_a * a));
        let sq = if cancel_press { 11.0 } else { 12.0 };
        let sq_col = if cancel_press { rgba(0xD93025, a) } else { rgba(RED, a) };
        c.fill_round_rect(cx - sq / 2.0, cy - sq / 2.0, sq, sq, 3.0, sq_col);
    } else {
        // 링 가운데 아래 화살표
        let col = rgba(WHITE, 0.92 * a);
        c.line(cx, cy - 7.0, cx, cy + 6.0, 2.4, col);
        c.polyline(&[(cx - 5.5, cy + 0.8), (cx, cy + 6.3), (cx + 5.5, cy + 0.8)], 2.4, col);
    }

    let cancelling = cancel_hover || cancel_press;
    let title = if cancelling { t.click_to_cancel } else { t.receiving };
    let detail = transfer_detail(bytes, total, kbps, t);
    transfer_labels(c, p, a, title, &detail, transfer_percent(bytes, total), cancelling);
}

fn progress_ring(c: &Canvas, s: &Island, cx: f32, cy: f32, r: f32, a: f32) {
    c.stroke_circle(cx, cy, r, 4.5, rgba(WHITE, 0.13 * a));
    c.arc(cx, cy, r, -90.0 + s.anim.spin, s.anim.sweep.min(359.9), 4.5, rgba(BLUE, a));
}

fn completion_detail(bytes: u64, elapsed: Duration, lang: Lang) -> String {
    let (size, unit) = transfer_amount(bytes);
    if elapsed.is_zero() {
        return format!("{size} {unit}");
    }
    let label = match lang {
        Lang::En => "avg",
        Lang::Ko => "평균",
        Lang::Ja | Lang::Zh => "平均",
    };
    let speed = bytes as f64 / 1_048_576.0 / elapsed.as_secs_f64();
    format!("{size} {unit} · {label} {speed:.1} MB/s")
}

fn completion_speed(c: &Canvas, s: &Island, p: &Rect, a: f32, bytes: u64, elapsed: Duration) {
    let detail = completion_detail(bytes, elapsed, s.lang);
    let r = completion_detail_rect(p);
    c.text(&detail, r.x, r.y, r.w, r.h, DETAIL_FONT, false, rgba(SECONDARY, a), Align::Left);
}

fn completion_detail_rect(p: &Rect) -> Rect {
    Rect { x: p.x + 73.0, y: p.y + 63.0, w: p.w - 96.0, h: 18.0 }
}

fn completed(c: &Canvas, s: &Island, p: &Rect, a: f32, count: usize, first: &str) {
    let t = s.strings();
    let r = 20.0;
    let (cx, cy) = (p.x + 19.0 + r, p.y + p.h / 2.0);
    let k = s.anim.check;
    // 진행 링이 닫히면 초록 원이 차오르고 체크가 그려진다.
    progress_ring(c, s, cx, cy, r, a * (1.0 - k));
    let (top_col, bot_col) = if s.pressed == Some(Button::Dismiss) {
        (0x30C860, 0x24A84E)
    } else if s.hovered_button() == Some(Button::Dismiss) {
        (0x66EE90, 0x38D96C)
    } else {
        (0x4CE07A, GREEN)
    };
    c.fill_circle_vgradient(cx, cy, r * (0.55 + 0.45 * k), rgba(top_col, k * a), rgba(bot_col, k * a));
    if s.hovered_button() == Some(Button::Dismiss) {
        c.stroke_circle(cx, cy, r + 1.5, 1.5, rgba(WHITE, 0.35 * k * a));
    }
    check_mark(c, cx, cy, r, k, a);

    let tx = cx + r + 14.0;
    let buttons = s.buttons();
    let open_rect = buttons.iter().find(|(b, _)| *b == Button::OpenFolder).map(|(_, r)| *r);
    let button_x = open_rect.map_or(p.right() - 18.0, |r| r.x);
    let tw = button_x - tx - 10.0;
    c.text(&t.fmt_receive_done(count), tx, p.y + 17.0, tw, 22.0, 14.5, true, rgba(WHITE, a), Align::Left);
    c.text_with_middle_ellipsis(first, Rect { x: tx, y: p.y + 39.0, w: tw, h: 20.0 }, 12.5, false, rgba(SECONDARY, 0.62 * a));
    if let Some(rect) = open_rect {
        let bg = button_bg(s, Button::OpenFolder, rgba(BLUE, 0.22), rgba(BLUE, 0.34), rgba(BLUE, 0.45));
        c.fill_round_rect(rect.x, rect.y, rect.w, rect.h, rect.h / 2.0, fade(bg, a));
        c.text(t.open_folder, rect.x, rect.y, rect.w, rect.h, 12.5, true, rgba(0x4DA3FF, a), Align::Center);
    }
}

fn item_completed(c: &Canvas, s: &Island, p: &Rect, a: f32, title: &str, value: &str) {
    let t = s.strings();
    let r = 20.0;
    let (cx, cy) = (p.x + 19.0 + r, p.y + p.h / 2.0);
    let k = s.anim.check;
    progress_ring(c, s, cx, cy, r, a * (1.0 - k));
    let (top_col, bot_col) = if s.pressed == Some(Button::Dismiss) {
        (0x30C860, 0x24A84E)
    } else if s.hovered_button() == Some(Button::Dismiss) {
        (0x66EE90, 0x38D96C)
    } else {
        (0x4CE07A, GREEN)
    };
    c.fill_circle_vgradient(cx, cy, r * (0.55 + 0.45 * k), rgba(top_col, k * a), rgba(bot_col, k * a));
    if s.hovered_button() == Some(Button::Dismiss) {
        c.stroke_circle(cx, cy, r + 1.5, 1.5, rgba(WHITE, 0.35 * k * a));
    }
    check_mark(c, cx, cy, r, k, a);

    let tx = cx + r + 14.0;
    let buttons = s.buttons();
    let open_rect = buttons.iter().find(|(b, _)| *b == Button::OpenUrl).map(|(_, r)| *r);
    let button_x = open_rect.map_or(p.right() - 18.0, |r| r.x);
    let tw = button_x - tx - 10.0;
    let preview = crate::model::one_line_preview(value, 42);
    c.text(title, tx, p.y + 17.0, tw, 22.0, 14.5, true, rgba(WHITE, a), Align::Left);
    c.text(&preview, tx, p.y + 39.0, tw, 20.0, 12.5, false, rgba(SECONDARY, 0.62 * a), Align::Left);
    if let Some(rect) = open_rect {
        let bg = button_bg(s, Button::OpenUrl, rgba(BLUE, 0.22), rgba(BLUE, 0.34), rgba(BLUE, 0.45));
        c.fill_round_rect(rect.x, rect.y, rect.w, rect.h, rect.h / 2.0, fade(bg, a));
        c.text(t.open_link, rect.x, rect.y, rect.w, rect.h, 12.5, true, rgba(0x4DA3FF, a), Align::Center);
    }
}

/// 길이 비율 `k`(0..=1)만큼 그려지는 체크마크.
fn check_mark(c: &Canvas, cx: f32, cy: f32, r: f32, k: f32, a: f32) {
    if k <= 0.01 {
        return;
    }
    let pts = [(cx - r * 0.40, cy + r * 0.02), (cx - r * 0.12, cy + r * 0.30), (cx + r * 0.42, cy - r * 0.30)];
    let seg = |i: usize| ((pts[i + 1].0 - pts[i].0).powi(2) + (pts[i + 1].1 - pts[i].1).powi(2)).sqrt();
    let (l0, l1) = (seg(0), seg(1));
    let mut left = (l0 + l1) * k.min(1.0);
    let mut drawn = vec![pts[0]];
    for (i, len) in [(0, l0), (1, l1)] {
        let t = (left / len).min(1.0);
        drawn.push((pts[i].0 + (pts[i + 1].0 - pts[i].0) * t, pts[i].1 + (pts[i + 1].1 - pts[i].1) * t));
        left -= len;
        if left <= 0.0 {
            break;
        }
    }
    c.polyline(&drawn, 3.4, rgba(WHITE, a));
}

fn error(c: &Canvas, s: &Island, p: &Rect, a: f32, kind: ErrorKind, msg: &str) {
    let t = s.strings();
    let r = 18.0;
    let (cx, cy) = (p.x + 17.0 + r, p.y + p.h / 2.0);
    let (top_col, bot_col) = if s.pressed == Some(Button::Dismiss) {
        (0xD93025, 0xB82018)
    } else if s.hovered_button() == Some(Button::Dismiss) {
        (0xFF837A, 0xFF564A)
    } else {
        (0xFF6B61, RED)
    };
    c.fill_circle_vgradient(cx, cy, r, rgba(top_col, a), rgba(bot_col, a));
    if s.hovered_button() == Some(Button::Dismiss) {
        c.stroke_circle(cx, cy, r + 1.5, 1.5, rgba(WHITE, 0.35 * a));
    }
    c.line(cx, cy - 8.5, cx, cy + 2.5, 3.2, rgba(WHITE, a));
    c.fill_circle(cx, cy + 8.0, 1.9, rgba(WHITE, a));
    let tx = cx + r + 14.0;
    let tw = p.right() - tx - 18.0;
    let title = match kind {
        ErrorKind::Receive => t.err_title_receive,
        ErrorKind::Send => t.err_title_send,
        ErrorKind::Engine => t.err_title_engine,
        ErrorKind::Timeout => t.err_title_timeout,
    };
    c.text(title, tx, p.y + 12.0, tw, 22.0, 14.5, true, rgba(WHITE, a), Align::Left);
    c.text(msg, tx, p.y + 34.0, tw, 20.0, 12.0, false, rgba(0xFF8A80, 0.9 * a), Align::Left);
}

fn drag_hover_bar(c: &Canvas, s: &Island, p: &Rect, a: f32) {
    let t = s.strings();
    let r = (p.h / 2.0 - 10.0).max(6.0);
    let (cx, cy) = (p.x + 12.0 + r, p.y + p.h / 2.0);
    ripples(c, cx, cy, r, s.anim.pulse * 1.2, a);
    emblem(c, cx, cy, r, a, 0.9);
    let tx = p.x + 24.0 + r * 2.0;
    c.text(t.drop_to_send, tx, p.y, p.right() - tx - 14.0, p.h, 13.5, true, rgba(CYAN, a), Align::Left);
}

fn files_summary(files: &[PathBuf], t: &Strings) -> String {
    match files {
        [] => t.no_files.into(),
        [one] => one
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| t.single_file_fallback.into()),
        [first, rest @ ..] => {
            let name = first
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_else(|| t.file_fallback.into());
            t.fmt_more(&name, rest.len())
        }
    }
}

fn send_pick(c: &Canvas, s: &Island, p: &Rect, a: f32, files: &[PathBuf], peers: &[PeerInfo]) {
    let t = s.strings();
    let r = 13.0;
    let (cx, cy) = (p.x + 18.0 + r, p.y + 27.0);
    emblem(c, cx, cy, r, a, 0.35 + 0.25 * (s.anim.pulse * PI).sin());
    let tx = cx + r + 10.0;
    let buttons = s.buttons();
    let header_end = buttons.iter()
        .filter(|(b, _)| matches!(b, Button::CancelSend | Button::PeerNextPage))
        .map(|(_, rect)| rect.x)
        .fold(p.right(), f32::min);
    let tw = header_end - tx - 6.0;
    c.text(t.send_to_iphone, tx, p.y + 10.0, tw, 18.0, 13.5, true, rgba(WHITE, a), Align::Left);
    let summary = files_summary(files, t);
    c.text_with_middle_ellipsis(&summary, Rect { x: tx, y: p.y + 29.0, w: tw, h: 17.0 }, 11.5, false, rgba(SECONDARY, 0.62 * a));

    for &(b, rect) in &buttons {
        if matches!(b, Button::CancelSend | Button::PeerNextPage) {
            let bg = button_bg(s, b, rgba(WHITE, 0.12), rgba(WHITE, 0.22), rgba(WHITE, 0.30));
            c.fill_round_rect(rect.x, rect.y, rect.w, rect.h, rect.h / 2.0, fade(bg, a));
            let page_label;
            let label = if b == Button::PeerNextPage {
                page_label = format!("{}/{} ›", s.peer_page + 1, peers.len().div_ceil(PEER_ROWS));
                &page_label
            } else {
                t.cancel
            };
            c.text(label, rect.x, rect.y, rect.w, rect.h, 11.5, true, rgba(SECONDARY, 0.9 * a), Align::Center);
        }
    }

    if peers.is_empty() {
        let ry = p.y + 84.0;
        let rx = p.x + 34.0;
        ripples(c, rx, ry, 10.0, s.anim.pulse, a);
        c.fill_circle(rx, ry, 5.0, rgba(CYAN, a));
        c.text(t.searching_iphones, p.x + 56.0, ry - 16.0, p.w - 74.0, 18.0, 13.0, true, rgba(WHITE, 0.92 * a), Align::Left);
        c.text(t.airdrop_everyone_hint, p.x + 56.0, ry + 2.0, p.w - 74.0, 16.0, 11.0, false, rgba(SECONDARY, 0.56 * a), Align::Left);
        return;
    }

    let now = std::time::Instant::now();
    for (b, rect) in buttons {
        let Button::SendPeer(idx) = b else { continue };
        let Some(peer) = peers.get(idx) else { continue };
        let stale = s.peer_is_stale(peer, now);
        let row_alpha = if stale { 0.55 * a } else { a };
        let text_alpha = if stale { 0.80 * a } else { a };
        let bg = button_bg(s, b, rgba(WHITE, 0.08), rgba(BLUE, 0.28), rgba(BLUE, 0.42));
        c.fill_round_rect(rect.x, rect.y, rect.w, rect.h, 12.0, fade(bg, row_alpha));
        c.fill_circle(rect.x + 18.0, rect.y + rect.h / 2.0, 6.0, rgba(BLUE, row_alpha));
        let name = peer.display_name();
        c.text_with_middle_ellipsis(&name, Rect { x: rect.x + 32.0, w: rect.w - 102.0, ..rect }, 13.5, true, rgba(WHITE, text_alpha));
        let (cw, ch) = (56.0, 24.0);
        let cx0 = rect.right() - cw - 8.0;
        let cy0 = rect.y + (rect.h - ch) / 2.0;
        c.fill_round_rect(cx0, cy0, cw, ch, ch / 2.0, rgba(0x0066CC, 0.9 * row_alpha));
        c.text(t.send_button, cx0, cy0, cw, ch, 12.0, true, rgba(WHITE, text_alpha), Align::Center);
    }
}

#[allow(clippy::too_many_arguments)]
fn sending(
    c: &Canvas,
    s: &Island,
    p: &Rect,
    a: f32,
    peer_name: &str,
    waiting_accept: bool,
    bytes: u64,
    kbps: f64,
    total: Option<u64>,
) {
    let t = s.strings();
    let r = 19.0;
    let (cx, cy) = (p.x + 17.0 + r, p.y + p.h / 2.0);
    let cancel_hover = s.hovered_button() == Some(Button::CancelSend);
    let cancel_press = s.pressed == Some(Button::CancelSend);
    progress_ring(c, s, cx, cy, r, a);
    if cancel_hover || cancel_press {
        let bg_a = if cancel_press { 0.34 } else { 0.20 };
        c.fill_circle(cx, cy, r - 3.0, rgba(RED, bg_a * a));
        let sq = if cancel_press { 11.0 } else { 12.0 };
        let sq_col = if cancel_press { rgba(0xD93025, a) } else { rgba(RED, a) };
        c.fill_round_rect(cx - sq / 2.0, cy - sq / 2.0, sq, sq, 3.0, sq_col);
    } else {
        let col = rgba(WHITE, 0.92 * a);
        c.line(cx, cy + 7.0, cx, cy - 6.0, 2.4, col);
        c.polyline(&[(cx - 5.5, cy - 0.8), (cx, cy - 6.3), (cx + 5.5, cy - 0.8)], 2.4, col);
    }

    let cancelling = cancel_hover || cancel_press;
    let title = if cancelling {
        t.click_to_cancel
    } else if waiting_accept {
        &t.fmt_waiting_accept(peer_name)
    } else {
        &t.fmt_sending_to(peer_name)
    };
    if waiting_accept {
        transfer_labels(c, p, a, title, t.waiting_accept_hint, None, cancelling);
    } else {
        let detail = transfer_detail(bytes, total, kbps, t);
        transfer_labels(c, p, a, title, &detail, transfer_percent(bytes, total), cancelling);
    }
}

fn send_completed(c: &Canvas, s: &Island, p: &Rect, a: f32, peer_name: &str, count: usize) {
    let t = s.strings();
    let r = 20.0;
    let (cx, cy) = (p.x + 19.0 + r, p.y + p.h / 2.0);
    let k = s.anim.check;
    progress_ring(c, s, cx, cy, r, a * (1.0 - k));
    let (top_col, bot_col) = if s.pressed == Some(Button::Dismiss) {
        (0x30C860, 0x24A84E)
    } else if s.hovered_button() == Some(Button::Dismiss) {
        (0x66EE90, 0x38D96C)
    } else {
        (0x4CE07A, GREEN)
    };
    c.fill_circle_vgradient(cx, cy, r * (0.55 + 0.45 * k), rgba(top_col, k * a), rgba(bot_col, k * a));
    if s.hovered_button() == Some(Button::Dismiss) {
        c.stroke_circle(cx, cy, r + 1.5, 1.5, rgba(WHITE, 0.35 * k * a));
    }
    check_mark(c, cx, cy, r, k, a);

    let tx = cx + r + 14.0;
    let tw = p.right() - tx - 18.0;
    c.text(&t.fmt_send_done(peer_name), tx, p.y + 15.0, tw, 22.0, 14.5, true, rgba(WHITE, a), Align::Left);
    c.text(&t.fmt_files_sent(count), tx, p.y + 37.0, tw, 20.0, 12.5, false, rgba(SECONDARY, 0.62 * a), Align::Left);
}

#[allow(clippy::too_many_arguments)]
fn dongle_settings(
    c: &Canvas,
    s: &Island,
    p: &Rect,
    a: f32,
    dongles: &[DongleEntry],
    scanning: bool,
    busy: bool,
    notice: Option<&str>,
    ble_wakeup: bool,
) {
    let t = s.strings();
    let r = 13.0;
    let (cx, cy) = (p.x + 16.0 + r, p.y + 26.0);
    emblem(c, cx, cy, r, a, 0.2);

    let tx = cx + r + 10.0;
    let tw = p.right() - tx - 118.0;
    c.text(t.dongle_title, tx, p.y + 9.0, tw, 18.0, 13.5, true, rgba(WHITE, a), Align::Left);

    let (dot_col, sub) = match &s.link {
        Link::Ready => (GREEN, t.fmt_connected_ch(s.channel)),
        Link::Starting => (ORANGE, t.dongle_connecting.into()),
        Link::Offline(_) | Link::Stopped(_) => {
            (ORANGE, s.offline_detail().unwrap_or_else(|| t.status_offline.into()))
        }
    };
    c.fill_circle(tx + 4.0, p.y + 36.0, 3.5, rgba(dot_col, a));
    c.text(&sub, tx + 13.0, p.y + 28.0, tw - 13.0, 16.0, 11.0, false, rgba(SECONDARY, 0.72 * a), Align::Left);

    // 상단 우측 버튼: 새로고침 + 닫기(X)
    for (b, rect) in s.buttons() {
        match b {
            Button::DongleRefresh => {
                let bg = button_bg(s, b, rgba(WHITE, 0.10), rgba(WHITE, 0.20), rgba(WHITE, 0.28));
                c.fill_round_rect(rect.x, rect.y, rect.w, rect.h, rect.h / 2.0, fade(bg, a));
                let label = if scanning { t.dongle_scanning_btn } else { t.dongle_refresh };
                c.text(label, rect.x, rect.y, rect.w, rect.h, 11.0, true, rgba(SECONDARY, 0.92 * a), Align::Center);
            }
            Button::DongleClose => {
                let bg = button_bg(s, b, rgba(WHITE, 0.10), rgba(WHITE, 0.22), rgba(WHITE, 0.30));
                let (bx, by) = (rect.x + rect.w / 2.0, rect.y + rect.h / 2.0);
                c.fill_circle(bx, by, rect.w / 2.0, fade(bg, a));
                let d = 4.0;
                let col = rgba(WHITE, 0.85 * a);
                c.line(bx - d, by - d, bx + d, by + d, 1.7, col);
                c.line(bx + d, by - d, bx - d, by + d, 1.7, col);
            }
            _ => {}
        }
    }

    // 안내 배너
    let mut row_y0 = p.y + 58.0;
    if let Some(msg) = notice {
        let bx = p.x + 16.0;
        let bw = p.w - 32.0;
        let by = p.y + 52.0;
        let bh = DONGLE_NOTICE_H - 4.0;
        c.fill_round_rect(bx, by, bw, bh, 7.0, rgba(CYAN, 0.14 * a));
        c.wrapped_notice(msg, Rect { x: bx + 8.0, y: by, w: bw - 16.0, h: bh }, rgba(CYAN, 0.95 * a));
        row_y0 += DONGLE_NOTICE_H;
    }

    // 감지된 USB Wi-Fi 동글 목록
    if dongles.is_empty() {
        let rx = p.x + 16.0;
        let rw = p.w - 32.0;
        c.fill_round_rect(rx, row_y0, rw, 44.0, 12.0, rgba(WHITE, 0.05 * a));
        if scanning {
            c.text(t.dongle_scanning_msg, rx + 14.0, row_y0 + 12.0, rw - 28.0, 20.0, 12.5, true, rgba(WHITE, 0.85 * a), Align::Left);
        } else {
            c.text(t.dongle_none_title, rx + 14.0, row_y0 + 6.0, rw - 28.0, 17.0, 12.0, true, rgba(WHITE, 0.85 * a), Align::Left);
            c.text(t.dongle_none_sub, rx + 14.0, row_y0 + 23.0, rw - 28.0, 16.0, 10.5, false, rgba(SECONDARY, 0.56 * a), Align::Left);
        }
    } else {
        let first = s.dongle_page * DONGLE_ROWS;
        for (row, d) in dongles.iter().skip(first).take(DONGLE_ROWS).enumerate() {
            let idx = first + row;
            let rx = p.x + 16.0;
            let rw = p.w - 32.0;
            let ry = row_y0 + row as f32 * DONGLE_ROW_H;
            let rh = DONGLE_ROW_H - 6.0;
            c.fill_round_rect(rx, ry, rw, rh, 12.0, rgba(WHITE, 0.06 * a));

            let dot = match (&d.driver_mode, d.support) {
                (DriverMode::WinUsb, SupportLevel::Supported5G | SupportLevel::Supported24G) => GREEN,
                (DriverMode::WinUsb, _) => CYAN,
                _ => ORANGE,
            };
            c.fill_circle(rx + 14.0, ry + rh / 2.0, 4.5, rgba(dot, a));

            let drv_label = match &d.driver_mode {
                DriverMode::WinUsb => t.driver_winusb,
                DriverMode::StandardWifi => t.driver_standard,
                DriverMode::Other(s) if !s.is_empty() => s.as_str(),
                DriverMode::Other(_) => t.driver_unknown,
            };
            let sup_label = match d.support {
                SupportLevel::Supported5G => t.support_5g,
                SupportLevel::Supported24G => t.support_24g,
                SupportLevel::Planned5G => t.support_5g_pending,
                SupportLevel::Generic => t.support_unsupported,
                SupportLevel::NeedsModeSwitch => t.support_mode_switch,
            };
            let title = if d.chipset_hint == d.friendly_name { d.friendly_name.clone() }
                else { format!("{} · {}", d.chipset_hint, d.friendly_name) };
            let speed = crate::dongle::usb_speed_label(d.usb_link);
            let link = if d.usb2_bottleneck { format!("{speed} · {}", t.usb3_tip) } else { speed.to_owned() };
            let action_rect = dongle_action_rect(p, ry);
            let info_x = rx + 26.0;
            let info_w = action_rect.x - info_x - 4.0;
            c.text(&format!("{} · {title}", d.vid_pid()), info_x, ry + 3.0, info_w, 17.0, 12.0, true, rgba(WHITE, 0.95 * a), Align::Left);
            let link_color = if d.usb2_bottleneck { ORANGE } else { SECONDARY };
            c.text(&link, info_x, ry + 21.0, info_w, 15.0, 10.5, false, rgba(link_color, 0.85 * a), Align::Left);
            c.text(&format!("{drv_label} · {sup_label}"), info_x, ry + 36.0, info_w, 16.0, 10.5, false, rgba(SECONDARY, 0.70 * a), Align::Left);

            if busy || d.row_action().is_none() {
                let label = if busy { t.dongle_busy } else { t.dongle_unsupported };
                c.fill_round_rect(action_rect.x, action_rect.y, action_rect.w, action_rect.h, 14.0, rgba(WHITE, 0.08 * a));
                c.text(label, action_rect.x, action_rect.y, action_rect.w, action_rect.h, 10.5, true, rgba(SECONDARY, 0.65 * a), Align::Center);
            } else {
                for (action, rect) in dongle_actions(p, ry, d) {
                    let btn = Button::DongleAction(idx, action);
                    let (label, color, bg) = match action {
                        RowAction::RestoreWifi => (t.dongle_restore_wifi, ORANGE, button_bg(s, btn, rgba(ORANGE, 0.22), rgba(ORANGE, 0.36), rgba(ORANGE, 0.48))),
                        RowAction::SetUpWinUsb => {
                            let label = if d.driver_mode == DriverMode::WinUsb { t.dongle_repair } else { t.dongle_setup_windrop };
                            (label, WHITE, button_bg(s, btn, rgba(BLUE, 0.85), rgba(0x2A9CFF, 0.96), rgba(0x0066CC, 0.98)))
                        }
                        RowAction::SwitchMode => (t.dongle_mode_switch, WHITE, button_bg(s, btn, rgba(ORANGE, 0.80), rgba(0xFFB340, 0.94), rgba(0xCC7A00, 0.98))),
                    };
                    c.fill_round_rect(rect.x, rect.y, rect.w, rect.h, rect.h / 2.0, fade(bg, a));
                    c.text(label, rect.x, rect.y, rect.w, rect.h, 10.5, true, rgba(color, a), Align::Center);
                }
            }
        }
    }

    // 하단 유틸리티 바: 동글 재연결 + BLE 깨우기 토글
    for (b, rect) in s.buttons() {
        match b {
            Button::DongleNextPage => {
                let label = format!("{}/{} ›", s.dongle_page + 1, dongles.len().div_ceil(DONGLE_ROWS));
                c.fill_round_rect(rect.x, rect.y, rect.w, rect.h, 10.0, rgba(WHITE, 0.12 * a));
                c.text(&label, rect.x, rect.y, rect.w, rect.h, 11.5, true, rgba(WHITE, a), Align::Center);
            }
            Button::DongleReconnect => {
                let bg = button_bg(s, b, rgba(WHITE, 0.09), rgba(WHITE, 0.18), rgba(WHITE, 0.26));
                c.fill_round_rect(rect.x, rect.y, rect.w, rect.h, 10.0, fade(bg, a));
                c.text(t.dongle_reconnect, rect.x, rect.y, rect.w, rect.h, 11.5, true, rgba(WHITE, 0.92 * a), Align::Center);
            }
            Button::DongleToggleBle => {
                let (base, hover, press) = if ble_wakeup {
                    (rgba(GREEN, 0.18), rgba(GREEN, 0.28), rgba(GREEN, 0.38))
                } else {
                    (rgba(WHITE, 0.09), rgba(WHITE, 0.18), rgba(WHITE, 0.26))
                };
                let bg = button_bg(s, b, base, hover, press);
                c.fill_round_rect(rect.x, rect.y, rect.w, rect.h, 10.0, fade(bg, a));
                let label = if ble_wakeup { t.dongle_ble_on } else { t.dongle_ble_off };
                let col = if ble_wakeup { rgba(GREEN, 0.98 * a) } else { rgba(SECONDARY, 0.78 * a) };
                c.text(label, rect.x, rect.y, rect.w, rect.h, 11.5, true, col, Align::Center);
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::gfx::{Fonts, Gdiplus, Surface};
    use crate::strings::{Lang, strings};

    fn draw_pixels(s: &Island, fonts: &Fonts, scale: f32) -> (Vec<u32>, usize) {
        draw_pixels_with(s, fonts, scale, island)
    }

    fn draw_pixels_with(s: &Island, fonts: &Fonts, scale: f32, paint: impl FnOnce(&Canvas, &Island)) -> (Vec<u32>, usize) {
        use windows::Win32::Graphics::Gdi::{BITMAP, GetCurrentObject, GetObjectW, OBJ_BITMAP};
        let width = (crate::model::CANVAS_W * scale) as i32;
        let height = ((s.bar().bottom() + 12.0) * scale).ceil() as i32;
        let surface = Surface::new(width, height).unwrap();
        paint(&surface.canvas(fonts, scale).unwrap(), s);
        let mut dib = BITMAP::default();
        let bytes = size_of::<BITMAP>() as i32;
        unsafe {
            let bitmap = GetCurrentObject(surface.hdc, OBJ_BITMAP);
            assert_eq!(GetObjectW(bitmap, bytes, Some((&raw mut dib).cast())), bytes);
            assert!(!dib.bmBits.is_null());
            assert_eq!(dib.bmWidthBytes, width * 4);
            // Surface owns the top-down DIB until its pixels have been copied.
            (std::slice::from_raw_parts(dib.bmBits.cast(), (width * height) as usize).to_vec(), width as usize)
        }
    }

    #[test]
    fn unstable_notice_shows_its_last_character_at_four_dpis() {
        use crate::model::OfflineKind;
        let _gdiplus = Gdiplus::startup().unwrap();
        let now = std::time::Instant::now();
        for lang in [Lang::En, Lang::Ko, Lang::Ja, Lang::Zh] {
            let fonts = Fonts::for_lang(lang);
            let mut s = Island::with_lang("PC", lang, now);
            s.on_offline(OfflineKind::Unstable(Some("USB timeout".into())), true, now);
            s.open_dongle_settings(true, now);
            (s.anim.w, s.anim.h) = s.view.size();
            s.anim.content = 1.0;
            let message = strings(lang).notice_unstable;
            let mut shorter = message.to_owned();
            shorter.pop();
            for scale in [1.0, 1.25, 1.5, 2.0] {
                s.set_dongle_notice(message, false);
                let (full, stride) = draw_pixels(&s, &fonts, scale);
                s.set_dongle_notice(&shorter, false);
                let (short, _) = draw_pixels(&s, &fonts, scale);
                let top = ((s.bar().y + 52.0) * scale).floor() as usize;
                let bottom = ((s.bar().y + 58.0 + DONGLE_NOTICE_H) * scale).ceil() as usize;
                let mut changed = 0;
                for (i, (a, b)) in full.iter().zip(short).enumerate() {
                    if *a != b {
                        assert!((top..bottom).contains(&(i / stride)));
                        changed += 1;
                    }
                }
                assert!(changed > 0, "{lang:?} {scale}x: truncated notice");
            }
        }
    }

    #[test]
    fn stale_picker_keeps_send_label_contrast_at_four_dpis() {
        use windrop::pipeline::PipelineEvent;
        use std::time::{Duration, Instant};
        fn luminance(color: u32) -> f32 {
            let channel = |shift: u32| {
                let v = ((color >> shift) & 255) as f32 / 255.0;
                if v <= 0.04045 { v / 12.92 } else { ((v + 0.055) / 1.055).powf(2.4) }
            };
            0.2126 * channel(16) + 0.7152 * channel(8) + 0.0722 * channel(0)
        }
        let _gdiplus = Gdiplus::startup().unwrap();
        let now = Instant::now();
        let seen = now - Duration::from_secs(180);
        let phone = PeerInfo {
            id: "phone".into(), ip: std::net::Ipv6Addr::LOCALHOST, port: 8770,
            computer_name: Some("iPhone".into()), model_name: None, discoverable: true, cert_sha256: None,
        };
        let fresh = PipelineEvent::PeerDiscovered(PeerInfo { ip: "::2".parse().unwrap(), ..phone.clone() });
        let stale = PipelineEvent::PeerDiscovered(phone);
        for lang in [Lang::En, Lang::Ko, Lang::Ja, Lang::Zh] {
            let fonts = Fonts::for_lang(lang);
            let mut s = Island::with_lang("PC", lang, seen);
            s.on_event(&stale, seen);
            s.on_event(&fresh, now);
            s.start_send_pick(vec!["photo.jpg".into()], now);
            (s.anim.w, s.anim.h) = s.view.size();
            s.anim.content = 1.0;
            s.pressed = Some(Button::SendPeer(0));
            let rows: Vec<_> = s.buttons().into_iter().filter_map(|(b, r)| matches!(b, Button::SendPeer(_)).then_some(r)).collect();
            assert_eq!(rows.len(), 2);
            for scale in [1.0, 1.25, 1.5, 2.0] {
                let (pixels, stride) = draw_pixels(&s, &fonts, scale);
                let at = |x: f32, y: f32| pixels[(y * scale) as usize * stride + (x * scale) as usize];
                let dot = |r: &Rect| luminance(at(r.x + 18.0, r.y + r.h * 0.5));
                assert!(dot(&rows[0]) < dot(&rows[1]), "{lang:?} {scale}x: stale marker");
                for row in &rows {
                    let cy = row.y + row.h * 0.5;
                    let cx = row.right() - 36.0;
                    let bg = luminance(at(cx - 24.0, cy));
                    let mut ink = 0.0_f32;
                    for y in -8..=8 {
                        for x in -19..=19 {
                            ink = ink.max(luminance(at(cx + x as f32, cy + y as f32)));
                        }
                    }
                    let contrast = (ink + 0.05) / (bg + 0.05);
                    assert!(contrast >= 4.5, "{lang:?} {scale}x: send contrast {contrast:.2}");
                }
            }
        }
    }

    #[test]
    fn transfer_percentage_requires_a_total_and_reaches_100_only_when_complete() {
        assert_eq!(transfer_percent(0, None), None);
        assert_eq!(transfer_percent(0, Some(0)), None);
        assert_eq!(transfer_percent(999, Some(1000)), Some(99));
        assert_eq!(transfer_percent(u64::MAX - 1, Some(u64::MAX)), Some(99));
        assert_eq!(transfer_percent(u64::MAX, Some(u64::MAX)), Some(100));
        assert_eq!(transfer_percent(101, Some(100)), Some(100));
    }

    #[test]
    fn transfer_detail_shows_amount_rate_and_remaining_time() {
        let en = strings(Lang::En);
        assert_eq!(transfer_detail(153 << 20, Some(512 << 20), 11.6 * 1024.0, en),
            "153 / 512 MB · 11.6 MB/s · 31s left");
        assert_eq!(transfer_detail(512, Some(1024), 1023.0, en), "512 B / 1 KB · 1023 KB/s · 1s left");
        assert_eq!(transfer_detail(0, Some(130 << 20), 1024.0, en), "0 / 130 MB · 1.0 MB/s · 2m 10s left");
        assert_eq!(transfer_detail(1 << 30, Some(3 << 29), 0.0, en), "1 / 1.5 GB · 0 KB/s");
        assert_eq!(transfer_detail(1024, Some(2048), 0.25, en), "1 / 2 KB · <1 KB/s · 4s left");
        for unknown in [None, Some(0)] {
            assert_eq!(transfer_detail(1_572_864, unknown, 1024.0, en), "1.5 MB · 1.0 MB/s");
        }
        for rate in [0.0, -1.0, f64::NAN, f64::INFINITY] {
            assert_eq!(transfer_detail(0, Some(10), rate, en), "0 / 10 B · 0 KB/s");
        }
        for bytes in [2048, 3072] {
            assert_eq!(transfer_detail(bytes, Some(2048), 1.0, en), format!("{} / 2 KB · 1 KB/s", bytes / 1024));
        }
        assert!(transfer_detail(u64::MAX - 1, Some(u64::MAX), 1.0, en).ends_with(" · 1s left"));
    }

    #[test]
    fn completion_speed_fits_both_cards_in_each_language() {
        let _gdiplus = Gdiplus::startup().unwrap();
        for (lang, label) in [(Lang::En, "avg"), (Lang::Ko, "평균"), (Lang::Ja, "平均"), (Lang::Zh, "平均")] {
            let bytes = 504 << 20;
            let elapsed = Duration::from_secs(120);
            let detail = completion_detail(bytes, elapsed, lang);
            assert_eq!(detail, format!("504 MB · {label} 4.2 MB/s"));
            assert_eq!(completion_detail(bytes, Duration::ZERO, lang), "504 MB");
            assert_eq!(completion_detail(0, elapsed, lang), format!("0 KB · {label} 0.0 MB/s"));
            let fonts = Fonts::for_lang(lang);
            let mut s = Island::with_lang("PC", lang, std::time::Instant::now());
            for view in [
                View::Completed { count: 1, first: "photo.jpg".into(), bytes, elapsed },
                View::SendCompleted { count: 1, peer_name: "iPhone".into(), bytes, elapsed },
            ] {
                s.view = view;
                let p = s.content_rect();
                let row = completion_detail_rect(&p);
                assert!(row.y + row.h <= p.y + p.h);
                assert!(s.buttons().iter().all(|(_, b)| b.y + b.h <= row.y || b.right() <= row.x));
                for scale in [1.0, 1.25, 1.5, 2.0] {
                    let surface = Surface::new((p.w * scale) as i32, (p.h * scale) as i32).unwrap();
                    let c = surface.canvas(&fonts, scale).unwrap();
                    let width = c.text_width(&detail, DETAIL_FONT, false);
                    assert!(width > 0.0 && width.ceil() <= row.w);
                }
            }
        }
    }

    #[test]
    fn transfer_card_lines_fit_four_languages_at_four_dpis() {
        let _gdiplus = Gdiplus::startup().unwrap();
        let now = std::time::Instant::now();
        for lang in [Lang::En, Lang::Ko, Lang::Ja, Lang::Zh] {
            let fonts = Fonts::for_lang(lang);
            let mut s = Island::with_lang("PC", lang, now);
            for dpi in [96, 120, 144, 192] {
                let scale = dpi as f32 / 96.0;
                let surface = Surface::new((400.0 * scale) as i32, (96.0 * scale) as i32).unwrap();
                let c = surface.canvas(&fonts, scale).unwrap();
                for (bytes, n, kbps) in [
                    (153 << 20, 512 << 20, 11.6 * 1024.0),
                    (1536 << 10, 1023 << 30, 1023.0),
                    (u64::MAX / 2, u64::MAX, 0.25),
                    (1 << 30, 1 << 30, 1024.0),
                ] {
                    let total = Some(n);
                    let detail = transfer_detail(bytes, total, kbps, strings(lang));
                    for view in [
                        View::Uploading { bytes, kbps, total },
                        View::Sending { peer_name: "iPhone".into(), waiting_accept: false, bytes, kbps, total },
                    ] {
                        s.view = view;
                        (s.anim.w, s.anim.h) = s.view.size();
                        s.anim.content = 1.0;
                        let p = s.content_rect();
                        let width = p.w - 71.0 - 18.0;
                        let (first, second) = transfer_lines(&detail);
                        assert!(second.is_some_and(|line| line.contains("/s")));
                        let detail_y = p.y + if second.is_some() { 28.0 } else { 36.0 };
                        for line in [Some(first), second].into_iter().flatten() {
                            let measured = c.text_width(line, DETAIL_FONT, false);
                            assert!(measured > 0.0 && measured.ceil() <= width, "{lang:?} {dpi} DPI: {line} ({measured} > {width})");
                        }
                        // 백분율의 파란 픽셀은 제목 행 오른쪽에만 있어야 한다.
                        let (pixels, stride) = draw_pixels(&s, &fonts, scale);
                        let mut percent_ink = 0;
                        for (i, pixel) in pixels.iter().enumerate() {
                            let x = (i % stride) as f32 / scale;
                            let y = (i / stride) as f32 / scale;
                            if x >= p.x + 71.0 && (pixel & 255) > ((pixel >> 16) & 255) + 100 {
                                assert!(x >= p.right() - 18.0 - PERCENT_WIDTH && y < detail_y);
                                percent_ink += 1;
                            }
                        }
                        assert!(percent_ink > 0, "{lang:?} {dpi} DPI: missing percentage");

                        // 같은 배경 위에 넉넉한 영역으로 그린 원문과 비교해 말줄임과 잘림을 검출한다.
                        s.anim.content = 0.0;
                        let (reference, _) = draw_pixels_with(&s, &fonts, scale, |canvas, state| {
                            island(canvas, state);
                            for (index, line) in [Some(first), second].into_iter().flatten().enumerate() {
                                let y = detail_y + 20.0 * index as f32;
                                canvas.text(line, p.x + 71.0, y - 10.0, width + 64.0, 40.0,
                                    DETAIL_FONT, false, rgba(SECONDARY, 0.62), Align::Left);
                            }
                        });
                        let x = ((p.x + 71.0) * scale).floor() as usize;
                        for y in (detail_y * scale).ceil() as usize..(p.bottom() * scale) as usize {
                            let row = y * stride + x..(y + 1) * stride;
                            assert!(pixels[row.clone()] == reference[row], "{lang:?} {dpi} DPI row {y}: {detail}");
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn row_actions_fit_all_four_windows_fonts() {
        let _gdiplus = Gdiplus::startup().unwrap();
        let surface = Surface::new(456, 356).unwrap();
        for lang in [Lang::En, Lang::Ko, Lang::Ja, Lang::Zh] {
            let fonts = Fonts::for_lang(lang);
            let canvas = surface.canvas(&fonts, 1.0).unwrap();
            let t = strings(lang);
            let row_button = dongle_action_rect(&Rect { x: 0.0, y: 0.0, w: 424.0, h: 54.0 }, 0.0);
            let info_w = row_button.x - 46.0;
            for label in [
                crate::dongle::usb_speed_label(Some(nusb::Speed::SuperPlus)).to_owned(),
                format!("{} · {}", crate::dongle::usb_speed_label(Some(nusb::Speed::High)), t.usb3_tip),
                format!("{} · {}", t.driver_standard, t.support_5g_pending),
            ] {
                let width = canvas.text_width(&label, 10.5, false);
                assert!(width > 0.0 && width <= info_w, "{lang:?} {label}: {width} > {info_w}");
            }
            for label in [t.dongle_mode_switch, t.dongle_setup_windrop, t.dongle_restore_wifi, t.dongle_repair, t.dongle_unsupported] {
                let width = canvas.text_width(label, 10.5, true);
                assert!(width > 0.0 && width <= row_button.w, "{lang:?} {label}: {width}");
            }
        }
    }

    // gfx.rs에서 옮김: windrop-ui 전용 모델(Island)을 쓰므로 gfx를 공유하는 다른 바이너리와 분리한다.
    #[test]
    fn long_localized_filenames_stay_inside_the_paged_picker_header_at_four_dpis() {
        use crate::model::{Button, CANVAS_W, Island, PEER_ROWS, View};
        use crate::strings::Lang;
        use crate::gfx::{Fonts, Gdiplus, Surface};
        use windrop::pipeline::PeerInfo;

        let _graphics = Gdiplus::startup().unwrap();
        let peer = PeerInfo {
            id: "1".into(), ip: std::net::Ipv6Addr::LOCALHOST, port: 8770,
            computer_name: Some("iPhone".into()), model_name: None, discoverable: true,
            cert_sha256: None,
        };
        for (lang, stem) in [(Lang::Ko, "연간설계검토"), (Lang::Ja, "年間設計レビュー"), (Lang::Zh, "年度设计审查")] {
            let fonts = Fonts::for_lang(lang);
            let mut island = Island::with_lang("PC", lang, std::time::Instant::now());
            island.view = View::SendPick { files: vec![], peers: vec![peer.clone(); PEER_ROWS + 1] };
            (island.anim.w, island.anim.h) = island.view.size();
            island.anim.content = 1.0;
            let bar = island.bar();
            let (_, page_button) = island.buttons().into_iter().find(|(b, _)| *b == Button::PeerNextPage).unwrap();
            for scale in [1.0, 1.25, 1.5, 2.0] {
                let surface = Surface::new((CANVAS_W * scale) as i32, ((bar.bottom() + 12.0) * scale).ceil() as i32).unwrap();
                let (dib, got) = surface.dib();
                assert_eq!(got, size_of::<windows::Win32::Graphics::Gdi::BITMAP>() as i32);
                assert!(!dib.bmBits.is_null());
                assert_eq!(dib.bmWidthBytes, surface.width * 4);
                let mut draw = |name: String| {
                    let View::SendPick { files, .. } = &mut island.view else { unreachable!() };
                    *files = vec![name.into()];
                    crate::render::island(&surface.canvas(&fonts, scale).unwrap(), &island);
                    // The graphics context has dropped. Copy the entire top-down 32bpp DIB.
                    unsafe { std::slice::from_raw_parts(
                        dib.bmBits.cast::<u32>(), (surface.width * surface.height) as usize,
                    ) }.to_vec()
                };
                let blank = draw(" ".into());
                let named = draw(format!("{}.pdf", stem.repeat(18)));
                let other_extension = draw(format!("{}.txt", stem.repeat(18)));
                assert!(named != other_extension, "{lang:?} at {scale}x: hidden extension");
                let xs = ((bar.x + 54.0) * scale).floor() as usize..((page_button.x - 6.0) * scale).ceil() as usize;
                let ys = ((bar.y + 29.0) * scale).floor() as usize..((bar.y + 46.0) * scale).ceil() as usize;
                let mut ink = 0;
                for (i, (before, after)) in blank.iter().zip(&named).enumerate() {
                    if before != after {
                        let (x, y) = (i % surface.width as usize, i / surface.width as usize);
                        assert!(xs.contains(&x) && ys.contains(&y), "{lang:?} at {scale}x: ({x}, {y})");
                        ink += 1;
                    }
                }
                assert!(ink > 0, "{lang:?} at {scale}x: missing filename");
            }
        }
    }
}
