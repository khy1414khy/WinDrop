//! Headless GDI+ 2x Retina showcase screenshot exporter (`--render-showcase <dir> [--lang all|en|ko|ja|zh]`).
//! Renders authentic WinDrop Dynamic Island states directly from `render::island` into PNGs for multi-language GitHub READMEs.

use std::net::Ipv6Addr;
use std::path::{Path, PathBuf};
use std::time::Instant;

use windrop::pipeline::PeerInfo;

use crate::dongle::{DongleEntry, DriverMode, SupportLevel};
use crate::gfx::{Align, Canvas, Fonts, Gdiplus, Surface, rgba};
use crate::model::{ErrorKind, Island, Link, View};
use crate::render;
use crate::strings::{Lang, strings};

fn settled_island(lang: Lang, view: View) -> Island {
    let now = Instant::now();
    let mut island = Island::with_lang("WinDrop PC", lang, now);
    island.link = Link::Ready;
    island.channel = 149;
    island.view = view;
    let (w, h) = island.view.size();
    island.anim.w = w;
    island.anim.h = h;
    island.anim.content = 1.0;
    island.anim.sweep = if matches!(island.view, View::Sending { waiting_accept: true, .. }) {
        96.0
    } else {
        240.0 // Both sample transfers are two thirds complete.
    };
    island.anim.check = 1.0;
    island.anim.pulse = 0.6;
    island
}

const CARD_W: f32 = 474.0;
const CARD_TOP: f32 = 42.0; // Space for the caption.
const CARD_BOTTOM: f32 = 22.0; // Space for the last island's shadow.
const STATE_GAP: f32 = 22.0;
const BOARD_W: f32 = 1024.0;
const BOARD_TOP: f32 = 94.0;
const ROW_GAP: f32 = 20.0;
const BOARD_BOTTOM: f32 = 30.0;
const SCALE: f32 = 2.0;

