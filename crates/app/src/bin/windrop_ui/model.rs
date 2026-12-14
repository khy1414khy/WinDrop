//! Dynamic Island 상태 머신, 레이아웃, 애니메이션. 플랫폼 독립이라 단위 테스트한다.

#![cfg_attr(not(windows), allow(dead_code))]

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use windrop::pipeline::{AskInfo, PeerInfo, PipelineEvent, SendError};
use airdrop_stack::ReceiverEvent;
use win_ui::sound::SoundKind;

use crate::dongle::{DongleEntry, DriverMode, RowAction};
use crate::strings::{Lang, Strings, relocalize, strings};

/// 레이어드 창 캔버스 크기(논리 px). 가장 큰 상태(Ask / SendPick / DongleSettings)와 그림자 여백을 담는다.
pub const CANVAS_W: f32 = 456.0;
pub const CANVAS_H: f32 = 358.0;
pub const PEER_ROWS: usize = 3;
pub const DONGLE_ROWS: usize = 3;
pub const DONGLE_ROW_H: f32 = 62.0;
pub const DONGLE_NOTICE_H: f32 = 40.0;

pub fn dongle_action_rect(p: &Rect, row_y: f32) -> Rect {
    Rect { x: p.right() - 138.0, y: row_y + 13.0, w: 114.0, h: 28.0 }
}
/// A supported WinUSB binding can be repaired even when Windows has no vendor driver to restore.
pub fn dongle_actions(p: &Rect, row_y: f32, d: &DongleEntry) -> impl Iterator<Item = (RowAction, Rect)> {
    let mut main = dongle_action_rect(p, row_y);
    let repair = if d.driver_mode == DriverMode::WinUsb && d.is_supported() {
        main.h = 22.0;
        main.y = row_y + 4.0;
        Some((RowAction::SetUpWinUsb, Rect { y: main.y + 26.0, ..main }))
    } else { None };
    d.row_action().map(|action| (action, main)).into_iter().chain(repair)
}

/// 캔버스 안에서 상단 바 위쪽 여백. 화면 기준 상단 바 top = `SCREEN_TOP`.
pub const BAR_TOP: f32 = 6.0;
pub const SCREEN_TOP: f32 = 14.0;

const COMPLETED_HOLD: Duration = Duration::from_secs(7);
const ERROR_HOLD: Duration = Duration::from_secs(5);
const AWAKE_HOLD: Duration = Duration::from_secs(45);
/// 최근 발견된 송신 대상 기기 캐시 유지 시간 (iPhone '10분간 모든 사람'과 동일).
const PEER_CACHE_TTL: Duration = Duration::from_secs(600);
const PEER_STALE_AFTER: Duration = Duration::from_secs(150);
/// BLE 감지 직후 들어온 `Awake`만 "iPhone 감지됨"으로 표시한다.
const BLE_AWAKE_WINDOW: Duration = Duration::from_secs(10);

/// 오프라인 사유 (UI가 현재 언어로 표시한다).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OfflineKind {
    NoDongle,
    DriverSwitchPending,
    Reconnecting,
    AutoReset,
    Unstable(Option<String>),
    PipelineStartFailed,
}

/// 파이프라인(하드웨어) 연결 상태.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Link {
    Starting,
    Ready,
    Offline(OfflineKind),
    Stopped(String),
}

/// 오류 카드 제목 분류.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ErrorKind {
    Receive,
    Send,
    Engine,
    Timeout,
}

#[derive(Debug, Clone, PartialEq)]
pub enum View {
    Idle,
    Awake,
    Ask { title: String, summary: String },
    Uploading { bytes: u64, kbps: f64, total: Option<u64> },
    Completed { count: usize, first: String, bytes: u64, elapsed: Duration },
    /// URL 링크 또는 일반 텍스트 AirDrop 수신 완료.
    ItemCompleted { is_url: bool, value: String, count: usize, copied: bool },
    /// 역방향 송신: 보낼 파일이 선택되어 주변 iPhone을 찾고 기기를 고르는 상태.
    SendPick { files: Vec<PathBuf>, peers: Vec<PeerInfo> },
    /// 역방향 송신 진행 중 (수락 대기 또는 전송).
    Sending { peer_name: String, waiting_accept: bool, bytes: u64, kbps: f64, total: Option<u64> },
    /// 역방향 송신 완료.
    SendCompleted { peer_name: String, count: usize, bytes: u64, elapsed: Duration },
    /// Wi-Fi 동글 설정 및 드라이버 전환(WinDrop 셋팅 / 기존 Wi-Fi 복귀).
    DongleSettings {
        dongles: Vec<DongleEntry>,
        scanning: bool,
        busy: bool,
        notice: Option<String>,
        ble_wakeup: bool,
    },
    Error { kind: ErrorKind, msg: String },
}

impl View {
    pub fn transfer_active(&self) -> bool {
        matches!(self, View::Ask { .. } | View::Uploading { .. } | View::Sending { .. })
    }

    /// 상태별 목표 상단 바/팝업 크기(논리 px).
    pub fn size(&self) -> (f32, f32) {
        match self {
            View::Idle => (260.0, 48.0),
            View::Awake => (304.0, 54.0),
            View::Ask { .. } => (380.0, 152.0),
            View::Uploading { .. } => (348.0, 72.0),
            View::Completed { .. } | View::SendCompleted { .. } => (372.0, 90.0),
            View::ItemCompleted { .. } => (372.0, 78.0),
            View::SendPick { peers, .. } => {
                let rows = peers.len().clamp(1, PEER_ROWS) as f32;
                (380.0, 72.0 + rows * 46.0)
            }
            View::Sending { .. } => (356.0, 72.0),
            View::DongleSettings { dongles, notice, .. } => {
                let rows = dongles.len().clamp(1, DONGLE_ROWS) as f32;
                let notice_h = if notice.is_some() { DONGLE_NOTICE_H } else { 0.0 };
                (424.0, 62.0 + notice_h + rows * DONGLE_ROW_H + 48.0)
            }
            View::Error { .. } => (344.0, 68.0),
        }
    }

