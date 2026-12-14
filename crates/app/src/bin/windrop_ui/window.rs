//! Win32 layered window and receiver event loop. Only the UI thread owns UI state.

use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::ffi::OsString;
use std::os::windows::ffi::OsStringExt;
use std::os::windows::fs::MetadataExt;
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::{Arc, atomic::{AtomicBool, Ordering}, mpsc};
use std::time::{Duration, Instant};

use windrop::{preferred_computer_name, sanitize_device_name, save_device_name};
use windrop::pipeline::{AskDecision, PendingAsk, PipelineEvent};
use airdrop_stack::ReceiverEvent;
use win_ui::{SaveDir, autostart, sound};
use windows::core::{Error, PCWSTR, Result, w};
use windows::Win32::Foundation::*;
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Threading::CreateMutexW;
use windows::Win32::UI::HiDpi::*;
use windows::Win32::UI::Input::KeyboardAndMouse::{GetAsyncKeyState, GetCapture, ReleaseCapture, SetCapture, VK_ESCAPE, VK_LBUTTON};
use windows::Win32::UI::Shell::{DragAcceptFiles, DragFinish, DragQueryFileW, HDROP, PATHCCH_MAX_CCH};
use windows::Win32::UI::WindowsAndMessaging::*;

use crate::{UiArgs, dongle, prefs, render, tray, worker};
use crate::gfx::{Fonts, Gdiplus, Surface};
use crate::model::{Button, Effect, ErrorKind, Island, Link, OfflineKind, View, CANVAS_W, CANVAS_H, BAR_TOP, SCREEN_TOP};
use crate::strings::{Lang, LangPref, Strings, relocalize, strings};
use worker::{OfflineReason, WorkerCmd, WorkerMsg};

const FRAME_TIMER: usize = 1;
const EVENTS_PER_FRAME: usize = 64;
const CLASS: PCWSTR = w!("WinDrop.DynamicIsland");
const SINGLE_INSTANCE_MUTEX: PCWSTR = w!("Local\\WinDrop.SingleInstance");
const MAX_SEND_FILES: usize = 256;
const MAX_FOLDER_DEPTH: usize = 4;

type SendSelection = std::result::Result<Vec<PathBuf>, &'static str>;

pub(crate) struct SingleInstanceGuard(HANDLE);

struct MainWindow(HWND);

impl Drop for MainWindow {
    fn drop(&mut self) {
        unsafe {
            if IsWindow(Some(self.0)).as_bool() {
                let _ = KillTimer(Some(self.0), FRAME_TIMER);
                let _ = DestroyWindow(self.0);
            }
        }
    }
}

impl Drop for SingleInstanceGuard {
    fn drop(&mut self) {
        unsafe {
            let _ = CloseHandle(self.0);
        }
    }
}

/// 이미 WinDrop GUI가 실행 중이면 기존 창을 표시하고 `None`을 반환한다.
pub(crate) fn acquire_single_instance() -> Option<SingleInstanceGuard> {
    let handle = unsafe { CreateMutexW(None, false, SINGLE_INSTANCE_MUTEX) }.ok()?;
    if unsafe { GetLastError() } == ERROR_ALREADY_EXISTS {
        if let Ok(existing) = unsafe { FindWindowW(CLASS, PCWSTR::null()) }
            && !existing.is_invalid()
        {
            unsafe {
                let _ = ShowWindow(existing, SW_SHOWNOACTIVATE);
            }
        }
        unsafe {
            let _ = CloseHandle(handle);
        }
        return None;
    }
    Some(SingleInstanceGuard(handle))
}

struct DongleTaskResult {
    dongles: Vec<dongle::DongleEntry>,
    notice: Option<String>,
    generation: u64,
    ejected: Option<dongle::DongleEntry>,
}

struct Ui {
    island: Island,
    surface: Surface,
    fonts: Fonts,
    scale: f32,
    tray: tray::Tray,
    save_dir: SaveDir,
    sound: bool,
    /// 트레이 `언어` 메뉴에서 선택된 항목 (`Auto` 또는 고정 언어).
    lang_pref: LangPref,
    ble_wakeup: bool,
    /// 트레이의 `고속 Block Ack (베타)` 설정 (`hw_block_ack_beta.txt`에 저장).
    hw_block_ack_beta: bool,
    cancel: Option<Arc<AtomicBool>>,
    send_cancel: Arc<AtomicBool>,
    cmds: mpsc::Sender<WorkerCmd>,
    picker_open: Arc<AtomicBool>,
    picked_tx: mpsc::Sender<SendSelection>,
    picked_rx: mpsc::Receiver<SendSelection>,
    rename_open: Arc<AtomicBool>,
    renamed_tx: mpsc::Sender<String>,
    renamed_rx: mpsc::Receiver<String>,
    dongle_tx: mpsc::Sender<DongleTaskResult>,
    dongle_rx: mpsc::Receiver<DongleTaskResult>,
    active_dongle_op: Option<u64>,
    next_dongle_op: u64,
    scan_pending: bool,
    waiting_for_wifi: Option<(dongle::DongleEntry, Instant)>,
    last_dongle_poll: Instant,
    auto_revealed: bool,
    drag_browsing: bool,
    pressed_peer: Option<PeerSnapshot>,
    events: mpsc::Receiver<WorkerMsg>,
    deferred_events: VecDeque<(PipelineEvent, bool)>,
    asks: tokio::sync::mpsc::Receiver<PendingAsk>,
    pending: Option<PendingAsk>,
    last_frame: Instant,
}

thread_local! {
    static UI: RefCell<Option<Ui>> = const { RefCell::new(None) };
    static REQUESTED_EXIT: Cell<Option<i32>> = const { Cell::new(None) };
    static TASKBAR_CREATED: u32 = unsafe { RegisterWindowMessageW(w!("TaskbarCreated")) };
}

// Win32 can send messages synchronously during painting or shell calls.
fn with_ui<T>(f: impl FnOnce(&mut Ui) -> T) -> Option<T> {
    UI.with(|slot| slot.try_borrow_mut().ok()?.as_mut().map(f))
}

impl Ui {
    fn spawn_dongle_scan(&mut self, notice: Option<String>) {
        if self.active_dongle_op.is_some() || self.scan_pending { return; }
        self.scan_pending = true;
        let generation = self.next_dongle_op;
        let tx = self.dongle_tx.clone();
        std::thread::spawn(move || {
            let dongles = dongle::scan_dongles();
            let _ = tx.send(DongleTaskResult { dongles, notice, generation, ejected: None });
        });
    }

    fn busy_with_selection_or_transfer(&self) -> bool {
        self.active_dongle_op.is_some()
            || self.island.view.transfer_active()
            || self.island.awaiting_transfer_result()
            || self.cancel.as_ref().is_some_and(|cancel| cancel.load(Ordering::SeqCst))
            || matches!(self.island.view, View::SendPick { .. })
    }