struct Card {
    caption: &'static str,
    states: Vec<(&'static str, Island)>,
}

impl Card {
    fn height(&self) -> f32 {
        CARD_TOP + CARD_BOTTOM + self.states.iter().map(|(_, s)| s.bar().h).sum::<f32>()
            + STATE_GAP * self.states.len().saturating_sub(1) as f32
    }
}

fn row_height(row: &[Card]) -> f32 {
    row.iter().map(Card::height).fold(0.0, f32::max)
}

fn sample_cards(lang: Lang) -> [Card; 4] {
    let t = strings(lang);
    let sample = |view| settled_island(lang, view);
    let peer = "Alex’s iPhone";
    let ask = sample(View::Ask {
        title: "iPhone 16 Pro".into(),
        summary: t.fmt_more("IMG_4821.HEIC", 11),
    });
    let uploading = sample(View::Uploading {
        bytes: 42_800_000,
        kbps: 2_480.0,
        total: Some(64_200_000),
    });
    let url_done = sample(View::ItemCompleted {
        is_url: true,
        value: "https://apple.com/airdrop".into(),
        count: 1,
        copied: true,
    });

    let send_pick = sample(
        View::SendPick {
            files: vec![PathBuf::from("Project_Demo_4K.mp4"), PathBuf::from("Slides.pdf")],
            peers: vec![PeerInfo {
                id: "a1b2c3d4e5f6".into(),
                ip: Ipv6Addr::new(0xfe80, 0, 0, 0, 0xc458, 0x35ff, 0xfea3, 0x67ef),
                port: 8770,
                computer_name: Some(peer.into()),
                model_name: Some("iPhone 16 Pro".into()),
                discoverable: true,
                cert_sha256: None,
            }],
        },
    );

    let dongle = sample(
        View::DongleSettings {
            dongles: vec![
                DongleEntry {
                    vid: 0x0BDA,
                    pid: 0xB812,
                    instance_id: r"USB\VID_0BDA&PID_B812\123456".into(),
                    physical_id: String::new(), usb_port: None,
                    friendly_name: "USB3.0 802.11ac 1200M Adapter".into(),
                    chipset_hint: "RTL8812BU".into(),
                    driver_mode: DriverMode::WinUsb,
                    driver_inf: Some("winusb.inf".into()),
                    driver_provider: Some("Microsoft".into()),
                    support: SupportLevel::Supported5G,
                    usb_link: Some(nusb::Speed::Super),
                    usb2_bottleneck: false,
                },
                DongleEntry {
                    vid: 0x0BDA,
                    pid: 0x8176,
                    instance_id: r"USB\VID_0BDA&PID_8176\000000000001".into(),
                    physical_id: String::new(), usb_port: None,
                    friendly_name: "802.11n WLAN Adapter".into(),
                    chipset_hint: "RTL8188CU".into(),
                    driver_mode: DriverMode::StandardWifi,
                    driver_inf: Some("netrtwlanu.inf".into()),
                    driver_provider: Some("Realtek".into()),
                    support: SupportLevel::Supported24G,
                    usb_link: Some(nusb::Speed::High),
                    usb2_bottleneck: false,
                },
            ],
            scanning: false,
            busy: false,
            notice: Some(t.notice_refreshed.into()),
            ble_wakeup: true,
        },
    );

    let mut drag_hover = sample(View::Idle);
    drag_hover.drag_hover = true;
    let sending = |waiting_accept| sample(View::Sending {
        peer_name: peer.into(),
        waiting_accept,
        bytes: if waiting_accept { 0 } else { 42_800_000 },
        kbps: if waiting_accept { 0.0 } else { 2480.0 },
        total: Some(64_200_000),
    });
    [
        Card { caption: t.showcase_card_ask, states: vec![
            ("state_idle.png", sample(View::Idle)),
            ("state_awake.png", sample(View::Awake)),
            ("state_drag_hover.png", drag_hover),
            ("state_ask.png", ask),
        ] },
        Card { caption: t.showcase_card_send, states: vec![
            ("state_send_pick.png", send_pick),
            ("state_waiting_accept.png", sending(true)),
            ("state_sending.png", sending(false)),
            ("state_send_done.png", sample(View::SendCompleted { peer_name: peer.into(), count: 2, bytes: 504 << 20, elapsed: std::time::Duration::from_secs(120) })),
        ] },
        Card { caption: t.showcase_card_recv, states: vec![
            ("state_uploading.png", uploading),
            ("state_receive_done.png", sample(View::Completed { count: 12, first: "IMG_4821.HEIC".into(), bytes: 504 << 20, elapsed: std::time::Duration::from_secs(120) })),
            ("state_url_done.png", url_done),
            ("state_text_done.png", sample(View::ItemCompleted {
                is_url: false, value: "10:30 · Studio 2".into(), count: 1, copied: true,
            })),
        ] },
        Card { caption: t.showcase_card_dongle, states: vec![
            ("state_dongle.png", dongle),
            ("state_error.png", sample(View::Error { kind: ErrorKind::Engine, msg: t.err_engine_stopped.into() })),
        ] },
    ]
}

fn soft_glow(c: &Canvas<'_>, cx: f32, cy: f32, max_r: f32, rgb: u32, peak_alpha: f32) {
    let steps = 28;
    for i in (1..=steps).rev() {
        let t = i as f32 / steps as f32;
        let r = max_r * t;
        let a = peak_alpha * (1.0 - t).powi(2) / (steps as f32 * 0.22);
        if a > 0.001 {
            c.fill_circle(cx, cy, r, rgba(rgb, a));
        }
    }
}

pub fn export_all_locales(out_dir: &Path) -> Result<(), String> {
    for lang in [Lang::En, Lang::Ko, Lang::Ja, Lang::Zh] {
        export_showcase(out_dir, lang)?;
    }
    Ok(())
}

/// WinDrop 앱 아이콘(`assets/windrop.ico`)을 256/64/48/32/16px 멀티 해상도 PNG-in-ICO 포맷으로 생성한다.
pub fn export_app_icon(out_path: &Path) -> Result<(), String> {
    if let Some(parent) = out_path.parent()
        && !parent.as_os_str().is_empty()
    {
        std::fs::create_dir_all(parent).map_err(|e| format!("create_dir_all failed: {e}"))?;
    }
    let _gdip = Gdiplus::startup().ok_or("GDI+ startup failed")?;
    let fonts = Fonts::for_lang(Lang::En);
    let tmp_dir = tempfile::tempdir().map_err(|e| format!("create temporary icon directory: {e}"))?;

    let sizes: [u32; 5] = [256, 64, 48, 32, 16];
    let mut pngs: Vec<(u32, Vec<u8>)> = Vec::with_capacity(sizes.len());
    for size in sizes {
        let s = size as f32;
        let surf = Surface::new(size as i32, size as i32).ok_or("Could not allocate icon surface")?;
        {
            let c = surf.canvas(&fonts, 1.0).ok_or("icon canvas")?;
            let pad = s * 0.04;
            let box_s = s - pad * 2.0;
            let rx = (box_s * 0.22).max(2.0);
            c.fill_round_rect_vgradient(pad, pad, box_s, box_s, rx, rgba(0x101A2F, 1.0), rgba(0x060C18, 1.0));
            let border = (s * 0.015).max(1.0);
            c.stroke_round_rect(
                pad + border * 0.5,
                pad + border * 0.5,
                box_s - border,
                box_s - border,
                (rx - border * 0.5).max(1.5),
                border,
                rgba(0x64D2FF, 0.30),
            );
            // 배경 안쪽에 WinDrop 엠블럼(3타일 + 시안 전파 호)을 배치
            render::emblem(&c, s * 0.5, s * 0.5, s * 0.36, 1.0, 0.35);
        }
        let png_path = tmp_dir.path().join(format!("icon_{size}.png"));
        if !surf.save_png(&png_path) {
            return Err(format!("Failed to save {}", png_path.display()));
        }
        let bytes = std::fs::read(&png_path).map_err(|e| format!("read {} failed: {e}", png_path.display()))?;
        pngs.push((size, bytes));
    }

    // ICONDIR (6 bytes) + ICONDIRENTRY (16 bytes * N) + PNG payloads
    let count = pngs.len() as u16;
    let mut ico = Vec::new();
    ico.extend_from_slice(&0u16.to_le_bytes()); // reserved
    ico.extend_from_slice(&1u16.to_le_bytes()); // type = 1 (ICO)
    ico.extend_from_slice(&count.to_le_bytes());

    let mut offset = 6u32 + u32::from(count) * 16u32;
    for (size, bytes) in &pngs {
        let dim = if *size >= 256 { 0u8 } else { *size as u8 };
        ico.push(dim); // width (0 = 256)
        ico.push(dim); // height (0 = 256)
        ico.push(0);   // color count
        ico.push(0);   // reserved
        ico.extend_from_slice(&1u16.to_le_bytes()); // planes
        ico.extend_from_slice(&32u16.to_le_bytes()); // bpp
        ico.extend_from_slice(&(bytes.len() as u32).to_le_bytes());
        ico.extend_from_slice(&offset.to_le_bytes());
        offset += bytes.len() as u32;
    }
    for (_, bytes) in &pngs {
        ico.extend_from_slice(bytes);
    }
    std::fs::write(out_path, ico).map_err(|e| format!("write {} failed: {e}", out_path.display()))?;
    Ok(())
}

pub fn export_showcase(out_dir: &Path, lang: Lang) -> Result<(), String> {
    std::fs::create_dir_all(out_dir).map_err(|e| format!("create_dir_all failed: {e}"))?;
    let _gdip = Gdiplus::startup().ok_or("GDI+ startup failed")?;
    let fonts = Fonts::for_lang(lang);
    let cards = sample_cards(lang);
    let t = strings(lang);
    let scale = SCALE;

    // 1. 영어 기본 호출 시 개별 상태 2x Retina 투명 PNG도 함께 갱신한다.
    if lang == Lang::En {
        for (filename, island) in cards.iter().flat_map(|card| &card.states) {
            let bar = island.bar();
            let pad_x = 24.0;
            let pad_y = 22.0;
            let sw = bar.w + pad_x * 2.0;
            let sh = bar.h + pad_y * 2.0;
            let solo = Surface::new((sw * scale).round() as i32, (sh * scale).round() as i32)
                .ok_or("Could not allocate solo surface")?;
            {
                let canvas = solo.canvas(&fonts, scale).ok_or("solo canvas")?;
                canvas.translate(pad_x - bar.x, pad_y - bar.y);
                render::island(&canvas, island);
            }
            let dst = out_dir.join(filename);
            if !solo.save_png(&dst) {
                return Err(format!("Failed to save {}", dst.display()));
            }
        }
    }

    let board_w = BOARD_W;
    let board_h = BOARD_TOP + cards.chunks(2).map(row_height).sum::<f32>() + ROW_GAP + BOARD_BOTTOM;
    let board = Surface::new((board_w * scale) as i32, (board_h * scale) as i32)
        .ok_or("Could not allocate showcase board surface")?;
    {
        let c = board.canvas(&fonts, scale).ok_or("board canvas")?;
        c.clip_round_rect(0.0, 0.0, board_w, board_h, 24.0);
        c.fill_round_rect_vgradient(
            0.0,
            0.0,
            board_w,
            board_h,
            24.0,
            rgba(0x0E131F, 1.0),
            rgba(0x070A11, 1.0),
        );
        soft_glow(&c, 220.0, 140.0, 340.0, 0x0A84FF, 0.16);
        soft_glow(&c, 840.0, 560.0, 360.0, 0x22D3EE, 0.14);
        c.reset_clip();
        c.stroke_round_rect(1.0, 1.0, board_w - 2.0, board_h - 2.0, 23.0, 1.5, rgba(0xFFFFFF, 0.11));

        // 상단 헤더 바
        render::emblem(&c, 48.0, 44.0, 15.0, 1.0, 0.45);
        c.text("WinDrop", 74.0, 26.0, 180.0, 24.0, 18.0, true, rgba(0xFFFFFF, 0.97), Align::Left);
        c.text(t.showcase_subtitle, 74.0, 51.0, 680.0, 18.0, 11.5, false, rgba(0x9FB3C8, 0.88), Align::Left);

        // 우상단 정직한 샘플 배지 (언어별 텍스트 너비에 딱 맞게 자동 폭 계산)
        let text_w = c.text_width(t.showcase_badge, 10.5, true);
        let badge_w = (text_w + 38.0).clamp(132.0, 210.0);
        let badge_x = board_w - badge_w - 30.0;
        c.fill_round_rect(badge_x, 30.0, badge_w, 26.0, 13.0, rgba(0x30D158, 0.16));
        c.stroke_round_rect(badge_x, 30.0, badge_w, 26.0, 13.0, 1.0, rgba(0x30D158, 0.35));
        c.fill_circle(badge_x + 15.0, 43.0, 4.0, rgba(0x30D158, 1.0));
        c.text(
            t.showcase_badge,
            badge_x + 25.0,
            30.0,
            badge_w - 34.0,
            26.0,
            10.5,
            true,
            rgba(0x7EE787, 0.96),
            Align::Left,
        );

        let mut y = BOARD_TOP;
        for row in cards.chunks(2) {
            let h = row_height(row);
            for (col, card) in row.iter().enumerate() {
                let x = 28.0 + col as f32 * (CARD_W + 20.0);
                c.reset_transform(scale);
                c.fill_round_rect(x, y, CARD_W, h, 16.0, rgba(0xFFFFFF, 0.032));
                c.stroke_round_rect(x + 0.5, y + 0.5, CARD_W - 1.0, h - 1.0, 15.5, 1.0, rgba(0xFFFFFF, 0.09));
                c.text(card.caption, x + 18.0, y + 13.0, CARD_W - 36.0, 18.0, 11.0, true, rgba(0x9FB3C8, 0.90), Align::Left);
                let mut top = y + CARD_TOP + (h - card.height()) / 2.0;
                for (_, island) in &card.states {
                    let bar = island.bar();
                    c.reset_transform(scale);
                    c.translate(x + (CARD_W - bar.w) / 2.0 - bar.x, top - bar.y);
                    render::island(&c, island);
                    top += bar.h + STATE_GAP;
                }
            }
            y += h + ROW_GAP;
        }
        c.reset_transform(scale);
    }

    let locale_name = format!("showcase-{}.png", lang.code());
    let board_path = out_dir.join(locale_name);
    if !board.save_png(&board_path) {
        return Err(format!("Failed to save {}", board_path.display()));
    }
    if lang == Lang::En {
        let default_path = out_dir.join("showcase.png");
        std::fs::copy(&board_path, &default_path).map_err(|e| format!("copy {} failed: {e}", default_path.display()))?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    #[track_caller]
    fn png_size(png: &[u8]) -> (u32, u32) {
        assert!(png.starts_with(b"\x89PNG\r\n\x1a\n\x00\x00\x00\rIHDR"));
        assert!(png.ends_with(b"IEND\xaeB\x60\x82"));
        (u32::from_be_bytes(png[16..20].try_into().unwrap()), u32::from_be_bytes(png[20..24].try_into().unwrap()))
    }

    #[test]
    fn concurrent_icon_exports_contain_all_five_png_sizes() {
        let dir = tempfile::tempdir().unwrap();
        let paths = [dir.path().join("one.ico"), dir.path().join("two.ico")];
        std::thread::scope(|scope| {
            for path in &paths {
                scope.spawn(move || export_app_icon(path).unwrap());
            }
        });
        let sizes = [256u32, 64, 48, 32, 16];
        for path in paths {
            let ico = std::fs::read(path).unwrap();
            assert_eq!(&ico[..6], &[0, 0, 1, 0, 5, 0]);
            let mut offset = 6 + 16 * sizes.len();
            for (entry, size) in ico[6..offset].as_chunks::<16>().0.iter().zip(sizes) {
                let dim = if size == 256 { 0 } else { size as u8 };
                assert_eq!(&entry[..8], &[dim, dim, 0, 0, 1, 0, 32, 0]);
                let length = u32::from_le_bytes(entry[8..12].try_into().unwrap()) as usize;
                assert_eq!(u32::from_le_bytes(entry[12..16].try_into().unwrap()) as usize, offset);
                assert_eq!(png_size(&ico[offset..offset + length]), (size, size));
                offset += length;
            }
            assert_eq!(offset, ico.len());
        }
    }

    #[test]
    fn showcase_covers_each_card_and_its_controls_fit() {
        let cards = sample_cards(Lang::En);
        let mut kinds = HashSet::new();
        let mut filenames = HashSet::new();
        for row in cards.chunks(2) {
            let h = row_height(row);
            for card in row {
                let mut y = CARD_TOP + (h - card.height()) / 2.0;
                for (filename, island) in &card.states {
                    assert!(filenames.insert(filename), "{filename}");
                    let kind = match &island.view {
                        View::Idle if island.drag_hover => "drag hover",
                        View::Idle => "idle",
                        View::Awake => "awake",
                        View::Ask { .. } => "ask",
                        View::Uploading { .. } => "uploading",
                        View::Completed { .. } => "completed",
                        View::ItemCompleted { is_url: true, .. } => "url",
                        View::ItemCompleted { is_url: false, .. } => "text",
                        View::SendPick { .. } => "send pick",
                        View::Sending { waiting_accept: true, .. } => "waiting",
                        View::Sending { waiting_accept: false, .. } => "sending",
                        View::SendCompleted { .. } => "sent",
                        View::DongleSettings { .. } => "settings",
                        View::Error { .. } => "error",
                    };
                    kinds.insert(kind);
                    let bar = island.bar();
                    assert!(bar.w + 16.0 <= CARD_W && y + bar.h + CARD_BOTTOM <= h, "{filename}");
                    for (button, r) in island.buttons() {
                        assert!(r.x >= bar.x && r.y >= bar.y && r.right() <= bar.right()
                            && r.bottom() <= bar.bottom(), "{filename} {button:?}: {r:?}");
                    }
                    y += bar.h + STATE_GAP;
                }
            }
        }
        assert_eq!(kinds.len(), 14, "missing sample: {kinds:?}");
    }

    #[test]
    fn offscreen_export_writes_complete_pngs_for_all_languages() {
        let dir = tempfile::tempdir().unwrap();
        let out = dir.path();
        let file_size = |path: &Path| png_size(&std::fs::read(path).unwrap());
        export_all_locales(out).unwrap();
        for lang in [Lang::En, Lang::Ko, Lang::Ja, Lang::Zh] {
            let cards = sample_cards(lang);
            let h = BOARD_TOP + cards.chunks(2).map(row_height).sum::<f32>() + ROW_GAP + BOARD_BOTTOM;
            assert_eq!(file_size(&out.join(format!("showcase-{}.png", lang.code()))),
                ((BOARD_W * SCALE) as u32, (h * SCALE) as u32));
            if lang == Lang::En {
                for (file, state) in cards.iter().flat_map(|card| &card.states) {
                    let bar = state.bar();
                    assert_eq!(file_size(&out.join(file)), (((bar.w + 48.0) * SCALE) as u32, ((bar.h + 44.0) * SCALE) as u32));
                }
            }
        }
        assert_eq!(std::fs::read(out.join("showcase.png")).unwrap(), std::fs::read(out.join("showcase-en.png")).unwrap());
    }
}