    fn same_kind(&self, other: &View) -> bool {
        std::mem::discriminant(self) == std::mem::discriminant(other)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Button {
    Decline,
    Accept,
    OpenFolder,
    OpenUrl,
    CancelUpload,
    CancelSend,
    SendPeer(usize),
    PeerNextPage,
    DongleRefresh,
    DongleClose,
    DongleAction(usize, RowAction),
    DongleNextPage,
    DongleReconnect,
    DongleToggleBle,
    OpenSendPicker,
    Dismiss,
    Hide,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Rect {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

impl Rect {
    pub fn island_radius(&self) -> f32 {
        (self.h / 2.0).min(30.0)
    }

    pub fn contains_island(&self, x: f32, y: f32) -> bool {
        if !self.contains(x, y) {
            return false;
        }
        let r = self.island_radius().min(self.w / 2.0);
        let dx = r - (x - self.x).min(self.right() - x);
        let dy = r - (y - self.y).min(self.bottom() - y);
        dx.max(0.0).powi(2) + dy.max(0.0).powi(2) <= r * r
    }

    pub fn contains(&self, x: f32, y: f32) -> bool {
        x >= self.x && x < self.x + self.w && y >= self.y && y < self.y + self.h
    }

    pub fn right(&self) -> f32 {
        self.x + self.w
    }

    pub fn bottom(&self) -> f32 {
        self.y + self.h
    }
}

/// 상태 전이가 창 쪽에 요청하는 부수 효과.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Effect {
    Sound(SoundKind),
    /// 트레이에 숨겨져 있으면 창을 다시 보인다.
    Reveal,
}

/// 지수 보간되는 애니메이션 값.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Anim {
    pub w: f32,
    pub h: f32,
    /// 진행 링 각도(0..=360).
    pub sweep: f32,
    /// 총량을 모를 때 링 회전 각도.
    pub spin: f32,
    /// 맥동 위상(초 단위로 증가).
    pub pulse: f32,
    /// 체크마크 그리기 진행(0..=1).
    pub check: f32,
    /// 상태 전환 후 내용 페이드인(0..=1).
    pub content: f32,
}

/// `cur`를 `target` 쪽으로 `rate`(1/s) 속도로 지수 접근시킨다.
pub fn approach(cur: f32, target: f32, rate: f32, dt: f32) -> f32 {
    let next = cur + (target - cur) * (1.0 - (-rate * dt).exp());
    if (next - target).abs() < 0.01 { target } else { next }
}

pub struct Island {
    pub view: View,
    pub link: Link,
    pub lang: Lang,
    pub name: String,
    pub channel: u8,
    /// 동글 검색에서 링크 속도를 보고한 동글이 정확히 하나일 때의 USB 협상 속도 (트레이 링크 요약용).
    pub usb_link: Option<nusb::Speed>,
    /// 트레이의 `고속 Block Ack (베타)` 설정 (트레이 링크 요약용).
    pub hw_ba_beta: bool,
    /// 캔버스 좌표계의 마우스 위치(창 밖이면 `None`).
    pub mouse: Option<(f32, f32)>,
    /// 외부에서 파일을 끌어와 상단 바 위에 올려놓은 상태(드롭존 하이라이트).
    pub drag_hover: bool,
    pub pressed: Option<Button>,
    pub dongle_page: usize,
    pub peer_page: usize,
    pub anim: Anim,
    entered: Instant,
    /// Completed/Error에서 마우스가 올라가 있지 않은 동안 누적된 시간.
    held: Duration,
    awake_until: Option<Instant>,
    ble_seen: Option<Instant>,
    cancelling_send: bool,
    items_deadline: Option<Instant>,
    /// 최근 발견된 주변 AirDrop 기기 캐시 (다시 보낼 때 대기 없이 0초 표시).
    known_peers: Vec<(PeerInfo, Instant)>,
}

impl Island {
    #[cfg(test)]
    pub fn new(name: impl Into<String>, now: Instant) -> Self {
        Self::with_lang(name, Lang::Ko, now)
    }

    pub fn with_lang(name: impl Into<String>, lang: Lang, now: Instant) -> Self {
        let (w, h) = View::Idle.size();
        Self {
            view: View::Idle,
            link: Link::Starting,
            lang,
            name: name.into(),
            channel: awdl_core::AWDL_CHANNEL,
            usb_link: None,
            hw_ba_beta: false,
            mouse: None,
            drag_hover: false,
            pressed: None,
            dongle_page: 0,
            peer_page: 0,
            anim: Anim { w: w * 0.6, h: h * 0.8, sweep: 0.0, spin: 0.0, pulse: 0.0, check: 0.0, content: 0.0 },
            entered: now,
            held: Duration::ZERO,
            awake_until: None,
            ble_seen: None,
            cancelling_send: false,
            items_deadline: None,
            known_peers: Vec::new(),
        }
    }

    pub fn strings(&self) -> &'static Strings {
        strings(self.lang)
    }

    /// 실행 중 표시 언어를 바꾼다. 대부분의 문구는 그릴 때 표에서 읽으므로 `lang`만 바꾸면 되고,
    /// 뷰에 이미 담아 둔 문구(수신 요청 요약, 동글 알림, 오류)만 새 언어로 옮긴다.
    /// `ask`는 화면에 떠 있는 수신 요청의 원본 정보다. 값이 끼어든 문구와 엔진 오류 원문은 그대로 남는다.
    pub fn set_lang(&mut self, lang: Lang, ask: Option<&AskInfo>) {
        self.lang = lang;
        match &mut self.view {
            View::Ask { summary, .. } => {
                if let Some(info) = ask {
                    *summary = ask_files_for(info, strings(lang));
                }
            }
            View::DongleSettings { notice: Some(text), .. } | View::Error { msg: text, .. } => {
                if let Some(new) = relocalize(text, lang) {
                    *text = new.to_owned();
                }
            }
            _ => {}
        }
    }

    pub fn awaiting_transfer_result(&self) -> bool {
        self.cancelling_send || self.items_deadline.is_some()
    }

    /// 현재 애니메이션 크기의 상단 바/팝업 영역 (캔버스 상단 중앙 정렬).
    pub fn bar(&self) -> Rect {
        Rect { x: ((CANVAS_W - self.anim.w) / 2.0).round(), y: BAR_TOP, w: self.anim.w, h: self.anim.h }
    }

    /// 카드가 펼쳐질 때 내용과 버튼은 최종 위치에 두고 현재 바의 경계로 자른다.
    pub fn content_rect(&self) -> Rect {
        let (w, h) = self.view.size();
        Rect { x: ((CANVAS_W - w) / 2.0).round(), y: BAR_TOP, w, h }
    }

    pub fn hovered(&self) -> bool {
        self.mouse.is_some_and(|(x, y)| self.bar().contains_island(x, y))
    }

    /// 현재 상태에서 클릭 가능한 버튼들. 렌더링과 히트 테스트가 공유한다.
    pub fn buttons(&self) -> Vec<(Button, Rect)> {
        let p = self.content_rect();
        match &self.view {
            View::Idle | View::Awake if self.hovered() && !self.drag_hover => {
                vec![
                    (Button::Hide, Rect { x: p.right() - 36.0, y: p.y + (p.h - 24.0) / 2.0, w: 24.0, h: 24.0 }),
                    (Button::OpenSendPicker, Rect { x: p.x, y: p.y, w: (p.w - 40.0).max(0.0), h: p.h }),
                ]
            }
            View::Ask { .. } => {
                let (pad, gap, bh) = (16.0, 10.0, 40.0);
                let bw = (p.w - pad * 2.0 - gap) / 2.0;
                let y = p.bottom() - pad - bh;
                vec![
                    (Button::Decline, Rect { x: p.x + pad, y, w: bw, h: bh }),
                    (Button::Accept, Rect { x: p.x + pad + bw + gap, y, w: bw, h: bh }),
                ]
            }
            View::Uploading { .. } => {
                let r = 19.0;
                vec![(Button::CancelUpload, Rect { x: p.x + 17.0, y: p.y + p.h / 2.0 - r, w: r * 2.0, h: r * 2.0 })]
            }
            View::Completed { .. } => {
                let (bw, bh) = (88.0, 32.0);
                let r = 20.0;
                vec![
                    (Button::OpenFolder, Rect { x: p.right() - 18.0 - bw, y: p.y + (p.h - bh) / 2.0, w: bw, h: bh }),
                    (Button::Dismiss, Rect { x: p.x + 19.0, y: p.y + p.h / 2.0 - r, w: r * 2.0, h: r * 2.0 }),
                ]
            }
            View::ItemCompleted { is_url, .. } => {
                let r = 20.0;
                let mut out = vec![(Button::Dismiss, Rect { x: p.x + 19.0, y: p.y + p.h / 2.0 - r, w: r * 2.0, h: r * 2.0 })];
                if *is_url {
                    let (bw, bh) = (84.0, 32.0);
                    out.push((Button::OpenUrl, Rect { x: p.right() - 18.0 - bw, y: p.y + (p.h - bh) / 2.0, w: bw, h: bh }));
                }
                out
            }
            View::SendPick { peers, .. } => {
                let mut out = vec![(
                    Button::CancelSend,
                    Rect { x: p.right() - 80.0, y: p.y + 14.0, w: 64.0, h: 26.0 },
                )];
                let row_y0 = p.y + 60.0;
                if peers.len() > PEER_ROWS {
                    out.push((Button::PeerNextPage, Rect { x: p.right() - 146.0, y: p.y + 14.0, w: 60.0, h: 26.0 }));
                }
                let first = self.peer_page * PEER_ROWS;
                for (row, i) in (first..peers.len()).take(PEER_ROWS).enumerate() {
                    out.push((
                        Button::SendPeer(i),
                        Rect { x: p.x + 16.0, y: row_y0 + row as f32 * 46.0, w: p.w - 32.0, h: 38.0 },
                    ));
                }
                out
            }
            View::Sending { .. } => {
                let r = 19.0;
                vec![(Button::CancelSend, Rect { x: p.x + 17.0, y: p.y + p.h / 2.0 - r, w: r * 2.0, h: r * 2.0 })]
            }
            View::SendCompleted { .. } => {
                let r = 20.0;
                vec![(Button::Dismiss, Rect { x: p.x + 19.0, y: p.y + p.h / 2.0 - r, w: r * 2.0, h: r * 2.0 })]
            }
            View::DongleSettings { dongles, busy, notice, .. } => {
                let mut out = vec![(
                    Button::DongleClose,
                    Rect { x: p.right() - 38.0, y: p.y + 14.0, w: 24.0, h: 24.0 },
                )];
                if !*busy {
                    out.push((
                        Button::DongleRefresh,
                        Rect { x: p.right() - 110.0, y: p.y + 14.0, w: 64.0, h: 24.0 },
                    ));
                }
                let notice_h = if notice.is_some() { DONGLE_NOTICE_H } else { 0.0 };
                let row_y0 = p.y + 58.0 + notice_h;
                if *busy { return out; }
                let first = self.dongle_page * DONGLE_ROWS;
                for (row, d) in dongles.iter().skip(first).take(DONGLE_ROWS).enumerate() {
                    let y = row_y0 + row as f32 * DONGLE_ROW_H;
                    out.extend(dongle_actions(&p, y, d).map(|(action, rect)| (Button::DongleAction(first + row, action), rect)));
                }
                let by = p.bottom() - 40.0;
                let pager_w = if dongles.len() > DONGLE_ROWS { 60.0 } else { 0.0 };
                let bw = (p.w - 42.0 - pager_w) / 2.0;
                out.push((Button::DongleReconnect, Rect { x: p.x + 16.0, y: by, w: bw, h: 28.0 }));
                if pager_w > 0.0 {
                    out.push((Button::DongleNextPage, Rect { x: p.x + 26.0 + bw, y: by, w: pager_w - 10.0, h: 28.0 }));
                }
                out.push((Button::DongleToggleBle, Rect { x: p.x + 26.0 + bw + pager_w, y: by, w: bw, h: 28.0 }));
                out
            }
            View::Error { .. } => {
                let r = 18.0;
                vec![(Button::Dismiss, Rect { x: p.x + 17.0, y: p.y + p.h / 2.0 - r, w: r * 2.0, h: r * 2.0 })]
            }
            _ => Vec::new(),
        }
    }

    pub fn hit(&self, x: f32, y: f32) -> Option<Button> {
        if self.anim.content <= 0.0 || !self.bar().contains_island(x, y) {
            return None;
        }
        self.buttons().into_iter().find(|(_, r)| r.contains(x, y)).map(|(b, _)| b)
    }

    pub fn next_peer_page(&mut self) {
        if let View::SendPick { peers, .. } = &self.view {
            self.peer_page = (self.peer_page + 1) % peers.len().div_ceil(PEER_ROWS).max(1);
            self.pressed = None;
        }
    }

    pub fn hovered_button(&self) -> Option<Button> {
        self.mouse.and_then(|(x, y)| self.hit(x, y))
    }

    /// Idle 상태 문구의 상태 부분.
    pub fn status_label(&self) -> &'static str {
        let t = self.strings();
        match &self.link {
            Link::Starting => t.status_starting,
            Link::Ready => t.status_ready,
            Link::Offline(OfflineKind::Unstable(_)) => t.offline_unstable,
            Link::Offline(OfflineKind::Reconnecting) => t.offline_reconnecting,
            Link::Offline(_) => t.status_offline,
            Link::Stopped(_) => t.status_stopped,
        }
    }