    fn begin_send_files(&mut self, selection: SendSelection, now: Instant) -> Vec<Effect> {
        let regular = match selection {
            Ok(files) => files,
            Err(msg) => {
                // 선택 준비 스레드는 시작할 때의 언어로 오류를 만든다. 현재 언어로 옮겨 보여 준다.
                let msg = relocalize(msg, self.island.lang).unwrap_or(msg);
                let mut effects = self.island.set_view(View::Error { kind: ErrorKind::Send, msg: msg.into() }, now);
                effects.push(Effect::Reveal);
                return effects;
            }
        };
        if regular.is_empty() {
            return Vec::new();
        }
        self.auto_revealed = false;
        self.drag_browsing = false;
        let _ = self.cmds.send(WorkerCmd::StartBrowse);
        self.island.start_send_pick(regular, now)
    }

    fn apply_pipeline_event(&mut self, event: &PipelineEvent, copied: bool, now: Instant) -> Vec<Effect> {
        if let PipelineEvent::Receiver(ReceiverEvent::ItemsAccepted(items)) = event {
            return self.island.on_items_accepted(items, copied, now);
        }
        let effects = self.island.on_event(event, now);
        if self.island.pressed.is_none() {
            self.pressed_peer = None;
        }
        effects
    }

    fn end_session(&mut self) {
        self.cancel = None;
        self.pending.take();
        self.deferred_events.clear();
    }

    /// `target`은 `WM_DPICHANGED`가 제안한 사각형으로, 창이 옮겨갈 모니터를 고르는 데만 쓴다.
    /// 제안 좌표를 그대로 쓰면 같은 모니터의 배율 변경(100%→150%) 때 왼쪽 끝이 고정된 채
    /// 폭만 커져 아일랜드가 오른쪽으로 치우치므로, 항상 대상 모니터 작업 영역의 상단 중앙에 다시 놓는다.
    fn update_dpi_and_position(&mut self, hwnd: HWND, scale: f32, target: Option<RECT>) -> Result<()> {
        if scale != self.scale {
            self.surface = Surface::new((CANVAS_W * scale).round() as i32, (CANVAS_H * scale).round() as i32)
                .ok_or_else(|| Error::new(E_FAIL, "Could not resize the layered surface for the new DPI"))?;
            self.scale = scale;
        }
        let work = target.and_then(rect_monitor).or_else(|| window_monitor(hwnd)).map_or_else(
            || RECT { left: 0, top: 0, right: unsafe { GetSystemMetrics(SM_CXSCREEN) }, bottom: 0 },
            |info| info.rcWork,
        );
        let (x, y) = island_origin(work, self.surface.width, ((SCREEN_TOP - BAR_TOP) * self.scale).round() as i32);
        unsafe {
            SetWindowPos(
                hwnd,
                Some(HWND_TOPMOST),
                x,
                y,
                self.surface.width,
                self.surface.height,
                SWP_NOACTIVATE,
            )?;
        }
        self.paint(hwnd)
    }

    fn frame(&mut self, hwnd: HWND) -> Vec<Effect> {
        if let Some(code) = REQUESTED_EXIT.get() && self.active_dongle_op.is_none() {
            unsafe { PostQuitMessage(code); }
            return Vec::new();
        }
        let now = Instant::now();
        let dt = now.duration_since(self.last_frame).as_secs_f32();
        self.last_frame = now;
        let mut effects = Vec::new();
        for _ in 0..EVENTS_PER_FRAME {
            let message = match self.events.try_recv() {
                Ok(message) => message,
                Err(mpsc::TryRecvError::Disconnected) if !matches!(self.island.link, Link::Stopped(_)) => {
                    WorkerMsg::Event(PipelineEvent::EngineStopped(None))
                }
                Err(_) => break,
            };
            match message {
                WorkerMsg::Ready(cancel, hw_ba_beta) => {
                    self.island.hw_ba_beta = hw_ba_beta;
                    self.cancel = Some(cancel);
                    self.island.set_link(Link::Ready);
                }
                WorkerMsg::Offline(reason) => {
                    self.island.hw_ba_beta = self.hw_block_ack_beta;
                    self.end_session();
                    effects.extend(self.island.on_offline(match reason {
                        OfflineReason::NoDongle => OfflineKind::NoDongle,
                        OfflineReason::DriverSwitchPending => OfflineKind::DriverSwitchPending,
                        OfflineReason::Reconnecting => OfflineKind::Reconnecting,
                        OfflineReason::AutoReset => OfflineKind::AutoReset,
                        OfflineReason::Unstable(last_error) => OfflineKind::Unstable(last_error),
                        OfflineReason::PipelineStartFailed => OfflineKind::PipelineStartFailed,
                    }, self.ble_wakeup, now));
                }
                // Queued requests have independent deadlines; dismiss the active card only if its
                // server-side reply channel actually closed (sender disconnect or own timeout).
                WorkerMsg::Event(PipelineEvent::Receiver(ReceiverEvent::AskTimedOut(_))) => {
                    if self.pending.as_ref().is_some_and(|a| a.is_closed()) {
                        self.pending.take();
                        effects.extend(self.island.ask_expired(now));
                    }
                    continue;
                }
                WorkerMsg::Event(event) => {
                    let is_stop = matches!(event, PipelineEvent::EngineStopped(_));
                    if is_stop { self.end_session(); }
                    let copied = match &event {
                        PipelineEvent::Receiver(ReceiverEvent::ItemsAccepted(items)) => copy_items(hwnd, items),
                        _ => false,
                    };
                    if defer_receipt(&self.island.view, &event) {
                        if self.deferred_events.len() == 16 { self.deferred_events.pop_front(); }
                        self.deferred_events.push_back((event, copied));
                    } else {
                        effects.extend(self.apply_pipeline_event(&event, copied, now));
                    }
                    if !is_stop { continue; }
                }
            }
            self.tray.tooltip(&self.island.tooltip());
        }
        if matches!(self.island.view, View::Idle | View::Awake) && !self.busy_with_selection_or_transfer()
            && let Some((ev, copied)) = self.deferred_events.pop_front() {
            effects.extend(self.apply_pipeline_event(&ev, copied, now));
        }
        if self.pending.as_ref().is_some_and(|a| a.is_closed() || a.deadline().into_std() <= now) {
            self.pending.take();
            effects.extend(self.island.ask_expired(now));
        }
        while self.cancel.is_some() && self.pending.is_none() && !self.busy_with_selection_or_transfer() {
            let Ok(ask) = self.asks.try_recv() else { break };
            if !ask.is_closed() && ask.deadline().into_std() > now {
                self.island.pressed = None;
                self.pressed_peer = None;
                effects.extend(self.island.on_ask(&ask.info, now));
                self.pending = Some(ask);
            }
        }
        if !self.busy_with_selection_or_transfer() && let Ok(selection) = self.picked_rx.try_recv() {
            effects.extend(self.begin_send_files(selection, now));
        }
        if !self.busy_with_selection_or_transfer() && let Ok(raw_name) = self.renamed_rx.try_recv()
            && let Some(clean) = sanitize_device_name(&raw_name) {
            let final_name = match save_device_name(&clean) {
                Ok(saved) => saved,
                Err(e) => {
                    log::warn!("Could not persist device name: {e}");
                    clean
                }
            };
            if self.island.name != final_name {
                self.island.name = final_name.clone();
                self.tray.tooltip(&self.island.tooltip());
                let _ = self.cmds.send(WorkerCmd::SetName(final_name));
            }
        }
        while let Ok(mut res) = self.dongle_rx.try_recv() {
            if res.generation != self.next_dongle_op { continue; }
            self.active_dongle_op = None;
            self.scan_pending = false;
            if let Some(cd) = res.ejected {
                self.waiting_for_wifi = Some((cd, now + Duration::from_secs(30)));
            }
            if let Some((cd, deadline)) = &self.waiting_for_wifi {
                if now >= *deadline || cd.usb_port.is_none() {
                    res.notice = Some(self.island.strings().notice_mode_unconfirmed.into());
                    self.waiting_for_wifi = None;
                } else if let Some(wifi) = dongle::switched_entry(cd, &res.dongles)
                    && let Some(row) = res.dongles.iter().position(|d| d.instance_id == wifi.instance_id)
                {
                    self.island.dongle_page = row / crate::model::DONGLE_ROWS;
                    res.notice = Some(self.island.strings().notice_mode_switched.into());
                    self.waiting_for_wifi = None;
                }
            }
            // 언어를 바꾸기 전에 시작한 작업의 알림도 현재 언어로 보여 준다.
            let lang = self.island.lang;
            let notice = res.notice.map(|text| relocalize(&text, lang).map_or(text, str::to_owned));
            self.island.update_dongles(res.dongles, notice, false);
        }
        if matches!(self.island.view, View::DongleSettings { busy: false, .. })
            && now.duration_since(self.last_dongle_poll) >= Duration::from_millis(2500)
        {
            self.last_dongle_poll = now;
            self.spawn_dongle_scan(None);
        }
        self.tray.ensure(now);
        let mut visible = unsafe { IsWindowVisible(hwnd) }.as_bool();
        let mut screen_p = POINT::default();
        let has_cursor = unsafe { GetCursorPos(&mut screen_p) }.is_ok();
        let lbutton_down = unsafe { GetAsyncKeyState(VK_LBUTTON.0 as i32) } < 0 && unsafe { GetCapture() } != hwnd;
        if !visible && has_cursor && lbutton_down
            && window_monitor(hwnd).is_some_and(|info| at_monitor_top(screen_p, info.rcMonitor)) {
            unsafe { let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE); }
            visible = true;
            self.auto_revealed = true;
        } else if self.auto_revealed && !lbutton_down && matches!(self.island.view, View::Idle | View::Awake) {
            unsafe { let _ = ShowWindow(hwnd, SW_HIDE); }
            visible = false;
            self.auto_revealed = false;
        }
        let mut client_p = screen_p;
        self.island.mouse = if visible && has_cursor && unsafe { ScreenToClient(hwnd, &mut client_p) }.as_bool() {
            Some((client_p.x as f32 / self.scale, client_p.y as f32 / self.scale))
        } else { None };
        let was_drag_hover = self.island.drag_hover;
        self.island.drag_hover = visible
            && lbutton_down
            && self.island.hovered()
            && matches!(self.island.view, View::Idle | View::Awake);
        // 파일을 상단 바 위로 끌어올린 순간 미리 주변 iPhone 탐색을 예열하고, 드롭 없이 벗어나면 중지한다 (R4-ENG-B13).
        if self.island.drag_hover && !was_drag_hover {
            self.drag_browsing = true;
            let _ = self.cmds.send(WorkerCmd::StartBrowse);
        } else if self.drag_browsing && !self.island.drag_hover && !matches!(self.island.view, View::SendPick { .. }) {
            self.drag_browsing = false;
            let _ = self.cmds.send(WorkerCmd::StopBrowse);
        }
        effects.extend(self.island.tick(now, dt));
        if visible && let Err(e) = self.paint(hwnd) {
            log::error!("UpdateLayeredWindow: {e}");
            REQUESTED_EXIT.set(Some(1));
            unsafe { let _ = ShowWindow(hwnd, SW_HIDE); }
        }
        effects
    }

    fn paint(&self, hwnd: HWND) -> Result<()> {
        {
            let canvas = self.surface.canvas(&self.fonts, self.scale).ok_or_else(|| Error::new(E_FAIL, "GDI+ canvas"))?;
            render::island(&canvas, &self.island);
        }
        let size = SIZE { cx: self.surface.width, cy: self.surface.height };
        let blend = BLENDFUNCTION { BlendOp: AC_SRC_OVER as u8, BlendFlags: 0, SourceConstantAlpha: 255, AlphaFormat: AC_SRC_ALPHA as u8 };
        unsafe {
            UpdateLayeredWindow(hwnd, None, None, Some(&size), Some(self.surface.hdc),
                Some(&POINT::default()), COLORREF(0), Some(&blend), ULW_ALPHA)
        }
    }

    fn respond(&mut self, accept: bool) -> Vec<Effect> {
        let now = Instant::now();
        let Some(ask) = self.pending.take() else { return Vec::new() };
        let deadline = ask.deadline().into_std();
        let items_only = ask.info.files.is_empty() && !ask.info.items.is_empty();
        if !ask.respond(if accept { AskDecision::Accept } else { AskDecision::Decline }) {
            return self.island.ask_expired(now);
        }
        if accept {
            if items_only { self.island.accepted_items(now, deadline) } else { self.island.accepted(now) }
        } else {
            self.island.declined(now)
        }
    }

    /// 실행 중 언어 전환: 모델·폰트·트레이 툴팁을 새 언어로 바꾸고 현재 뷰를 바로 다시 그린다.
    fn set_language(&mut self, hwnd: HWND, pref: LangPref, lang: Lang) {
        self.lang_pref = pref;
        if lang == self.island.lang {
            return;
        }
        // 떠 있는 수신 요청 카드는 원본 정보로 요약을 다시 만든다.
        self.island.set_lang(lang, self.pending.as_ref().map(|ask| &ask.info));
        self.fonts = Fonts::for_lang(lang);
        self.tray.tooltip(&self.island.tooltip());
        // 실패하면 다음 프레임의 그리기가 같은 오류를 처리한다.
        if unsafe { IsWindowVisible(hwnd) }.as_bool() && let Err(e) = self.paint(hwnd) {
            log::warn!("Repaint after language change: {e}");
        }
    }

    fn point(&self, p: POINT) -> (f32, f32) {
        (p.x as f32 / self.scale, p.y as f32 / self.scale)
    }
}

fn effects(hwnd: HWND, list: Vec<Effect>) {
    for effect in list {
        match effect {
            Effect::Reveal => unsafe { let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE); },
            Effect::Sound(kind) if with_ui(|ui| ui.sound) == Some(true) => sound::play(kind),
            Effect::Sound(_) => {}
        }
    }
}