    /// 현재 언어에 맞춘 오프라인/중지 상세 문구.
    pub fn offline_detail(&self) -> Option<String> {
        let t = self.strings();
        match &self.link {
            Link::Offline(OfflineKind::NoDongle) => Some(t.status_offline.into()),
            Link::Offline(OfflineKind::DriverSwitchPending) => Some(t.offline_driver_switch.into()),
            Link::Offline(OfflineKind::Reconnecting) => Some(t.offline_reconnecting.into()),
            Link::Offline(OfflineKind::AutoReset) => Some(t.offline_auto_reset.into()),
            Link::Offline(OfflineKind::Unstable(last_error)) => Some(match last_error {
                Some(error) => format!("{} · {}", t.offline_unstable, short_error_for(error, t)),
                None => t.offline_unstable.into(),
            }),
            Link::Offline(OfflineKind::PipelineStartFailed) => Some(t.offline_pipeline_failed.into()),
            Link::Stopped(e) => Some(e.clone()),
            _ => None,
        }
    }

    fn ba_setting(&self) -> &'static str {
        if self.hw_ba_beta { "HW BA β on" } else { "HW BA β off" }
    }

    /// 활성 링크 요약 (예: `ch149 5GHz · USB3 · HW BA β on`). 링크가 준비된 동안에만 있다.
    pub fn link_summary(&self) -> Option<String> {
        if !matches!(self.link, Link::Ready) {
            return None;
        }
        let band = if self.channel > 14 { "5GHz" } else { "2.4GHz" };
        let usb = match self.usb_link {
            Some(nusb::Speed::Low) => " · USB1.0",
            Some(nusb::Speed::Full) => " · USB1.1",
            Some(nusb::Speed::High) => " · USB2",
            Some(nusb::Speed::Super) => " · USB3",
            Some(nusb::Speed::SuperPlus) => " · USB3.1+",
            _ => "",
        };
        let ba = self.ba_setting();
        Some(format!("ch{} {band}{usb} · {ba}", self.channel))
    }

    /// 트레이 툴팁 (최대 127자).
    pub fn tooltip(&self) -> String {
        let detail = match &self.link {
            Link::Ready => self.link_summary().map(|s| format!("\n{s}")).unwrap_or_default(),
            Link::Offline(OfflineKind::NoDongle | OfflineKind::Reconnecting) => String::new(),
            Link::Offline(OfflineKind::Unstable(_)) => format!("\n{}", self.strings().notice_unstable),
            Link::Offline(_) | Link::Stopped(_) => self
                .offline_detail()
                .map(|d| format!("\n{d}"))
                .unwrap_or_default(),
            _ => String::new(),
        };
        let status = self.status_label();
        let text = if matches!(self.link, Link::Ready) {
            format!("WinDrop · {status}{detail}\n{}", self.name)
        } else {
            format!("WinDrop · {status} · {}{detail}\n{}", self.ba_setting(), self.name)
        };
        text.chars().take(127).collect()
    }

    pub fn set_view(&mut self, view: View, now: Instant) -> Vec<Effect> {
        let effects = match &view {
            View::Ask { .. } => vec![Effect::Reveal, Effect::Sound(SoundKind::Incoming)],
            View::SendPick { .. } | View::DongleSettings { .. } => vec![Effect::Reveal],
            View::Completed { .. } | View::ItemCompleted { .. } | View::SendCompleted { .. } => {
                vec![Effect::Sound(SoundKind::Complete)]
            }
            View::Error { .. } => vec![Effect::Sound(SoundKind::Error)],
            _ => Vec::new(),
        };
        if !view.same_kind(&self.view) {
            self.anim.content = 0.0;
        }
        self.pressed = None;
        if matches!(view, View::Completed { .. } | View::ItemCompleted { .. } | View::SendCompleted { .. }) {
            self.anim.check = 0.0;
        }
        if matches!(view, View::Uploading { .. } | View::Sending { .. })
            && !matches!(self.view, View::Uploading { .. } | View::Sending { .. })
        {
            self.anim.sweep = 0.0;
        }
        self.view = view;
        self.entered = now;
        self.held = Duration::ZERO;
        effects
    }

    fn wake(&mut self, now: Instant) -> Vec<Effect> {
        if !matches!(self.view, View::Idle | View::Awake) {
            return Vec::new();
        }
        self.awake_until = Some(now + AWAKE_HOLD);
        if self.view == View::Idle { self.set_view(View::Awake, now) } else { Vec::new() }
    }

    /// 수신된 URL·텍스트 항목을 클립보드 복사 결과(`copied`)에 맞춰 표시한다.
    pub fn on_items_accepted(&mut self, items: &[String], copied: bool, now: Instant) -> Vec<Effect> {
        self.items_deadline = None;
        let trimmed: Vec<&str> = items.iter().map(|s| s.trim()).filter(|s| !s.is_empty()).collect();
        if trimmed.is_empty() {
            return Vec::new();
        }
        let is_url = win_ui::autostart::is_safe_http_url(trimmed[0]);
        if !copied && !is_url {
            let msg = self.strings().err_clipboard_failed.to_owned();
            return self.set_view(View::Error { kind: ErrorKind::Receive, msg }, now);
        }
        let value = if is_url { trimmed[0].to_owned() } else { trimmed.join("\n") };
        self.set_view(View::ItemCompleted { is_url, value, count: trimmed.len(), copied }, now)
    }

    pub fn on_event(&mut self, event: &PipelineEvent, now: Instant) -> Vec<Effect> {
        match event {
            PipelineEvent::BleWakeup(_) => {
                self.ble_seen = Some(now);
                self.wake(now)
            }
            PipelineEvent::Awake if self.ble_seen.is_some_and(|t| now.duration_since(t) < BLE_AWAKE_WINDOW) => {
                self.wake(now)
            }
            PipelineEvent::MasterSynced(_) => self.wake(now),
            PipelineEvent::ChannelChanged(ch) => {
                self.channel = *ch;
                Vec::new()
            }
            PipelineEvent::Asleep => {
                self.awake_until = None;
                if self.view == View::Awake { self.set_view(View::Idle, now) } else { Vec::new() }
            }
            PipelineEvent::Receiver(ReceiverEvent::UploadProgress { received_bytes, total_bytes, kbps }) => {
                if let View::Uploading { bytes, kbps: rate, total } = &mut self.view {
                    *bytes = *received_bytes;
                    *rate = *kbps;
                    if total_bytes.is_some() {
                        *total = *total_bytes;
                    }
                }
                Vec::new()
            }
            PipelineEvent::Receiver(ReceiverEvent::UploadCompleted(summary, elapsed)) => {
                let names = if summary.files.is_empty() { &summary.dirs } else { &summary.files };
                let first = names.first().map(|p| display_name(p)).unwrap_or_default();
                self.set_view(View::Completed { count: names.len(), first, bytes: summary.total_bytes, elapsed: *elapsed }, now)
            }
            PipelineEvent::Receiver(ReceiverEvent::ItemsAccepted(items)) => {
                self.on_items_accepted(items, true, now)
            }
            PipelineEvent::Receiver(ReceiverEvent::UploadFailed(e)) if matches!(self.view, View::Uploading { .. }) => {
                let msg = short_error_for(e, self.strings());
                self.set_view(View::Error { kind: ErrorKind::Receive, msg }, now)
            }
            PipelineEvent::Receiver(ReceiverEvent::AskTimedOut(_)) if matches!(self.view, View::Ask { .. }) => {
                self.ask_expired(now)
            }
            PipelineEvent::PeerDiscovered(peer) => {
                const MAX_KNOWN_PEERS: usize = 64;
                // IP 기준으로 캐시를 갱신해 iPhone mDNS ID가 바뀌어도 중복 없이 즉시 표시한다.
                if let Some((cached, seen)) = self.known_peers.iter_mut().find(|(p, _)| p.ip == peer.ip) {
                    *cached = peer.clone();
                    *seen = now;
                } else {
                    if self.known_peers.len() >= MAX_KNOWN_PEERS
                        && let Some((oldest_idx, _)) =
                            self.known_peers.iter().enumerate().min_by_key(|(_, (_, seen))| *seen)
                    {
                        self.known_peers.swap_remove(oldest_idx);
                        self.prune_peer_rows();
                    }
                    self.known_peers.push((peer.clone(), now));
                }
                if let View::SendPick { peers, .. } = &mut self.view {
                    if let Some(existing) = peers.iter_mut().find(|p| p.ip == peer.ip) {
                        *existing = peer.clone();
                    } else if peers.len() < MAX_KNOWN_PEERS {
                        peers.push(peer.clone());
                    }
                }
                Vec::new()
            }
            PipelineEvent::PeerLost { id, ip } => {
                self.known_peers.retain(|(p, _)| !(p.ip == *ip && p.id.eq_ignore_ascii_case(id)));
                self.prune_peer_rows();
                Vec::new()
            }
            PipelineEvent::SendProgress(p) => {
                if let View::Sending { waiting_accept, bytes, kbps, total, .. } = &mut self.view {
                    *waiting_accept = false;
                    *bytes = p.sent_bytes;
                    *kbps = p.kbps;
                    *total = Some(p.total_bytes);
                }
                Vec::new()
            }
            PipelineEvent::SendCompleted { peer_name, file_count, bytes, elapsed }
                if self.cancelling_send || matches!(self.view, View::Sending { .. }) => {
                self.cancelling_send = false;
                self.set_view(View::SendCompleted { peer_name: peer_name.clone(), count: *file_count, bytes: *bytes, elapsed: *elapsed }, now)
            }
            PipelineEvent::SendFailed(e) => {
                if std::mem::take(&mut self.cancelling_send) {
                    return Vec::new();
                }
                if matches!(self.view, View::Sending { .. }) {
                    let t = self.strings();
                    let raw = match e {
                        SendError::Prepare(_) => t.err_send_prepare.to_owned(),
                        SendError::EngineStopped => t.err_engine_stopped.to_owned(),
                        SendError::ConnectFailed => t.err_send_connect.to_owned(),
                        SendError::ConnectTimeout => t.err_send_timeout.to_owned(),
                        SendError::TlsFailed => t.err_send_tls.to_owned(),
                        SendError::TlsTimeout => t.err_send_tls_timeout.to_owned(),
                        SendError::PeerIdentityChanged => t.err_send_identity_changed.to_owned(),
                        SendError::PeerDeclined => t.err_send_declined.to_owned(),
                        SendError::RejectedHttp(code) => t.fmt_send_rejected_http(*code),
                        SendError::Cancelled => t.err_send_cancelled.to_owned(),
                        SendError::Other(s) => s.clone(),
                    };
                    let msg = short_error_for(&raw, t);
                    self.set_view(View::Error { kind: ErrorKind::Send, msg }, now)
                } else {
                    Vec::new()
                }
            }
            PipelineEvent::EngineStopped(err) => {
                let t = self.strings();
                let msg = err
                    .as_deref()
                    .map(|e| short_error_for(e, t))
                    .unwrap_or_else(|| t.err_engine_stopped.into());
                self.link_down(Link::Stopped(msg), err.is_some(), now)
            }
            _ => Vec::new(),
        }
    }

    pub fn on_offline(&mut self, reason: OfflineKind, ble_wakeup: bool, now: Instant) -> Vec<Effect> {
        let unstable = matches!(reason, OfflineKind::Unstable(_));
        let mut effects = self.link_down(Link::Offline(reason), false, now);
        if unstable {
            let hint = self.strings().notice_unstable;
            match &mut self.view {
                View::DongleSettings { busy: false, notice, .. } => *notice = Some(hint.into()),
                View::DongleSettings { .. } => {}
                _ => effects.extend(self.open_dongle_settings(ble_wakeup, now)),
            }
        }
        effects
    }

    pub fn set_link(&mut self, link: Link) {
        let hint = self.strings().notice_unstable;
        if let View::DongleSettings { notice, .. } = &mut self.view
            && notice.as_deref() == Some(hint) {
            *notice = None;
        }
        self.link = link;
    }

    fn link_down(&mut self, link: Link, report_error: bool, now: Instant) -> Vec<Effect> {
        self.set_link(link);
        self.known_peers.clear();
        self.ble_seen = None;
        self.awake_until = None;
        self.channel = awdl_core::AWDL_CHANNEL;
        self.cancelling_send = false;
        let awaiting_items = self.items_deadline.take().is_some();
        match &mut self.view {
            View::SendPick { peers, .. } => {
                peers.clear();
                self.peer_page = 0;
                self.pressed = None;
                Vec::new()
            }
            View::DongleSettings { .. } => Vec::new(),
            view if report_error || awaiting_items || view.transfer_active() => {
                let msg = self.offline_detail().unwrap_or_else(|| self.strings().err_engine_stopped.into());
                self.set_view(View::Error { kind: ErrorKind::Engine, msg }, now)
            }
            View::Awake => self.set_view(View::Idle, now),
            _ => Vec::new(),
        }
    }

    /// 실제 Ask 요청 도착.
    pub fn on_ask(&mut self, info: &AskInfo, now: Instant) -> Vec<Effect> {
        let summary = ask_files_for(info, self.strings());
        self.set_view(View::Ask { title: ask_title(info), summary }, now)
    }

    /// 수락 응답이 전달됨: 첫 진행 이벤트 전까지 0 바이트로 표시한다.
    pub fn accepted(&mut self, now: Instant) -> Vec<Effect> {
        self.set_view(View::Uploading { bytes: 0, kbps: 0.0, total: None }, now)
    }

    /// 링크/텍스트 전용 Ask 수락: Upload가 이어지지 않으므로 0바이트 진행창을 띄우지 않는다.
    pub fn accepted_items(&mut self, now: Instant, deadline: Instant) -> Vec<Effect> {
        self.items_deadline = Some(deadline);
        self.set_view(View::Idle, now)
    }

    pub fn declined(&mut self, now: Instant) -> Vec<Effect> {
        self.set_view(View::Idle, now)
    }

    /// 수신 완료 배지(✓) 클릭 시 즉시 대기 상태로 복귀한다.
    pub fn dismiss(&mut self, now: Instant) -> Vec<Effect> {
        self.set_view(View::Idle, now)
    }

    /// 수신 중 취소(빨간 네모) 클릭 시 즉시 대기 상태로 복귀한다.
    pub fn cancel_upload(&mut self, now: Instant) -> Vec<Effect> {
        self.set_view(View::Idle, now)
    }

    /// 보낼 파일을 선택/드롭하여 주변 iPhone 탐색을 시작한다.
    /// 최근 10분 내 발견한 기기가 있으면 대기 화면 없이 즉시 카드로 띄운다.
    pub fn start_send_pick(&mut self, files: Vec<PathBuf>, now: Instant) -> Vec<Effect> {
        if files.is_empty() {
            return Vec::new();
        }
        self.drag_hover = false;
        self.expire_peers(now);
        self.peer_page = 0;
        let peers: Vec<PeerInfo> = self.known_peers.iter().map(|(p, _)| p.clone()).collect();
        self.set_view(View::SendPick { files, peers }, now)
    }

    pub fn peer_is_stale(&self, peer: &PeerInfo, now: Instant) -> bool {
        self.known_peers.iter().any(|(p, seen)| p.ip == peer.ip && now.duration_since(*seen) > PEER_STALE_AFTER)
    }

    fn expire_peers(&mut self, now: Instant) {
        let previous_count = self.known_peers.len();
        self.known_peers.retain(|(_, seen)| now.duration_since(*seen) < PEER_CACHE_TTL);
        if self.known_peers.len() != previous_count {
            self.prune_peer_rows();
        }
    }

    fn prune_peer_rows(&mut self) {
        let View::SendPick { peers, .. } = &mut self.view else { return };
        let pressed_peer = match self.pressed {
            Some(Button::SendPeer(i)) => peers.get(i).map(|p| (i, p.ip)),
            _ => None,
        };
        peers.retain(|p| self.known_peers.iter().any(|(cached, _)| cached.ip == p.ip));
        self.peer_page = self.peer_page.min(peers.len().saturating_sub(1) / PEER_ROWS);
        if let Some((i, ip)) = pressed_peer && peers.get(i).map(|p| p.ip) != Some(ip) {
            self.pressed = None;
        }
    }

    /// 역방향 송신 기기 선택 또는 전송을 취소하고 대기 상태로 돌아간다.
    pub fn cancel_send(&mut self, now: Instant) -> Vec<Effect> {
        self.drag_hover = false;
        self.cancelling_send |= matches!(self.view, View::Sending { .. });
        self.set_view(View::Idle, now)
    }

    /// Wi-Fi 동글 설정 카드를 연다.
    pub fn open_dongle_settings(&mut self, ble_wakeup: bool, now: Instant) -> Vec<Effect> {
        self.dongle_page = 0;
        self.drag_hover = false;
        self.set_view(
            View::DongleSettings {
                dongles: Vec::new(),
                scanning: true,
                busy: false,
                notice: matches!(self.link, Link::Offline(OfflineKind::Unstable(_)))
                    .then(|| self.strings().notice_unstable.into()),
                ble_wakeup,
            },
            now,
        )
    }

    pub fn update_dongles(&mut self, dongles: Vec<DongleEntry>, notice: Option<String>, busy: bool) {
        // 링크 속도를 보고한 동글이 하나뿐일 때만 활성 링크의 USB 속도로 기억한다 (여러 개면 모호하므로 비운다).
        let mut links = dongles.iter().filter_map(|d| d.usb_link);
        self.usb_link = match (links.next(), links.next()) {
            (Some(one), None) => Some(one),
            _ => None,
        };
        if let View::DongleSettings {
            dongles: cur,
            scanning,
            busy: cur_busy,
            notice: cur_notice,
            ..
        } = &mut self.view
        {
            if let Some(Button::DongleAction(i, _)) = self.pressed
                && cur.get(i) != dongles.get(i)
            { self.pressed = None; }
            self.dongle_page = self.dongle_page.min(dongles.len().saturating_sub(1) / DONGLE_ROWS);
            *cur = dongles;
            *scanning = false;
            *cur_busy = busy;
            if notice.is_some() {
                *cur_notice = notice;
            }
        }
    }

    pub fn set_dongle_notice(&mut self, notice: impl Into<String>, busy: bool) {
        if let View::DongleSettings { notice: cur_notice, busy: cur_busy, .. } = &mut self.view {
            *cur_notice = Some(notice.into());
            *cur_busy = busy;
        }
    }

    pub fn set_dongle_ble(&mut self, on: bool) {
        if let View::DongleSettings { ble_wakeup, .. } = &mut self.view {
            *ble_wakeup = on;
        }
    }

    pub fn close_dongle_settings(&mut self, now: Instant) -> Vec<Effect> {
        self.set_view(View::Idle, now)
    }

    /// 포커스된 아일랜드에서 Esc가 누를 버튼. 수락 결정과 진행 중인 수신/송신은 실수로
    /// 끊기지 않도록 `None`을 돌려준다.
    pub fn escape_button(&self) -> Option<Button> {
        match &self.view {
            View::Idle | View::Awake => Some(Button::Hide),
            View::Completed { .. } | View::ItemCompleted { .. } | View::SendCompleted { .. } | View::Error { .. } => {
                Some(Button::Dismiss)
            }
            View::SendPick { .. } => Some(Button::CancelSend),
            View::DongleSettings { .. } => Some(Button::DongleClose),
            View::Ask { .. } | View::Uploading { .. } | View::Sending { .. } => None,
        }
    }

    pub fn ask_expired(&mut self, now: Instant) -> Vec<Effect> {
        let msg = self.strings().ask_timeout_error.into();
        self.set_view(View::Error { kind: ErrorKind::Timeout, msg }, now)
    }

    /// 매 프레임 호출: 자동 접힘, 애니메이션 보간.
    pub fn tick(&mut self, now: Instant, dt: f32) -> Vec<Effect> {
        let mut effects = Vec::new();
        if matches!(self.view, View::SendPick { .. }) {
            self.expire_peers(now);
        }
        if self.items_deadline.is_some_and(|t| t <= now) {
            self.items_deadline = None;
        }
        let hold = match self.view {
            View::Completed { .. } | View::ItemCompleted { .. } | View::SendCompleted { .. } => Some(COMPLETED_HOLD),
            View::Error { .. } => Some(ERROR_HOLD),
            _ => None,
        };
        if let Some(hold) = hold {
            if !self.hovered() {
                self.held += Duration::from_secs_f32(dt).min(now.duration_since(self.entered));
            }
            if self.held >= hold {
                effects.extend(self.set_view(View::Idle, now));
            }
        }
        if self.view == View::Awake && self.awake_until.is_none_or(|t| now >= t) {
            effects.extend(self.set_view(View::Idle, now));
        }
        self.animate(now, dt);
        effects
    }

    fn animate(&mut self, now: Instant, dt: f32) {
        let (tw, th) = self.view.size();
        let a = &mut self.anim;
        a.w = approach(a.w, tw, 14.0, dt);
        a.h = approach(a.h, th, 14.0, dt);
        a.pulse += dt;
        let since = now.duration_since(self.entered).as_secs_f32();
        if since > 0.05 {
            a.content = approach(a.content, 1.0, 10.0, dt);
        }
        let sweep = match &self.view {
            View::Uploading { bytes, total: Some(total), .. } if *total > 0 => {
                360.0 * (*bytes as f32 / *total as f32).min(1.0)
            }
            View::Uploading { .. } | View::Sending { waiting_accept: true, .. } => 96.0,
            View::Sending { bytes, total: Some(total), .. } if *total > 0 => {
                360.0 * (*bytes as f32 / *total as f32).min(1.0)
            }
            View::Sending { .. } => 96.0,
            View::Completed { .. } | View::ItemCompleted { .. } | View::SendCompleted { .. } => 360.0,
            _ => 0.0,
        };
        a.sweep = approach(a.sweep, sweep, 9.0, dt);
        if matches!(self.view, View::Sending { waiting_accept: true, .. }
            | View::Uploading { total: None | Some(0), .. } | View::Sending { total: None | Some(0), .. }) {
            a.spin = (a.spin + 220.0 * dt) % 360.0;
        } else {
            // 전송 진행 중에는 회전 스피너 대신 항상 12시 방향(-90°)에서 시계 방향으로 채운다.
            a.spin = 0.0;
        }
        let is_done = matches!(
            self.view,
            View::Completed { .. } | View::ItemCompleted { .. } | View::SendCompleted { .. }
        );
        a.check = if is_done && since > 0.18 {
            approach(a.check, 1.0, 7.5, dt)
        } else if is_done {
            a.check
        } else {
            0.0
        };
    }
}