fn command(hwnd: HWND, id: usize) {
    match id {
        tray::SEND | tray::DONGLE | tray::RENAME | tray::HW_BA_BETA if with_ui(|ui| ui.busy_with_selection_or_transfer()) == Some(true) => {
            unsafe { let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE); }
        }
        tray::SHOW_HIDE => unsafe {
            let show = if IsWindowVisible(hwnd).as_bool() { SW_HIDE } else { SW_SHOWNOACTIVATE };
            let _ = ShowWindow(hwnd, show);
        },
        tray::OPEN => {
            if let Some(dir) = with_ui(|ui| ui.save_dir.clone()) { autostart::open_folder(dir.path()); }
        }
        tray::SEND => {
            if let Some((picker_open, tx, title, all_files)) = with_ui(|ui| {
                let t = ui.island.strings();
                (ui.picker_open.clone(), ui.picked_tx.clone(), t.picker_title, t.picker_all_files)
            }) && picker_open.compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire).is_ok()
            {
                std::thread::spawn(move || {
                    struct PickerGuard(Arc<AtomicBool>);
                    impl Drop for PickerGuard {
                        fn drop(&mut self) {
                            self.0.store(false, Ordering::Release);
                        }
                    }
                    let _guard = PickerGuard(picker_open);
                    let files = autostart::pick_files_to_send(title, all_files);
                    if !files.is_empty() {
                        let _ = tx.send(Ok(files));
                    }
                });
            }
        }
        tray::AUTOSTART => {
            let result = std::env::current_exe().map_err(win_ui::Error::from)
                .and_then(|exe| autostart::set_enabled(!autostart::is_enabled(), &exe));
            if let Err(e) = result { log::error!("Auto-start: {e}"); }
        }
        tray::SOUND => { with_ui(|ui| ui.sound = !ui.sound); }
        tray::HW_BA_BETA => {
            if let Some(on) = with_ui(|ui| {
                ui.hw_block_ack_beta = !ui.hw_block_ack_beta;
                // 작업자가 동글을 다시 열면서 드라이버 opt-in을 적용한다.
                let _ = ui.cmds.send(WorkerCmd::SetHwBlockAckBeta(ui.hw_block_ack_beta));
                if !matches!(ui.island.link, Link::Ready) {
                    ui.island.hw_ba_beta = ui.hw_block_ack_beta;
                }
                ui.tray.tooltip(&ui.island.tooltip());
                ui.hw_block_ack_beta
            }) {
                // 저장에 실패해도 이번 실행에서는 고른 값을 쓴다 (언어 설정과 같은 방식).
                if let Err(e) = prefs::save_hw_block_ack_beta(on) {
                    log::warn!("Could not persist hw_block_ack_beta: {e}");
                }
                log::info!("Setting hw_block_ack_beta: {on}");
            }
        }
        tray::DONGLE => {
            if let Some(list) = with_ui(|ui| {
                let now = Instant::now();
                ui.last_dongle_poll = now;
                let fx = ui.island.open_dongle_settings(ui.ble_wakeup, now);
                if ui.active_dongle_op.is_some() {
                    ui.island.set_dongle_notice(ui.island.strings().dongle_busy, true);
                } else {
                    ui.spawn_dongle_scan(None);
                }
                fx
            }) {
                effects(hwnd, list);
            }
        }
        tray::RENAME => {
            if let Some((rename_open, tx, current, title, prompt, ok_label, cancel_label)) = with_ui(|ui| {
                let t = ui.island.strings();
                (
                    ui.rename_open.clone(),
                    ui.renamed_tx.clone(),
                    ui.island.name.clone(),
                    t.rename_title,
                    t.rename_prompt,
                    t.rename_ok,
                    t.rename_cancel,
                )
            }) && rename_open.compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire).is_ok()
            {
                std::thread::spawn(move || {
                    struct RenameGuard(Arc<AtomicBool>);
                    impl Drop for RenameGuard {
                        fn drop(&mut self) {
                            self.0.store(false, Ordering::Release);
                        }
                    }
                    let _guard = RenameGuard(rename_open);
                    if let Some(new_name) = autostart::prompt_text_input(title, prompt, &current, ok_label, cancel_label) {
                        let _ = tx.send(new_name);
                    }
                });
            }
        }
        tray::EXIT => unsafe { let _ = PostMessageW(Some(hwnd), WM_CLOSE, WPARAM(0), LPARAM(0)); },
        _ => {
            if let Some(pref) = tray::lang_choice(id) {
                // 저장에 실패해도 이번 실행에서는 고른 언어를 쓴다 (기기 이름 변경과 같은 방식).
                if let Err(e) = pref.save() {
                    log::warn!("Could not persist language preference: {e}");
                }
                let lang = pref.resolve(Lang::detect);
                log::info!("Language setting: {} (showing {})", pref.code(), lang.code());
                with_ui(|ui| ui.set_language(hwnd, pref, lang));
            }
        }
    }
}

type PeerSnapshot = (std::net::Ipv6Addr, u16, Option<[u8; 32]>);

/// 마우스 클릭과 Esc 키가 공유하는 버튼 동작.
fn on_click(hwnd: HWND, clicked: Option<Button>, pressed_peer: Option<PeerSnapshot>) {
    match clicked {
        Some(Button::Accept | Button::Decline) => {
            if let Some(list) = with_ui(|ui| ui.respond(clicked == Some(Button::Accept))) { effects(hwnd, list); }
        }
        Some(Button::Hide) => unsafe { let _ = ShowWindow(hwnd, SW_HIDE); },
        Some(Button::OpenSendPicker) => command(hwnd, tray::SEND),
        Some(Button::OpenFolder) => command(hwnd, tray::OPEN),
        Some(Button::OpenUrl) => {
            if let Some(Some(url)) = with_ui(|ui| match &ui.island.view {
                View::ItemCompleted { is_url: true, value, .. } => Some(value.clone()),
                _ => None,
            }) {
                std::thread::spawn(move || {
                    let _ = autostart::open_http_url(&url);
                });
            }
        }
        Some(Button::CancelUpload) => {
            if let Some(list) = with_ui(|ui| {
                if let Some(cancel) = &ui.cancel { cancel.store(true, Ordering::SeqCst); }
                ui.island.cancel_upload(Instant::now())
            }) {
                effects(hwnd, list);
            }
        }
        Some(Button::Dismiss) => {
            if let Some(list) = with_ui(|ui| ui.island.dismiss(Instant::now())) {
                effects(hwnd, list);
            }
        }
        Some(Button::PeerNextPage) => {
            with_ui(|ui| ui.island.next_peer_page());
        }
        Some(Button::SendPeer(idx)) => {
            if let Some(list) = with_ui(|ui| {
                let picked = match &ui.island.view {
                    View::SendPick { files, peers } => peers.get(idx).cloned().and_then(|p| {
                        // 버튼을 누른 시점의 엔드포인트·인증서 지문이 그대로인 경우에만 전송한다 (R4-ENG-B1).
                        let matches_pressed = pressed_peer == Some((p.ip, p.port, p.cert_sha256));
                        matches_pressed.then(|| (p, files.clone()))
                    }),
                    _ => None,
                };
                if let Some((peer, paths)) = picked {
                    let Some(session) = ui.cancel.clone() else { return Vec::new() };
                    let peer_name = peer.display_name();
                    log::info!("Sending {} file(s) to peer {} ([{}]:{})", paths.len(), peer_name, peer.ip, peer.port);
                    let icon_jpeg = None;
                    let cancel = Arc::new(AtomicBool::new(false));
                    ui.send_cancel = cancel.clone();
                    let _ = ui.cmds.send(WorkerCmd::SendFiles { session, peer, paths, icon_jpeg, cancel });
                    ui.island.set_view(
                        View::Sending {
                            peer_name,
                            waiting_accept: true,
                            bytes: 0,
                            kbps: 0.0,
                            total: None,
                        },
                        Instant::now(),
                    )
                } else {
                    Vec::new()
                }
            }) {
                effects(hwnd, list);
            }
        }
        Some(Button::CancelSend) => {
            if let Some(list) = with_ui(|ui| {
                ui.send_cancel.store(true, Ordering::SeqCst);
                let _ = ui.cmds.send(WorkerCmd::CancelSend);
                let _ = ui.cmds.send(WorkerCmd::StopBrowse);
                ui.island.cancel_send(Instant::now())
            }) {
                effects(hwnd, list);
            }
        }
        Some(Button::DongleClose) => {
            if let Some(list) = with_ui(|ui| ui.island.close_dongle_settings(Instant::now())) {
                effects(hwnd, list);
            }
        }
        Some(Button::DongleRefresh) => {
            with_ui(|ui| {
                if ui.active_dongle_op.is_some() || ui.scan_pending { return; }
                let t = ui.island.strings();
                ui.island.set_dongle_notice(t.notice_rescanning, false);
                ui.spawn_dongle_scan(Some(t.notice_refreshed.into()));
            });
        }
        Some(Button::DongleNextPage) => {
            with_ui(|ui| {
                if let View::DongleSettings { dongles, busy: false, .. } = &ui.island.view {
                    let pages = dongles.len().div_ceil(crate::model::DONGLE_ROWS).max(1);
                    ui.island.dongle_page = (ui.island.dongle_page + 1) % pages;
                }
            });
        }
        Some(Button::DongleReconnect) => {
            with_ui(|ui| {
                if ui.active_dongle_op.is_some() { return; }
                let t = ui.island.strings();
                let _ = ui.cmds.send(WorkerCmd::Reconnect);
                ui.island.set_dongle_notice(t.notice_reconnecting, false);
                ui.spawn_dongle_scan(Some(t.notice_reconnect_sent.into()));
            });
        }
        Some(Button::DongleToggleBle) => {
            with_ui(|ui| {
                if ui.active_dongle_op.is_some() { return; }
                ui.ble_wakeup = !ui.ble_wakeup;
                ui.island.set_dongle_ble(ui.ble_wakeup);
                let t = ui.island.strings();
                let msg = if ui.ble_wakeup { t.notice_ble_on } else { t.notice_ble_off };
                ui.island.set_dongle_notice(msg, false);
                let _ = ui.cmds.send(WorkerCmd::SetBleWakeup(ui.ble_wakeup));
            });
        }
        Some(Button::DongleAction(idx, action)) => {
            with_ui(|ui| {
                if ui.active_dongle_op.is_some() {
                    return;
                }
                let entry = match &ui.island.view {
                    View::DongleSettings { dongles, .. } => dongles.get(idx).cloned(),
                    _ => None,
                };
                let Some(entry) = entry else { return };
                let tx = ui.dongle_tx.clone();
                let lang = ui.island.lang;
                let t = strings(lang);
                // The mouse-up hit test rechecks this device and action against the current page.
                ui.next_dongle_op = ui.next_dongle_op.wrapping_add(1);
                let generation = ui.next_dongle_op;
                ui.active_dongle_op = Some(generation);
                ui.waiting_for_wifi = None;
                ui.island.set_dongle_notice(match action {
                    dongle::RowAction::SwitchMode => t.notice_mode_switching,
                    dongle::RowAction::RestoreWifi => t.notice_restoring,
                    dongle::RowAction::SetUpWinUsb => t.notice_installing,
                }, true);
                let cmds = ui.cmds.clone();
                std::thread::spawn(move || {
                    let result = worker::while_paused(&cmds, || match action {
                        dongle::RowAction::SwitchMode => {
                            dongle::eject_driver_cd(&entry).map_err(|e| {
                                log::warn!("Driver-CD eject failed: {e}");
                                t.notice_mode_switch_failed.to_owned()
                            })?;
                            Ok(dongle::wait_after_mode_switch(&entry, Duration::from_secs(12)))
                        }
                        dongle::RowAction::RestoreWifi => dongle::switch_to_standard_wifi(&entry)
                            .map_err(|code| t.fmt_driver_exit_error(code, true)),
                        dongle::RowAction::SetUpWinUsb => dongle::switch_to_winusb(&entry)
                            .map_err(|code| t.fmt_driver_exit_error(code, false)),
                    });
                    let ejected = (action == dongle::RowAction::SwitchMode && matches!(result, Ok(Ok(_)))).then_some(entry);
                    let (dongles, notice) = match result {
                        Ok(Ok((outcome, dongles))) => {
                            let confirmed = outcome == dongle::SwitchOutcome::Confirmed;
                            let notice = match (action, confirmed) {
                                (dongle::RowAction::SwitchMode, true) => t.notice_mode_switched,
                                (dongle::RowAction::SwitchMode, false) => t.notice_mode_delayed,
                                (dongle::RowAction::RestoreWifi, true) => t.notice_restored,
                                (dongle::RowAction::RestoreWifi, false) => t.notice_restore_delayed,
                                (dongle::RowAction::SetUpWinUsb, true) => t.notice_installed,
                                (dongle::RowAction::SetUpWinUsb, false) => t.notice_install_delayed,
                            };
                            (dongles, notice.into())
                        }
                        Ok(Err(msg)) => (dongle::scan_dongles(), msg),
                        Err(()) => (dongle::scan_dongles(), t.notice_pause_failed.to_owned()),
                    };
                    let _ = tx.send(DongleTaskResult { dongles, notice: Some(notice), generation, ejected });
                });
            });
        }
        None => {}
    }
}

fn popup(hwnd: HWND, pos: POINT) {
    let visible = unsafe { IsWindowVisible(hwnd) }.as_bool();
    let Some((state, lang)) = with_ui(|ui| {
        (tray::MenuState {
            visible,
            sound: ui.sound,
            hw_ba_beta: ui.hw_block_ack_beta,
            can_start: !ui.busy_with_selection_or_transfer(),
            lang: ui.lang_pref,
        }, ui.island.lang)
    }) else { return };
    // TrackPopupMenu runs a nested message loop. Release the UI borrow first.
    match tray::menu(hwnd, pos, state, strings(lang)) {
        Ok(id) => command(hwnd, id),
        Err(e) => log::warn!("Tray menu: {e}"),
    }
}

fn coords(lp: LPARAM) -> POINT {
    POINT { x: lp.0 as i16 as i32, y: (lp.0 >> 16) as i16 as i32 }
}

fn dpi_scale(dpi: u32) -> f32 {
    if dpi == 0 { 1.0 } else { (dpi as f32 / 96.0).clamp(0.75, 5.0) }
}

fn monitor_info(monitor: HMONITOR) -> Option<MONITORINFO> {
    let mut info = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
    unsafe { GetMonitorInfoW(monitor, &mut info) }.as_bool().then_some(info)
}

fn window_monitor(hwnd: HWND) -> Option<MONITORINFO> {
    monitor_info(unsafe { MonitorFromWindow(hwnd, MONITOR_DEFAULTTONEAREST) })
}

fn rect_monitor(rect: RECT) -> Option<MONITORINFO> {
    monitor_info(unsafe { MonitorFromRect(&rect, MONITOR_DEFAULTTONEAREST) })
}