fn display_name(path: &Path) -> String {
    path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| path.display().to_string())
}

/// Ask 카드 제목: `"{sender} · iPhone"`. 이름에 이미 기기명이 있으면 이름만 쓴다.
/// 송신자가 보낸 문자열을 카드에 안전하게 표시한다. 양방향 서식 문자(RLO 등)는 지워
/// `photo\u{202E}gpj.exe`가 `photoexe.jpg`처럼 보이는 위장을 막고, 제어문자·줄바꿈은 공백 한 칸으로 접는다.
pub fn display_text(s: &str, max_chars: usize) -> String {
    let cleaned: String = s
        .chars()
        .filter(|&c| !win_ui::is_bidi_control(c))
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect();
    one_line_preview(&cleaned, max_chars)
}

const MAX_SENDER_CHARS: usize = 40;
const MAX_FILE_NAME_CHARS: usize = 80;

pub fn ask_title(info: &AskInfo) -> String {
    let name = info.sender_computer_name.as_deref().map(|n| display_text(n, MAX_SENDER_CHARS));
    match name.as_deref().filter(|n| !n.is_empty()) {
        Some(name) if ["iPhone", "iPad", "Mac"].iter().any(|k| name.contains(k)) => name.to_owned(),
        Some(name) => format!("{name} · iPhone"),
        None => "iPhone".into(),
    }
}