/// 작업 영역(작업 표시줄 제외) 상단 중앙의 창 원점. 음수 좌표의 보조 모니터와 위/왼쪽/오른쪽
/// 작업 표시줄을 그대로 따르며, 창이 작업 영역보다 넓으면 왼쪽 가장자리를 화면 안에 둔다.
fn island_origin(work: RECT, width: i32, top_offset: i32) -> (i32, i32) {
    let available = work.right.saturating_sub(work.left);
    let x = work.left.saturating_add((available.saturating_sub(width) / 2).max(0));
    (x, work.top.saturating_add(top_offset))
}

fn at_monitor_top(point: POINT, screen: RECT) -> bool {
    (screen.left..screen.right).contains(&point.x)
        && (screen.top..=screen.top.saturating_add(3)).contains(&point.y)
}

unsafe extern "system" fn wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_TIMER if wp.0 == FRAME_TIMER => {
            if let Some(list) = with_ui(|ui| ui.frame(hwnd)) { effects(hwnd, list); }
        }
        WM_NCHITTEST => {
            let mut p = coords(lp);
            unsafe { let _ = ScreenToClient(hwnd, &mut p); }
            let hit = with_ui(|ui| {
                let (x, y) = ui.point(p);
                ui.island.mouse = Some((x, y));
                if !ui.island.bar().contains_island(x, y) { HTTRANSPARENT as isize }
                else if ui.island.hit(x, y).is_some() { HTCLIENT as isize }
                else { HTCAPTION as isize }
            });
            return LRESULT(hit.unwrap_or(HTCLIENT as isize));
        }
        WM_LBUTTONDOWN => {
            let pressed = with_ui(|ui| {
                let (x, y) = ui.point(coords(lp));
                ui.island.mouse = Some((x, y));
                ui.island.pressed = ui.island.hit(x, y);
                ui.pressed_peer = match (&ui.island.pressed, &ui.island.view) {
                    (Some(Button::SendPeer(idx)), View::SendPick { peers, .. }) => {
                        peers.get(*idx).map(|p| (p.ip, p.port, p.cert_sha256))
                    }
                    _ => None,
                };
                ui.island.pressed
            }).flatten();
            if pressed.is_some() { unsafe { SetCapture(hwnd); } }
        }
        WM_LBUTTONUP if unsafe { GetCapture() } == hwnd => {
            // ReleaseCapture()는 반환 전에 동기적으로 WM_CAPTURECHANGED를 보내 ui.pressed_peer를
            // 초기화하므로, 클릭된 버튼과 눌린 시점의 피어 스냅샷을 ReleaseCapture() 전에 함께 꺼낸다.
            let (clicked, pressed_peer) = with_ui(|ui| {
                let (x, y) = ui.point(coords(lp));
                ui.island.mouse = Some((x, y));
                let pressed_peer = ui.pressed_peer.take();
                let clicked = ui.island.pressed.take().filter(|b| ui.island.hit(x, y) == Some(*b));
                (clicked, pressed_peer)
            }).unwrap_or((None, None));
            unsafe { let _ = ReleaseCapture(); }
            on_click(hwnd, clicked, pressed_peer);
        }
        WM_DROPFILES => {
            let hdrop = HDROP(wp.0 as *mut _);
            let count = unsafe { DragQueryFileW(hdrop, u32::MAX, None) };
            let paths: Option<Vec<_>> = (0..count).map(|i| {
                let len = unsafe { DragQueryFileW(hdrop, i, None) };
                dropped_path(len, |buf| unsafe { DragQueryFileW(hdrop, i, Some(buf)) })
            }).collect();
            unsafe { DragFinish(hdrop); }
            with_ui(|ui| { let _ = ui.picked_tx.send(paths.ok_or(ui.island.strings().err_send_prepare)); });
        }
        WM_CAPTURECHANGED | WM_CANCELMODE => {
            with_ui(|ui| {
                ui.island.pressed = None;
                ui.pressed_peer = None;
            });
            return unsafe { DefWindowProcW(hwnd, msg, wp, lp) };
        }
        tray::CALLBACK => {
            use windows::Win32::UI::Shell::NIN_SELECT;
            const NIN_KEYSELECT: u32 = NIN_SELECT | 1;
            let version4 = (lp.0 >> 16) == 1;
            match lp.0 as u32 & 0xffff {
                NIN_SELECT | NIN_KEYSELECT if version4 => command(hwnd, tray::SHOW_HIDE),
                WM_CONTEXTMENU if version4 => popup(hwnd, coords(LPARAM(wp.0 as isize))),
                WM_LBUTTONUP if !version4 => command(hwnd, tray::SHOW_HIDE),
                WM_RBUTTONUP if !version4 => popup(hwnd, coords(LPARAM(unsafe { GetMessagePos() } as isize))),
                _ => {}
            }
        }
        WM_DPICHANGED => {
            let new_dpi = (wp.0 & 0xffff) as u32;
            let target = (lp.0 != 0).then(|| unsafe { *(lp.0 as *const RECT) });
            if new_dpi > 0 && let Some(Err(e)) = with_ui(|ui| ui.update_dpi_and_position(hwnd, dpi_scale(new_dpi), target)) {
                log::warn!("Could not apply window DPI: {e}");
            }
        }
        WM_DISPLAYCHANGE | WM_SETTINGCHANGE if msg == WM_DISPLAYCHANGE || wp.0 == SPI_SETWORKAREA.0 as usize => {
            let dpi = unsafe { GetDpiForWindow(hwnd) };
            let scale = dpi_scale(dpi);
            if let Some(Err(e)) = with_ui(|ui| ui.update_dpi_and_position(hwnd, scale, None)) {
                log::warn!("Could not reposition window: {e}");
            }
        }
        // 아일랜드를 클릭해 포커스가 생긴 뒤 Esc: 진행 중인 수신/송신/수락 결정은 건드리지 않고
        // 완료·오류 카드 닫기, 기기 선택/동글 설정 닫기, 대기 바 숨기기만 한다.
        WM_KEYDOWN if wp.0 == usize::from(VK_ESCAPE.0) => {
            let button = with_ui(|ui| {
                ui.island.pressed = None;
                ui.pressed_peer = None;
                ui.island.escape_button()
            }).flatten();
            if button.is_some() {
                if unsafe { GetCapture() } == hwnd { unsafe { let _ = ReleaseCapture(); } }
                on_click(hwnd, button, None);
            }
        }
        WM_COMMAND => command(hwnd, wp.0 & 0xffff),
        WM_CLOSE => REQUESTED_EXIT.set(REQUESTED_EXIT.get().or(Some(0))),
        WM_DESTROY => {
            // During startup failure or normal teardown there is no message loop left to wake.
            if UI.with(|slot| slot.try_borrow().map_or(true, |ui| ui.is_some())) {
                unsafe { PostQuitMessage(REQUESTED_EXIT.get().unwrap_or(0)); }
            }
        }
        _ if msg != 0 && TASKBAR_CREATED.with(|id| *id == msg) => { with_ui(|ui| ui.tray.reset()); }
        _ => return unsafe { DefWindowProcW(hwnd, msg, wp, lp) },
    }
    LRESULT(0)
}

fn clipboard_text(items: &[String]) -> Option<String> {
    // CF_UNICODETEXT ends at the first NUL, even when the allocation contains more text.
    if items.iter().any(|s| s.contains('\0')) { return None; }
    let text = items.iter().map(|s| s.trim()).filter(|s| !s.is_empty()).collect::<Vec<_>>().join("\r\n");
    (!text.is_empty()).then_some(text)
}

fn dropped_path(len: u32, read: impl FnOnce(&mut [u16]) -> u32) -> Option<PathBuf> {
    if !(1..PATHCCH_MAX_CCH).contains(&len) { return None; }
    let mut buf = vec![0; len as usize + 1];
    if read(&mut buf) != len { return None; }
    Some(OsString::from_wide(&buf[..len as usize]).into())
}

fn defer_receipt(view: &View, event: &PipelineEvent) -> bool {
    match event {
        PipelineEvent::Receiver(ReceiverEvent::UploadCompleted(..) | ReceiverEvent::ItemsAccepted(_)) => {
            matches!(view, View::Ask { .. } | View::Sending { .. } | View::SendPick { .. } | View::DongleSettings { busy: true, .. })
                || matches!((view, event), (View::Uploading { .. }, PipelineEvent::Receiver(ReceiverEvent::ItemsAccepted(_))))
        }
        _ => false,
    }
}

fn copy_items(hwnd: HWND, items: &[String]) -> bool {
    let copied = clipboard_text(items).is_some_and(|text| {
        autostart::copy_text_to_clipboard_with_owner(Some(hwnd.0 as isize), &text)
    });
    if !copied { log::warn!("Could not copy received AirDrop items to the clipboard"); }
    copied
}

fn collect_send_files(paths: Vec<PathBuf>, t: &Strings) -> SendSelection {
    fn collect(path: PathBuf, depth: usize, files: &mut Vec<PathBuf>, t: &Strings) -> std::result::Result<(), &'static str> {
        use windows::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT;
        let meta = std::fs::symlink_metadata(&path).map_err(|_| t.err_send_prepare)?;
        if meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT.0 != 0 {
            return Ok(());
        }
        if meta.is_file() {
            if files.len() >= MAX_SEND_FILES { return Err(t.err_too_many_files); }
            files.push(path);
        } else if meta.is_dir() {
            if depth == 0 { return Err(t.err_folder_too_deep); }
            for entry in std::fs::read_dir(path).map_err(|_| t.err_folder_unreadable)? {
                collect(entry.map_err(|_| t.err_folder_unreadable)?.path(), depth - 1, files, t)?;
            }
        }
        Ok(())
    }
    let mut files = Vec::new();
    for path in paths { collect(path, MAX_FOLDER_DEPTH, &mut files, t)?; }
    Ok(files)
}

fn run_window(args: UiArgs) -> std::result::Result<(), Box<dyn std::error::Error>> {
    unsafe {
        if SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2).is_err() {
            let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_SYSTEM_AWARE);
        }
    }
    let _graphics = Gdiplus::startup().ok_or("GDI+ startup failed")?;
    let opts = worker::Options {
        phy: args.phy,
        fw: args.fw,
        init_table: args.init_table,
        name: args.name.unwrap_or_else(preferred_computer_name),
        save_dir: match args.save_dir { Some(p) => SaveDir::new(p), None => SaveDir::default_location() }?,
        ble_wakeup: !args.no_ble,
        hw_block_ack_beta: prefs::load_hw_block_ack_beta(),
    };
    let instance = unsafe { GetModuleHandleW(None)? }.into();
    let class = WNDCLASSW {
        lpfnWndProc: Some(wndproc), hInstance: instance, lpszClassName: CLASS,
        hCursor: unsafe { LoadCursorW(None, IDC_ARROW)? }, ..Default::default()
    };
    if unsafe { RegisterClassW(&class) } == 0 { return Err(Error::from_win32().into()); }
    let scale = dpi_scale(unsafe { GetDpiForSystem() });
    let surface = Surface::new((CANVAS_W * scale).round() as i32, (CANVAS_H * scale).round() as i32)
        .ok_or("Could not create layered surface")?;
    let fonts = Fonts::for_lang(args.lang);
    let window = MainWindow(unsafe { CreateWindowExW(
        WS_EX_LAYERED | WS_EX_TOOLWINDOW | WS_EX_TOPMOST, CLASS, w!("WinDrop"), WS_POPUP,
        (GetSystemMetrics(SM_CXSCREEN) - surface.width) / 2, ((SCREEN_TOP - BAR_TOP) * scale).round() as i32,
        surface.width, surface.height, None, None, Some(instance), None,
    )? });
    let hwnd = window.0;
    unsafe {
        DragAcceptFiles(hwnd, true);
        // 관리자 권한 실행 시에도 일반 탐색기에서 드래그 앤 드롭이 막히지 않도록 허용한다.
        let _ = ChangeWindowMessageFilterEx(hwnd, WM_DROPFILES, MSGFLT_ALLOW, None);
        let _ = ChangeWindowMessageFilterEx(hwnd, WM_COPYDATA, MSGFLT_ALLOW, None);
        let _ = ChangeWindowMessageFilterEx(hwnd, 0x0049 /* WM_COPYGLOBALDATA */, MSGFLT_ALLOW, None);
    }
    let mut tray = tray::Tray::new(hwnd, &fonts).ok_or("Could not create tray icon")?;
    let now = Instant::now();
    let mut island = Island::with_lang(&opts.name, args.lang, now);
    island.hw_ba_beta = opts.hw_block_ack_beta;
    tray.tooltip(&island.tooltip());
    let (ask_tx, asks) = tokio::sync::mpsc::channel(8);
    let (tx, events) = mpsc::channel();
    let (cmd_tx, cmd_rx) = mpsc::channel();
    let (picked_tx, selections) = mpsc::channel::<SendSelection>();
    let (prepared_tx, picked_rx) = mpsc::channel();
    let t = strings(args.lang);
    // A network folder may take seconds to enumerate. Keep the window pumping while it opens.
    std::thread::Builder::new().name("send-selection".into()).spawn(move || {
        for selection in selections {
            let files = selection.and_then(|paths| collect_send_files(paths, t));
            if prepared_tx.send(files).is_err() { break; }
        }
    })?;
    let (renamed_tx, renamed_rx) = mpsc::channel();
    let (dongle_tx, dongle_rx) = mpsc::channel();
    let send_cancel = Arc::new(AtomicBool::new(false));
    let mut ui = Ui {
        island, surface, fonts, scale, tray, save_dir: opts.save_dir.clone(), sound: true,
        lang_pref: args.lang_pref,
        ble_wakeup: opts.ble_wakeup,
        hw_block_ack_beta: opts.hw_block_ack_beta,
        cancel: None, send_cancel, cmds: cmd_tx,
        picker_open: Arc::new(AtomicBool::new(false)), picked_tx, picked_rx,
        rename_open: Arc::new(AtomicBool::new(false)), renamed_tx, renamed_rx,
        dongle_tx, dongle_rx, active_dongle_op: None, next_dongle_op: 1, scan_pending: false, waiting_for_wifi: None, last_dongle_poll: now,
        auto_revealed: false, drag_browsing: false, pressed_peer: None, events, deferred_events: VecDeque::new(), asks, pending: None, last_frame: now,
    };
    let dpi = unsafe { GetDpiForWindow(hwnd) };
    ui.update_dpi_and_position(hwnd, if dpi > 0 { dpi_scale(dpi) } else { scale }, None)?;
    if unsafe { SetTimer(Some(hwnd), FRAME_TIMER, 1000 / 60, None) } == 0 { return Err(Error::from_win32().into()); }
    let stop = Arc::new(AtomicBool::new(false));
    let worker = worker::spawn(opts, ask_tx, tx, cmd_rx, stop.clone())?;
    UI.with(|slot| slot.replace(Some(ui)));
    unsafe { let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE); }
    let mut msg = MSG::default();
    let result = loop {
        match unsafe { GetMessageW(&mut msg, None, 0, 0) }.0 {
            -1 => break Err(Error::from_win32().into()),
            0 if msg.wParam.0 == 0 => break Ok(()),
            0 => break Err("Window rendering failed".into()),
            _ => unsafe { let _ = TranslateMessage(&msg); DispatchMessageW(&msg); }
        }
    };
    stop.store(true, Ordering::SeqCst);
    UI.with(|slot| slot.take());
    drop(window);
    worker::join_on_exit(worker)?;
    result
}