/// Ask 카드 파일/항목 요약(언어별): `"IMG_7872.HEIC"`, `"IMG_5366.HEIC and 33 more"`, `"Link · apple.com/..."`.
pub fn ask_files_for(info: &AskInfo, t: &Strings) -> String {
    match info.files.as_slice() {
        [] => match info.items.as_slice() {
            [] => t.ask_no_file_info.into(),
            [first, rest @ ..] => {
                let s = first.trim();
                let is_url = win_ui::autostart::is_safe_http_url(s);
                let display = if is_url {
                    if s.as_bytes().get(..8).is_some_and(|p| p.eq_ignore_ascii_case(b"https://")) {
                        &s[8..]
                    } else if s.as_bytes().get(..7).is_some_and(|p| p.eq_ignore_ascii_case(b"http://")) {
                        &s[7..]
                    } else {
                        s
                    }
                } else {
                    s
                };
                let preview = one_line_preview(display, 34);
                let prefix = if is_url { t.ask_link_prefix } else { t.ask_text_prefix };
                let head = format!("{prefix} · {preview}");
                t.fmt_more(&head, rest.len())
            }
        },
        [one] => display_text(&one.name, MAX_FILE_NAME_CHARS),
        [first, rest @ ..] => t.fmt_more(&display_text(&first.name, MAX_FILE_NAME_CHARS), rest.len()),
    }
}

#[cfg(test)]
pub fn ask_files(info: &AskInfo) -> String {
    ask_files_for(info, strings(Lang::Ko))
}

pub fn one_line_preview(s: &str, max_chars: usize) -> String {
    let mut out = String::new();
    let mut space = false;
    let mut remaining = max_chars;
    for ch in s.chars() {
        if ch.is_whitespace() {
            space = !out.is_empty();
            continue;
        }
        for next in space.then_some(' ').into_iter().chain([ch]) {
            if remaining == 0 {
                out.push('…');
                return out;
            }
            out.push(next);
            remaining -= 1;
        }
        space = false;
    }
    out
}

/// 한 줄로 줄인 오류 메시지.
pub fn short_error_for(e: &str, t: &Strings) -> String {
    let line = e.lines().next().unwrap_or("").trim();
    let line = if line.is_empty() { t.err_unknown } else { line };
    let mut out: String = line.chars().take(56).collect();
    if line.chars().count() > 56 {
        out.push('…');
    }
    out
}

#[cfg(test)]
pub fn short_error(e: &str) -> String {
    short_error_for(e, strings(Lang::Ko))
}

#[cfg(test)]
mod tests {
    use super::*;
    use airdrop_stack::{server::AskFile, cpio::ExtractSummary};

    #[test]
    fn tray_tooltip_shows_the_active_link_summary_only_while_ready() {
        let mut island = Island::new("PC", Instant::now());
        // 시작 중·오프라인에는 요약이 없다.
        assert_eq!(island.link_summary(), None);
        assert!(!island.tooltip().contains("ch"));
        island.set_link(Link::Ready);
        assert_eq!(island.link_summary().as_deref(), Some("ch6 2.4GHz · HW BA β off"));
        island.channel = 149;
        island.usb_link = Some(nusb::Speed::Super);
        island.hw_ba_beta = true;
        assert_eq!(island.link_summary().as_deref(), Some("ch149 5GHz · USB3 · HW BA β on"));
        let tip = island.tooltip();
        assert!(tip.starts_with("WinDrop · "), "{tip}");
        assert!(tip.ends_with("\nch149 5GHz · USB3 · HW BA β on\nPC"), "{tip}");
        island.usb_link = Some(nusb::Speed::High);
        assert_eq!(island.link_summary().as_deref(), Some("ch149 5GHz · USB2 · HW BA β on"));
        // 긴 이름이어도 트레이 한도(127자)를 넘지 않는다.
        island.name = "가".repeat(200);
        assert_eq!(island.tooltip().chars().count(), 127);
        island.set_link(Link::Offline(OfflineKind::NoDongle));
        assert_eq!(island.link_summary(), None);
        island.name = "📱".repeat(200);
        for on in [true, false] {
            island.hw_ba_beta = on;
            let tip: Vec<_> = island.tooltip().encode_utf16().take(127).collect();
            let label = if on { "HW BA β on" } else { "HW BA β off" };
            assert!(String::from_utf16_lossy(&tip).contains(label));
        }
    }

    fn info(name: Option<&str>, files: &[&str]) -> AskInfo {
        AskInfo {
            sender_computer_name: name.map(Into::into),
            files: files.iter().map(|f| AskFile { name: (*f).into(), ..Default::default() }).collect(),
            ..Default::default()
        }
    }