pub fn run(args: UiArgs) -> ExitCode {
    match run_window(args) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => { log::error!("GUI: {e}"); ExitCode::FAILURE }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::strings::Lang;

    #[test]
    fn dpi_scale_handles_missing_fractional_and_high_dpi() {
        for (dpi, scale) in [(0, 1.0), (96, 1.0), (120, 1.25), (144, 1.5), (192, 2.0), (480, 5.0)] {
            assert_eq!(dpi_scale(dpi), scale);
        }
        assert_eq!(dpi_scale(u32::MAX), 5.0);
    }

    #[test]
    fn clipboard_preserves_order_and_rejects_truncated_unicode_text() {
        let items = [" 첫 항목 ", " ", "second 🗂"].map(str::to_owned);
        assert_eq!(clipboard_text(&items).as_deref(), Some("첫 항목\r\nsecond 🗂"));
        assert!(clipboard_text(&["safe".into(), "part\0hidden".into()]).is_none());
        assert!(clipboard_text(&[" ".into()]).is_none());
    }

    #[test]
    fn incomplete_drop_paths_fail_the_whole_selection_without_losing_utf16() {
        let wide = [0x54, 0xD800];
        let path = dropped_path(2, |buf| {
            assert_eq!(buf.len(), 3);
            buf[..2].copy_from_slice(&wide);
            2
        });
        assert_eq!(path, Some(OsString::from_wide(&wide).into()));
        let selection: Option<Vec<_>> = [path, dropped_path(2, |_| 1)].into_iter().collect();
        assert!(selection.is_none());
        for len in [0, PATHCCH_MAX_CCH, u32::MAX] {
            assert!(dropped_path(len, |_| panic!("invalid length reached the reader")).is_none());
        }
    }

    #[test]
    fn direct_and_nested_files_share_one_limit_in_either_order() {
        let temp = tempfile::tempdir().unwrap();
        let dir = temp.path().join("folder");
        std::fs::create_dir(&dir).unwrap();
        std::fs::write(dir.join("child"), []).unwrap();
        let file = temp.path().join("selected");
        std::fs::write(&file, []).unwrap();
        let t = strings(Lang::En);
        assert_eq!(collect_send_files(vec![file.clone(); MAX_SEND_FILES], t).unwrap().len(), MAX_SEND_FILES);
        assert_eq!(collect_send_files(vec![file.clone(); MAX_SEND_FILES + 1], t), Err(t.err_too_many_files));
        let mut mixed = vec![file; MAX_SEND_FILES];
        mixed.push(dir);
        assert_eq!(collect_send_files(mixed.clone(), t), Err(t.err_too_many_files));
        mixed.reverse();
        assert_eq!(collect_send_files(mixed, t), Err(t.err_too_many_files));
    }

    #[test]
    fn selection_accepts_four_folder_levels_and_fails_as_a_batch() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("root");
        let depth_four = root.join("2").join("3").join("4");
        std::fs::create_dir_all(&depth_four).unwrap();
        let file = depth_four.join("content");
        std::fs::write(&file, []).unwrap();
        let t = strings(Lang::En);
        assert_eq!(collect_send_files(vec![root.clone()], t).unwrap(), std::slice::from_ref(&file));
        assert_eq!(collect_send_files(vec![file, temp.path().join("missing")], t), Err(t.err_send_prepare));
        std::fs::create_dir(depth_four.join("5")).unwrap();
        assert_eq!(collect_send_files(vec![root], t), Err(t.err_folder_too_deep));
    }

    #[test]
    fn island_is_centred_in_the_work_area_for_every_taskbar_edge_and_monitor_layout() {
        let rect = |left, top, right, bottom| RECT { left, top, right, bottom };
        // (작업 영역, 창 폭, 기대 원점): 아래·위·왼쪽·오른쪽 작업 표시줄, 음수 좌표 보조 모니터
        for (work, width, expected) in [
            (rect(0, 0, 1920, 1032), 600, (660, 8)),
            (rect(0, 48, 1920, 1080), 600, (660, 56)),
            (rect(62, 0, 1920, 1080), 600, (691, 8)),
            (rect(0, 0, 1858, 1080), 600, (629, 8)),
            (rect(-2560, -360, 0, 1080), 900, (-1730, -352)),
            (rect(-1080, -1920, 0, 0), 900, (-990, -1912)),
            // 작업 영역보다 넓은 창은 왼쪽 가장자리를 화면 안에 둔다
            (rect(-800, 0, 0, 600), 1200, (-800, 8)),
        ] {
            assert_eq!(island_origin(work, width, 8), expected, "{work:?}");
        }
        assert_eq!(island_origin(rect(i32::MIN, 0, i32::MAX, 0), 10, i32::MAX).1, i32::MAX);
    }

    #[test]
    fn hidden_window_reveals_only_at_its_own_monitors_top_edge() {
        let screen = RECT { left: -1600, top: -200, right: 0, bottom: 700 };
        for (x, y, expected) in [(-1600, -200, true), (-1, -197, true), (0, -200, false),
            (-1601, -200, false), (-20, -201, false), (-20, -196, false), (-20, 0, false)] {
            assert_eq!(at_monitor_top(POINT { x, y }, screen), expected);
        }
    }

    #[test]
    fn late_receipts_preserve_the_decision_and_transfer_controls() {
        let items = PipelineEvent::Receiver(ReceiverEvent::ItemsAccepted(vec!["text".into()]));
        let upload_done = PipelineEvent::Receiver(ReceiverEvent::UploadCompleted(Default::default(), Duration::ZERO));
        for view in [
            View::Ask { title: String::new(), summary: String::new() },
            View::SendPick { files: vec![], peers: vec![] },
            View::Sending { peer_name: String::new(), waiting_accept: false, bytes: 1, kbps: 1.0, total: None },
        ] {
            assert!(defer_receipt(&view, &items));
            assert!(defer_receipt(&view, &upload_done));
        }
        let upload = View::Uploading { bytes: 1, kbps: 1.0, total: None };
        assert!(defer_receipt(&upload, &items));
        assert!(!defer_receipt(&upload, &upload_done));
        assert!(!defer_receipt(&View::Idle, &items));
    }
}