    #[test]
    fn live_language_switch_relocalizes_the_current_view() {
        let now = Instant::now();
        let (ko, en, ja, zh) = (strings(Lang::Ko), strings(Lang::En), strings(Lang::Ja), strings(Lang::Zh));
        let mut island = Island::with_lang("PC", Lang::Ko, now);
        assert_eq!(island.status_label(), ko.status_starting);

        // 수신 요청 카드: 원본 정보로 요약을 다시 만든다
        let ask = info(Some("민수"), &["a.heic", "b.heic", "c.heic"]);
        island.view = View::Ask { title: ask_title(&ask), summary: ask_files_for(&ask, ko) };
        island.set_lang(Lang::En, Some(&ask));
        assert_eq!((island.lang, island.strings().lang), (Lang::En, Lang::En));
        assert_eq!(island.status_label(), en.status_starting);
        assert!(matches!(&island.view, View::Ask { summary, .. } if summary == "a.heic and 2 more"));

        // 오류 카드와 동글 알림: 표에 있는 문구는 같은 항목으로 옮긴다
        island.view = View::Error { kind: ErrorKind::Send, msg: en.err_send_prepare.into() };
        island.set_lang(Lang::Ja, None);
        assert!(matches!(&island.view, View::Error { msg, .. } if msg == ja.err_send_prepare));
        let settings = |notice: String| View::DongleSettings {
            dongles: Vec::new(), scanning: false, busy: true, notice: Some(notice), ble_wakeup: true,
        };
        island.view = settings(ja.notice_installing.into());
        island.set_lang(Lang::Zh, None);
        assert_eq!(island.view, settings(zh.notice_installing.into()));

        // 값이 끼어든 문구는 그대로 두고, 같은 언어를 다시 골라도 바뀌지 않는다
        let custom = zh.fmt_driver_exit_error(99, false);
        island.view = settings(custom.clone());
        island.set_lang(Lang::Ko, None);
        assert_eq!(island.view, settings(custom));
        island.view = settings(ko.notice_refreshed.into());
        island.set_lang(Lang::Ko, None);
        assert_eq!(island.view, settings(ko.notice_refreshed.into()));
    }

    fn run(island: &mut Island, from: Instant, secs: f32) -> (Instant, Vec<Effect>) {
        let mut effects = Vec::new();
        let mut now = from;
        for _ in 0..(secs * 60.0) as usize {
            now += Duration::from_micros(16_667);
            effects.extend(island.tick(now, 1.0 / 60.0));
        }
        (now, effects)
    }

    #[test]
    fn ask_card_strips_bidi_spoofing_and_control_characters_from_sender_text() {
        assert_eq!(ask_files(&info(None, &["photo\u{202E}gpj.exe"])), "photogpj.exe");
        assert_eq!(ask_files(&info(None, &["a\nb\tc\u{7}.txt"])), "a b c .txt");
        assert_eq!(ask_title(&info(Some("\u{202E}enohPi\u{202C} 민수"), &[])), "enohPi 민수 · iPhone");
        assert_eq!(ask_title(&info(Some(" \u{200F}\n "), &[])), "iPhone");
        let long = "가".repeat(200);
        let title = ask_title(&info(Some(&long), &[]));
        assert!(title.chars().count() <= MAX_SENDER_CHARS + 1 + " · iPhone".chars().count(), "{title}");
        assert!(ask_files(&info(None, &[&long])).ends_with('…'));
    }

    #[test]
    fn escape_never_decides_an_ask_or_cancels_an_active_transfer() {
        let now = Instant::now();
        let mut island = Island::new("PC", now);
        assert_eq!(island.escape_button(), Some(Button::Hide));
        island.set_view(View::Ask { title: String::new(), summary: String::new() }, now);
        assert_eq!(island.escape_button(), None);
        island.set_view(View::Uploading { bytes: 0, kbps: 0.0, total: None }, now);
        assert_eq!(island.escape_button(), None);
        island.set_view(View::Sending { peer_name: String::new(), waiting_accept: true, bytes: 0, kbps: 0.0, total: None }, now);
        assert_eq!(island.escape_button(), None);
        island.set_view(View::Completed { count: 1, first: "a".into(), bytes: 1, elapsed: Duration::from_secs(2) }, now);
        assert_eq!(island.escape_button(), Some(Button::Dismiss));
        island.set_view(View::Error { kind: ErrorKind::Send, msg: String::new() }, now);
        assert_eq!(island.escape_button(), Some(Button::Dismiss));
        island.set_view(View::SendPick { files: vec![], peers: vec![] }, now);
        assert_eq!(island.escape_button(), Some(Button::CancelSend));
        island.open_dongle_settings(true, now);
        assert_eq!(island.escape_button(), Some(Button::DongleClose));
    }

    #[test]
    fn ask_texts_follow_island_copy() {
        assert_eq!(ask_files(&info(None, &["IMG_7872.HEIC"])), "IMG_7872.HEIC");
        let many: Vec<String> = (0..34).map(|i| format!("IMG_{}.HEIC", 5366 + i)).collect();
        let many: Vec<&str> = many.iter().map(String::as_str).collect();
        assert_eq!(ask_files(&info(None, &many)), "IMG_5366.HEIC 외 33개");
        assert_eq!(ask_title(&info(Some("민수"), &[])), "민수 · iPhone");
        assert_eq!(ask_title(&info(Some("민수의 iPhone"), &[])), "민수의 iPhone");
        assert_eq!(ask_title(&info(None, &[])), "iPhone");
    }

    #[test]
    fn real_flow_plays_sounds_and_collapses() {
        let t0 = Instant::now();
        let mut island = Island::new("Alex PC", t0);
        let fx = island.on_ask(&info(Some("민수"), &["a.jpg"]), t0);
        assert_eq!(fx, vec![Effect::Reveal, Effect::Sound(SoundKind::Incoming)]);
        island.accepted(t0);
        let progress = PipelineEvent::Receiver(ReceiverEvent::UploadProgress {
            received_bytes: 3 << 20,
            total_bytes: Some(6 << 20),
            kbps: 900.0,
        });
        assert!(island.on_event(&progress, t0).is_empty());
        assert!(matches!(island.view, View::Uploading { bytes, .. } if bytes == 3 << 20));
        let summary = ExtractSummary { files: vec!["C:/x/a.jpg".into()], dirs: vec![], total_bytes: 1 };
        let fx = island.on_event(&PipelineEvent::Receiver(ReceiverEvent::UploadCompleted(summary, Duration::from_secs(2))), t0);
        assert_eq!(fx, vec![Effect::Sound(SoundKind::Complete)]);
        assert_eq!(island.view, View::Completed { count: 1, first: "a.jpg".into(), bytes: 1, elapsed: Duration::from_secs(2) });
        let (now, _) = run(&mut island, t0, 6.5);
        assert!(matches!(island.view, View::Completed { .. }));
        assert!(island.anim.check > 0.95 && island.anim.sweep > 359.0);
        run(&mut island, now, 0.7);
        assert_eq!(island.view, View::Idle);
    }

    #[test]
    fn url_and_text_items_flow_without_folder_button() {
        let t0 = Instant::now();
        let mut island = Island::new("Alex PC", t0);
        let url_ask = AskInfo {
            sender_computer_name: Some("민수".into()),
            items: vec!["https://apple.com/airdrop".into()],
            ..Default::default()
        };
        assert_eq!(ask_files(&url_ask), "링크 · apple.com/airdrop");
        island.on_ask(&url_ask, t0);
        island.accepted_items(t0, t0 + Duration::from_secs(5));
        assert!(island.awaiting_transfer_result());
        assert_eq!(island.view, View::Idle);
        let fx = island.on_event(
            &PipelineEvent::Receiver(ReceiverEvent::ItemsAccepted(vec!["https://apple.com/airdrop".into()])),
            t0,
        );
        assert_eq!(fx, vec![Effect::Sound(SoundKind::Complete)]);
        assert!(!island.awaiting_transfer_result());
        assert_eq!(
            island.view,
            View::ItemCompleted { is_url: true, value: "https://apple.com/airdrop".into(), count: 1, copied: true }
        );
        assert!(island.buttons().iter().any(|(b, _)| *b == Button::OpenUrl));
        assert!(!island.buttons().iter().any(|(b, _)| *b == Button::OpenFolder));

        let text_ask = AskInfo {
            items: vec!["hello\nworld".into(), "second".into()],
            ..Default::default()
        };
        assert_eq!(ask_files(&text_ask), "텍스트 · hello world 외 1개");
        island.pressed = Some(Button::OpenUrl);
        island.on_event(
            &PipelineEvent::Receiver(ReceiverEvent::ItemsAccepted(vec!["hello".into(), "second".into()])),
            t0,
        );
        assert_eq!(
            island.view,
            View::ItemCompleted { is_url: false, value: "hello\nsecond".into(), count: 2, copied: true }
        );
        assert_eq!(island.pressed, None);
        assert!(!island.buttons().iter().any(|(b, _)| *b == Button::OpenUrl));
        // 클립보드 복사 실패 시 일반 텍스트는 오류로 표시하고, URL은 [링크 열기] 버튼을 유지한다.
        island.on_items_accepted(&["secret".into()], false, t0);
        assert!(matches!(island.view, View::Error { kind: ErrorKind::Receive, .. }));
        island.on_items_accepted(&["https://apple.com/airdrop".into()], false, t0);
        assert_eq!(
            island.view,
            View::ItemCompleted { is_url: true, value: "https://apple.com/airdrop".into(), count: 1, copied: false }
        );
        assert!(island.buttons().iter().any(|(b, _)| *b == Button::OpenUrl));
        let (now, _) = run(&mut island, t0, 7.2);
        let _ = now;
        assert_eq!(island.view, View::Idle);
    }

    #[test]
    fn completed_hold_pauses_while_hovered() {
        let t0 = Instant::now();
        let mut island = Island::new("Alex PC", t0);
        island.set_view(View::Completed { count: 1, first: "a".into(), bytes: 1, elapsed: Duration::from_secs(2) }, t0);
        let (now, _) = run(&mut island, t0, 0.5);
        island.mouse = Some((CANVAS_W / 2.0, BAR_TOP + 10.0));
        let (now, _) = run(&mut island, now, 10.0);
        assert!(matches!(island.view, View::Completed { .. }));
        island.mouse = None;
        run(&mut island, now, 7.0);
        assert_eq!(island.view, View::Idle);
    }

    #[test]
    fn resumed_frame_does_not_consume_a_new_results_hold() {
        let now = Instant::now();
        let mut island = Island::new("Test", now);
        let resumed = now + Duration::from_secs(60);
        island.set_view(View::Completed { count: 1, first: "result.jpg".into(), bytes: 1, elapsed: Duration::from_secs(2) }, resumed);
        island.tick(resumed, 60.0);
        assert!(matches!(island.view, View::Completed { .. }));
        island.tick(resumed + COMPLETED_HOLD, COMPLETED_HOLD.as_secs_f32());
        assert_eq!(island.view, View::Idle);
    }

    #[test]
    fn cancelled_upload_ignores_delayed_progress_until_the_next_accept() {
        let now = Instant::now();
        let mut island = Island::new("Test", now);
        let progress = PipelineEvent::Receiver(ReceiverEvent::UploadProgress {
            received_bytes: 4, total_bytes: Some(10), kbps: 1.0,
        });
        island.accepted(now);
        assert_eq!(island.buttons()[0].0, Button::CancelUpload);
        island.cancel_upload(now);
        assert!(!island.view.transfer_active() && !island.awaiting_transfer_result());
        island.on_event(&progress, now);
        island.on_event(&PipelineEvent::Receiver(ReceiverEvent::UploadFailed("closed".into())), now);
        assert_eq!(island.view, View::Idle);
        island.on_ask(&info(None, &["next.jpg"]), now);
        island.on_event(&progress, now);
        assert!(matches!(island.view, View::Ask { .. }));
        island.accepted(now);
        island.on_event(&progress, now);
        assert!(matches!(island.view, View::Uploading { bytes: 4, total: Some(10), .. }));
        island.cancel_upload(now);
        island.start_send_pick(vec![PathBuf::from("outgoing.jpg")], now);
        assert!(matches!(island.view, View::SendPick { .. }));
    }

    #[test]
    fn cancelled_send_waits_for_its_own_result_without_reopening_progress() {
        let now = Instant::now();
        let mut island = Island::new("Test", now);
        let sending = View::Sending {
            peer_name: "phone".into(), waiting_accept: true, bytes: 0, total: None, kbps: 0.0,
        };
        let waiting = PipelineEvent::SendWaitingAccept { peer_name: "phone".into(), file_count: 2 };
        let progress = PipelineEvent::SendProgress(windrop::pipeline::SendProgress {
            sent_bytes: 4, total_bytes: 10, kbps: 1.0,
        });
        island.set_view(sending.clone(), now);
        island.on_event(&progress, now);
        assert!(matches!(island.view, View::Sending { waiting_accept: false, bytes: 4, .. }));
        island.cancel_send(now);
        assert!(island.awaiting_transfer_result());
        island.on_event(&waiting, now);
        island.on_event(&progress, now);
        assert_eq!(island.view, View::Idle);
        assert!(island.on_event(&PipelineEvent::SendFailed(SendError::Cancelled), now).is_empty());
        assert!(!island.awaiting_transfer_result());
        assert_eq!(island.view, View::Idle);

        island.set_view(sending, now);
        island.cancel_send(now);
        island.on_event(&PipelineEvent::SendCompleted { peer_name: "phone".into(), file_count: 2, bytes: 123, elapsed: Duration::from_secs(2) }, now);
        assert!(!island.awaiting_transfer_result());
        assert!(matches!(island.view, View::SendCompleted { count: 2, bytes: 123, elapsed, .. } if elapsed == Duration::from_secs(2)));
    }

    #[test]
    fn item_result_wait_expires_when_the_sender_disconnects() {
        let now = Instant::now();
        let mut island = Island::new("Test", now);
        let deadline = now + Duration::from_secs(2);
        island.accepted_items(now, deadline);
        assert!(island.awaiting_transfer_result());
        island.tick(deadline, 2.0);
        assert!(!island.awaiting_transfer_result());
    }

    #[test]
    fn goodbye_removes_only_the_matching_row_and_cancels_its_press() {
        let now = Instant::now();
        let mut island = Island::new("PC", now);
        let phone = PeerInfo {
            id: "phone".into(), ip: std::net::Ipv6Addr::LOCALHOST, port: 8770,
            computer_name: None, model_name: None, discoverable: true, cert_sha256: None,
        };
        let other = PeerInfo { ip: std::net::Ipv6Addr::from(2), ..phone.clone() };
        let files = vec![PathBuf::from("photo.jpg")];
        island.start_send_pick(files.clone(), now);
        island.on_event(&PipelineEvent::PeerDiscovered(phone.clone()), now);
        island.on_event(&PipelineEvent::PeerDiscovered(other.clone()), now);
        island.pressed = Some(Button::SendPeer(0));
        island.on_event(&PipelineEvent::PeerLost { id: "old-id".into(), ip: phone.ip }, now);
        assert_eq!(island.pressed, Some(Button::SendPeer(0)));
        island.on_event(&PipelineEvent::PeerLost { id: "PHONE".into(), ip: phone.ip }, now);
        assert_eq!(island.pressed, None);
        assert_eq!(island.known_peers, vec![(other.clone(), now)]);
        assert_eq!(island.view, View::SendPick { files, peers: vec![other] });
    }

    #[test]
    fn picker_dims_after_150_seconds_and_rediscovery_refreshes_the_row() {
        let now = Instant::now();
        let mut island = Island::new("PC", now);
        let peer = PeerInfo {
            id: "phone".into(), ip: std::net::Ipv6Addr::LOCALHOST, port: 8770,
            computer_name: None, model_name: None, discoverable: true, cert_sha256: None,
        };
        let discovered = PipelineEvent::PeerDiscovered(peer.clone());
        island.on_event(&discovered, now);
        let boundary = now + Duration::from_secs(150);
        let later = boundary + Duration::from_millis(1);
        island.start_send_pick(vec!["photo.jpg".into()], boundary);
        assert!(!island.peer_is_stale(&peer, boundary));
        assert!(island.peer_is_stale(&peer, later));
        assert!(matches!(&island.view, View::SendPick { peers, .. } if peers == std::slice::from_ref(&peer)));
        island.on_event(&discovered, later);
        assert!(!island.peer_is_stale(&peer, later));
    }

    #[test]
    fn open_picker_expires_peers_without_another_discovery() {
        let now = Instant::now();
        let mut island = Island::new("Test", now);
        let old = PeerInfo {
            id: "old".into(), ip: std::net::Ipv6Addr::LOCALHOST, port: 8770,
            computer_name: None, model_name: None, discoverable: true, cert_sha256: Some([1; 32]),
        };
        let fresh = PeerInfo { id: "fresh".into(), ip: std::net::Ipv6Addr::from(2u128), ..old.clone() };
        let files = vec![PathBuf::from("photo.jpg")];
        island.on_event(&PipelineEvent::PeerDiscovered(old), now);
        island.start_send_pick(files.clone(), now);
        island.on_event(&PipelineEvent::PeerDiscovered(fresh.clone()), now + Duration::from_secs(1));
        island.pressed = Some(Button::SendPeer(0));
        island.tick(now + PEER_CACHE_TTL, 1.0 / 60.0);
        assert_eq!(island.pressed, None);
        assert_eq!(island.view, View::SendPick { files: files.clone(), peers: vec![fresh] });
        island.tick(now + PEER_CACHE_TTL + Duration::from_secs(1), 1.0 / 60.0);
        assert!(island.known_peers.is_empty());
        assert_eq!(island.view, View::SendPick { files, peers: vec![] });
        assert!(!island.buttons().iter().any(|(button, _)| matches!(button, Button::SendPeer(_))));
    }

    #[test]
    fn every_discovered_peer_is_selectable_and_expiring_the_last_page_clamps_it() {
        let now = Instant::now();
        let mut island = Island::new("PC", now);
        let peer_count = 7;
        for i in 0..peer_count {
            let peer = PeerInfo {
                id: i.to_string(), ip: std::net::Ipv6Addr::from(i as u128 + 1), port: 8770,
                computer_name: None, model_name: None, discoverable: true, cert_sha256: None,
            };
            let seen = if i < PEER_ROWS { now } else { now - Duration::from_secs(1) };
            island.on_event(&PipelineEvent::PeerDiscovered(peer), seen);
        }
        island.start_send_pick(vec!["photo.jpg".into()], now);
        (island.anim.w, island.anim.h) = island.view.size();
        island.anim.content = 1.0;
        let mut selected = Vec::new();
        for _ in 0..peer_count.div_ceil(PEER_ROWS) {
            for (button, r) in island.buttons() {
                assert_eq!(island.hit(r.x + r.w * 0.5, r.y + r.h * 0.5), Some(button));
                if let Button::SendPeer(idx) = button {
                    selected.push(idx);
                }
            }
            island.next_peer_page();
        }
        assert_eq!(selected, (0..peer_count).collect::<Vec<_>>());
        assert_eq!(island.peer_page, 0);
        island.next_peer_page();
        island.next_peer_page();
        island.pressed = Some(Button::SendPeer(6));
        island.tick(now + PEER_CACHE_TTL - Duration::from_secs(1), 0.016);
        assert_eq!(island.peer_page, 0);
        assert_eq!(island.pressed, None);
        assert!(!island.buttons().iter().any(|(b, _)| *b == Button::PeerNextPage));
    }

    #[test]
    fn clipped_and_invisible_controls_do_not_accept_clicks_while_expanding() {
        let now = Instant::now();
        let mut island = Island::new("PC", now);
        island.on_ask(&info(None, &["photo.jpg"]), now);
        let (_, accept) = island.buttons().into_iter().find(|(b, _)| *b == Button::Accept).unwrap();
        let (x, y) = (accept.x + accept.w / 2.0, accept.y + accept.h / 2.0);
        island.anim.content = 0.5;
        assert_eq!(island.hit(x, y), None);
        (island.anim.w, island.anim.h) = island.view.size();
        island.anim.content = 0.0;
        assert_eq!(island.hit(x, y), None);
        island.anim.content = 1.0;
        assert_eq!(island.hit(x, y), Some(Button::Accept));
        let bar = island.bar();
        assert!(!bar.contains_island(bar.x + 1.0, bar.y + 1.0));
        assert!(bar.contains_island(bar.x + bar.w / 2.0, bar.y + 1.0));
    }

    #[test]
    fn unknown_totals_spin_until_a_measured_total_arrives() {
        let now = Instant::now();
        let mut island = Island::new("PC", now);
        for view in [
            View::Uploading { bytes: 1024, kbps: 1.0, total: None },
            View::Sending { peer_name: "PC".into(), waiting_accept: false, bytes: 1024, kbps: 1.0, total: Some(0) },
        ] {
            island.set_view(view, now);
            island.animate(now, 1.0);
            assert!(island.anim.spin > 0.0);
            assert!((island.anim.sweep - 96.0).abs() < 0.1);
        }
        island.set_view(View::Uploading { bytes: 1, kbps: 1.0, total: Some(4) }, now);
        island.animate(now, 1.0);
        assert_eq!(island.anim.spin, 0.0);
        assert!((island.anim.sweep - 90.0).abs() < 0.1);
    }

    #[test]
    fn single_line_preview_counts_unicode_after_collapsing_whitespace() {
        assert_eq!(one_line_preview(" \r\n 한\t日  本  ", 5), "한 日 本");
        assert_eq!(one_line_preview(" \r\n 한\t日  本  ", 3), "한 日…");
        assert_eq!(one_line_preview("🗂".repeat(100_000).as_str(), 2), "🗂🗂…");
        assert_eq!(one_line_preview("字", 0), "…");
        assert_eq!(one_line_preview(" \n ", 0), "");
    }

    #[test]
    fn link_loss_forgets_peers_and_ends_active_transfers() {
        let now = Instant::now();
        let mut island = Island::new("Test", now);
        let peer = PeerInfo {
            id: "phone".into(), ip: std::net::Ipv6Addr::LOCALHOST, port: 8770,
            computer_name: None, model_name: None, discoverable: true, cert_sha256: Some([0; 32]),
        };
        let files = vec![PathBuf::from("a.jpg"), PathBuf::from("b.jpg")];
        island.on_event(&PipelineEvent::PeerDiscovered(peer), now);
        island.start_send_pick(files.clone(), now);
        island.pressed = Some(Button::SendPeer(0));
        assert!(matches!(&island.view, View::SendPick { peers, .. } if peers.len() == 1));
        island.on_offline(OfflineKind::Reconnecting, false, now);
        assert_eq!(island.view, View::SendPick { peers: vec![], files: files.clone() });
        assert_eq!(island.pressed, None);
        island.cancel_send(now);
        island.start_send_pick(files, now);
        assert!(matches!(island.view, View::SendPick { ref peers, .. } if peers.is_empty()));
        island.accepted(now);
        island.on_event(&PipelineEvent::EngineStopped(None), now);
        assert!(matches!(island.view, View::Error { kind: ErrorKind::Engine, .. }));
    }

    #[test]
    fn unstable_dongle_shows_recovery_and_reconnect_in_each_language() {
        let now = Instant::now();
        for lang in [Lang::En, Lang::Ko, Lang::Ja, Lang::Zh] {
            let mut island = Island::with_lang("PC", lang, now);
            let t = island.strings();
            let effects = island.on_offline(OfflineKind::Unstable(Some("USB timeout".into())), true, now);
            assert!(effects.contains(&Effect::Reveal));
            assert_eq!(island.status_label(), t.offline_unstable);
            assert!(island.offline_detail().unwrap().contains("USB timeout"));
            assert!(matches!(&island.view, View::DongleSettings { notice: Some(s), ble_wakeup: true, .. }
                if s.contains("USB 2.0") && s.contains(t.dongle_reconnect)));
            assert!(island.buttons().iter().any(|(b, _)| *b == Button::DongleReconnect));

            island.close_dongle_settings(now);
            island.open_dongle_settings(true, now);
            assert!(matches!(&island.view, View::DongleSettings { notice: Some(s), .. } if s == t.notice_unstable));
            island.on_offline(OfflineKind::Reconnecting, true, now);
            assert_eq!(island.status_label(), t.offline_reconnecting);
            assert!(matches!(island.view, View::DongleSettings { notice: None, .. }));
            island.set_link(Link::Ready);
            assert_eq!(island.status_label(), t.status_ready);

            island.on_offline(OfflineKind::Unstable(None), false, now);
            assert_eq!(island.offline_detail().as_deref(), Some(t.offline_unstable));
            assert!(matches!(&island.view, View::DongleSettings { notice: Some(s), .. } if s == t.notice_unstable));
            island.set_link(Link::Ready);
            assert!(matches!(island.view, View::DongleSettings { notice: None, .. }));
        }
    }

    #[test]
    fn dongle_pages_notices_and_reenumeration_keep_actions_on_the_right_row() {
        let now = Instant::now();
        let mut island = Island::new("Test", now);
        island.open_dongle_settings(false, now);
        let entries: Vec<_> = (0..4).map(|i| crate::dongle::DongleEntry {
            vid: 0x0bda, pid: 0x1a2b, instance_id: i.to_string(), physical_id: i.to_string(), usb_port: None,
            friendly_name: "USB CD".into(), chipset_hint: "Wi-Fi".into(),
            driver_mode: crate::dongle::DriverMode::Other("CD-ROM".into()), support: crate::dongle::SupportLevel::NeedsModeSwitch,
            driver_inf: None, driver_provider: None, usb_link: None, usb2_bottleneck: false,
        }).collect();
        island.update_dongles(entries.clone(), Some("Test notice".into()), false);
        (island.anim.w, island.anim.h) = island.view.size();
        island.anim.content = 1.0;
        // The largest shadow extends 14.8 logical pixels below the island.
        assert!((island.bar().bottom() + 14.8).ceil() < CANVAS_H);
        for (button, rect) in island.buttons() {
            assert!(rect.bottom() <= island.bar().bottom());
            assert_eq!(island.hit(rect.x + rect.w / 2.0, rect.y + rect.h / 2.0), Some(button));
        }
        island.dongle_page = 1;
        assert!(island.buttons().iter().any(|(b, _)| *b == Button::DongleAction(3, RowAction::SwitchMode)));
        island.pressed = Some(Button::DongleAction(3, RowAction::SwitchMode));
        island.update_dongles(entries[..2].to_vec(), None, true);
        assert_eq!(island.pressed, None);
        assert_eq!(island.dongle_page, 0);
        assert_eq!(island.buttons().len(), 1);
        assert_eq!(island.buttons()[0].0, Button::DongleClose);
        let mut bound = entries[0].clone();
        bound.driver_mode = DriverMode::WinUsb;
        bound.support = crate::dongle::SupportLevel::Supported5G;
        island.update_dongles(vec![bound], None, false);
        for action in [RowAction::RestoreWifi, RowAction::SetUpWinUsb] {
            let button = Button::DongleAction(0, action);
            let (_, rect) = island.buttons().into_iter().find(|(b, _)| *b == button).unwrap();
            assert_eq!(island.hit(rect.x + rect.w / 2.0, rect.y + rect.h / 2.0), Some(button));
        }
    }

    #[test]
    fn buttons_hit_test_inside_expanded_card() {
        let t0 = Instant::now();
        let mut island = Island::new("Alex PC", t0);
        // Idle 상단 바 본체 클릭은 보내기 파일 선택, 우측 X 버튼 클릭은 숨기기로 분기된다.
        (island.anim.w, island.anim.h) = island.view.size();
        island.anim.content = 1.0;
        let p = island.bar();
        island.mouse = Some((p.x + p.w / 2.0, p.y + p.h / 2.0));
        assert_eq!(island.hit(p.x + 20.0, p.y + p.h / 2.0), Some(Button::OpenSendPicker));
        assert_eq!(island.hit(p.right() - 24.0, p.y + p.h / 2.0), Some(Button::Hide));
        island.mouse = None;

        island.on_ask(&info(None, &["a"]), t0);
        run(&mut island, t0, 1.5);
        let buttons = island.buttons();
        assert_eq!(buttons.len(), 2);
        for (b, r) in buttons {
            assert_eq!(island.hit(r.x + r.w / 2.0, r.y + r.h / 2.0), Some(b));
            assert!(r.right() <= island.bar().right() && r.bottom() <= island.bar().bottom());
        }
        assert!(island.bar().bottom() < CANVAS_H);
    }

    #[test]
    fn awake_needs_ble_and_tracks_channel() {
        let t0 = Instant::now();
        let mut island = Island::new("Alex PC", t0);
        island.on_event(&PipelineEvent::Awake, t0);
        assert_eq!(island.view, View::Idle);
        island.on_event(&PipelineEvent::MasterSynced([2, 0, 0, 0, 0, 1]), t0);
        island.on_event(&PipelineEvent::ChannelChanged(149), t0);
        assert_eq!((island.view.clone(), island.channel), (View::Awake, 149));
        island.on_event(&PipelineEvent::Asleep, t0);
        assert_eq!(island.view, View::Idle);
    }

    #[test]
    fn short_error_is_single_bounded_line() {
        assert_eq!(short_error("boom\nstack"), "boom");
        assert_eq!(short_error(""), "알 수 없는 오류");
        assert_eq!(short_error(&"x".repeat(80)).chars().count(), 57);
    }
}
