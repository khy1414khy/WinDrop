//! 수신 파이프라인 전용 스레드. 동글이 없으면 UI를 막지 않고 주기적으로 다시 연결을 시도한다.

use std::collections::VecDeque;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, Sender, TryRecvError};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use windrop::pipeline::{AskMode, PeerInfo, PendingAsk, Pipeline, PipelineConfig, PipelineEvent, SendError, TxGating, fmt_mac};
use windrop::persistent_mac;
use awdl_core::{MacAddr, SimPhy};
use radio_phy::RadioPhy;
use windrop::radio::{self, RadioAssets};
use win_ui::SaveDir;

use crate::PhyChoice;

const RETRY_INTERVAL: Duration = Duration::from_secs(5);
const RESET_WINDOW: Duration = Duration::from_secs(5 * 60);
const HEALTHY_SESSION: Duration = Duration::from_secs(60);
const MAX_AUTO_RESETS: usize = 5;

pub struct Options {
    pub phy: PhyChoice,
    pub fw: Option<PathBuf>,
    pub init_table: Option<PathBuf>,
    pub name: String,
    pub save_dir: SaveDir,
    pub ble_wakeup: bool,
    /// 실험적 고속 HW Block Ack (트레이 설정). 지원 드라이버를 열 때만 적용된다.
    pub hw_block_ack_beta: bool,
}

/// 오프라인 사유 분류 (UI가 현재 언어로 표시한다).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OfflineReason {
    NoDongle,
    DriverSwitchPending,
    Reconnecting,
    AutoReset,
    Unstable(Option<String>),
    PipelineStartFailed,
}

pub enum WorkerMsg {
    /// 이 파이프라인의 수신 취소 요청. 작업자가 취소 처리를 마치면 false로 되돌린다.
    Ready(Arc<AtomicBool>, bool),
    /// 하드웨어를 열 수 없음 (UI는 현재 언어의 오프라인 문구로 계속 실행).
    Offline(OfflineReason),
    Event(PipelineEvent),
}

pub enum WorkerCmd {
    StartBrowse,
    StopBrowse,
    SendFiles {
        session: Arc<AtomicBool>,
        peer: PeerInfo,
        paths: Vec<PathBuf>,
        icon_jpeg: Option<Vec<u8>>,
        cancel: Arc<AtomicBool>,
    },
    /// 진행 중인 역방향 송신을 즉시 취소한다.
    CancelSend,
    /// 드라이버 변경/복귀를 위해 USB 핸들을 즉시 닫고 일시 정지한다.
    Pause(Sender<()>),
    /// 설정 작업이 끝나면 해당 작업의 일시 정지를 해제한다.
    Resume,
    /// 설정 작업이 없을 때 동글을 즉시 다시 연다.
    Reconnect,
    /// BLE 자동 깨우기 설정을 바꾸고 파이프라인을 재시작한다.
    SetBleWakeup(bool),
    /// 실험적 고속 HW Block Ack 설정을 바꾸고 동글을 다시 연다.
    SetHwBlockAckBeta(bool),
    /// AirDrop에 표시할 PC 이름을 바꾸고 파이프라인을 재시작한다.
    SetName(String),
}

pub fn spawn(
    opts: Options,
    ask_tx: tokio::sync::mpsc::Sender<PendingAsk>,
    tx: Sender<WorkerMsg>,
    cmds: Receiver<WorkerCmd>,
    stop: Arc<AtomicBool>,
) -> std::io::Result<JoinHandle<()>> {
    std::thread::Builder::new()
        .name("airdrop-pipeline".into())
        .spawn(move || run(opts, ask_tx, tx, cmds, stop, open_phy))
}

pub fn join_on_exit(worker: JoinHandle<()>) -> Result<(), &'static str> {
    join_with_timeout(worker, Duration::from_secs(5))
}

fn join_with_timeout(worker: JoinHandle<()>, timeout: Duration) -> Result<(), &'static str> {
    let (tx, done) = std::sync::mpsc::channel();
    std::thread::Builder::new().name("airdrop-worker-join".into()).spawn(move || {
        let _ = tx.send(worker.join().is_ok());
    }).map_err(|_| "Could not start receiver shutdown monitor")?;
    match done.recv_timeout(timeout) {
        Ok(true) => Ok(()),
        Ok(false) | Err(RecvTimeoutError::Disconnected) => Err("Receiver worker panicked"),
        Err(RecvTimeoutError::Timeout) => Err("Receiver worker shutdown timed out"),
    }
}

/// Run on the settings task thread. Only the worker can acknowledge release of its PHY.
pub fn while_paused<T>(cmds: &Sender<WorkerCmd>, task: impl FnOnce() -> T) -> Result<T, ()> {
    let (ack, released) = std::sync::mpsc::channel();
    cmds.send(WorkerCmd::Pause(ack)).map_err(|_| ())?;
    struct Resume<'a>(&'a Sender<WorkerCmd>);
    impl Drop for Resume<'_> {
        fn drop(&mut self) { let _ = self.0.send(WorkerCmd::Resume); }
    }
    let _resume = Resume(cmds);
    released.recv_timeout(Duration::from_secs(30)).map_err(|_| ())?;
    Ok(task())
}

type OpenedPhy = (Box<dyn RadioPhy>, Option<MacAddr>, Option<SimPhy>);

/// Try each WinUSB-bound WLAN function of this family. A busy or unplugged peer must not hide another dongle.
fn open_bound<T>(
    entries: &[crate::dongle::DongleEntry],
    choice: PhyChoice,
    mut open: impl FnMut(&crate::dongle::DongleEntry) -> Result<T, String>,
) -> Result<T, String> {
    let mut last_error = format!("No supported WinUSB-bound dongle for {choice:?}");
    for entry in entries.iter().filter(|d| d.is_supported() && d.driver_mode == crate::dongle::DriverMode::WinUsb
        && choice.family().is_none_or(|family| windrop::chipset_db::lookup(d.vid, d.pid).is_some_and(|c| c.family == family))) {
        match open(entry) {
            Ok(phy) => return Ok(phy),
            Err(e) => last_error = format!("{}: {e}", entry.instance_id),
        }
    }
    Err(last_error)
}

fn open_phy(opts: &Options) -> Result<OpenedPhy, String> {
    if opts.phy == PhyChoice::Sim {
        let (local, peer) = SimPhy::pair();
        return Ok((Box::new(local), None, Some(peer)));
    }
    let entries = crate::dongle::scan_dongles_setupapi();
    let assets = RadioAssets {
        firmware: opts.fw.as_deref(), init_table: opts.init_table.as_deref(),
        hw_ba_beta: opts.hw_block_ack_beta, ..Default::default()
    };
    open_bound(&entries, opts.phy, |entry| {
        let (info, iface) = crate::dongle::usb_target(entry).ok_or("WLAN interface disappeared")?;
        let radio = radio::open(info, Some(iface), &assets)?;
        log::info!("{} ready on {}", radio.driver, entry.vid_pid());
        Ok((radio.phy, radio.mac, None))
    })
}

#[derive(Default)]
struct ResetHistory {
    resets: VecDeque<Instant>,
    last_err: Option<String>,
}

impl ResetHistory {
    fn finish_session(&mut self, ready_at: Instant, stopped_at: Instant) {
        if stopped_at.duration_since(ready_at) > HEALTHY_SESSION {
            self.resets.clear();
        } else {
            self.resets.retain(|time| stopped_at.duration_since(*time) < RESET_WINDOW);
        }
        if self.resets.is_empty() {
            self.last_err = None;
        }
    }

    fn record(&mut self, stopped_at: Instant, error: Option<String>) -> Result<Duration, OfflineReason> {
        self.resets.push_back(stopped_at);
        if error.is_some() {
            self.last_err = error;
        }
        let count = self.resets.len();
        if count > MAX_AUTO_RESETS {
            return Err(OfflineReason::Unstable(self.last_err.take()));
        }
        let delay = Duration::from_millis(1500) * (1 << (count - 1));
        Ok(delay.min(Duration::from_secs(30)))
    }
}

fn run(
    mut opts: Options,
    ask_tx: tokio::sync::mpsc::Sender<PendingAsk>,
    tx: Sender<WorkerMsg>,
    cmds: Receiver<WorkerCmd>,
    stop: Arc<AtomicBool>,
    mut open: impl FnMut(&Options) -> Result<OpenedPhy, String>,
) {
    let mut last_error = String::new();
    let mut pauses = 0usize;
    let mut browsing = false;
    let mut history = ResetHistory::default();
    // None이면 수동 재연결을 기다린다.
    let mut retry_at = Some(Instant::now());

    while !stop.load(Ordering::SeqCst) {
        // USB를 다시 열기 전에 이미 도착한 일시 정지와 설정 변경도 처리한다.
        while !stop.load(Ordering::SeqCst) {
            let poll = Duration::from_millis(100);
            let wait = match retry_at {
                Some(at) if pauses == 0 => at.saturating_duration_since(Instant::now()).min(poll),
                _ => poll,
            };
            match cmds.recv_timeout(wait) {
                Ok(WorkerCmd::Reconnect) => {
                    if retry_at.is_none() {
                        let _ = tx.send(WorkerMsg::Offline(OfflineReason::Reconnecting));
                    }
                    history = ResetHistory::default();
                    retry_at = Some(Instant::now());
                    last_error.clear();
                }
                Ok(WorkerCmd::Resume) => {
                    pauses = pauses.saturating_sub(1);
                    if retry_at.is_some() {
                        retry_at = Some(Instant::now());
                    }
                    last_error.clear();
                }
                Ok(WorkerCmd::SetBleWakeup(on)) => {
                    opts.ble_wakeup = on;
                }
                Ok(WorkerCmd::SetHwBlockAckBeta(on)) => {
                    opts.hw_block_ack_beta = on;
                }
                Ok(WorkerCmd::SetName(name)) => {
                    opts.name = name;
                }
                Ok(WorkerCmd::Pause(ack)) => {
                    pauses += 1;
                    let _ = ack.send(());
                    if retry_at.is_some() {
                        let _ = tx.send(WorkerMsg::Offline(OfflineReason::DriverSwitchPending));
                    }
                }
                Ok(WorkerCmd::StartBrowse) => browsing = true,
                Ok(WorkerCmd::StopBrowse) => browsing = false,
                Ok(WorkerCmd::SendFiles { cancel, .. }) => {
                    browsing = false;
                    let reason = if cancel.load(Ordering::SeqCst) { SendError::Cancelled } else { SendError::EngineStopped };
                    let _ = tx.send(WorkerMsg::Event(PipelineEvent::SendFailed(reason)));
                }
                Err(RecvTimeoutError::Disconnected) => return,
                Err(RecvTimeoutError::Timeout) if pauses == 0 && retry_at.is_some_and(|at| Instant::now() >= at) => break,
                Ok(WorkerCmd::CancelSend) | Err(RecvTimeoutError::Timeout) => {}
            }
        }
        if stop.load(Ordering::SeqCst) {
            return;
        }

        let (phy, hw_mac, _sim_peer) = match open(&opts) {
            Ok(opened) => {
                last_error.clear();
                opened
            }
            Err(e) => {
                if e != last_error {
                    log::warn!("{e}");
                    let _ = tx.send(WorkerMsg::Offline(OfflineReason::NoDongle));
                    last_error = e;
                }
                retry_at = Some(Instant::now() + RETRY_INTERVAL);
                continue;
            }
        };
        if stop.load(Ordering::SeqCst) {
            return;
        }

        let mac = hw_mac.unwrap_or_else(persistent_mac);
        let mut config = PipelineConfig::new(mac, opts.name.clone(), opts.save_dir.clone());
        config.ble_wakeup = opts.ble_wakeup;
        config.tx_gating = match opts.phy {
            PhyChoice::Auto | PhyChoice::Hardware(_) => TxGating::AvailabilityWindow,
            PhyChoice::Sim => TxGating::Always,
        };
        config.ask_mode = AskMode::Channel(ask_tx.clone());
        log::info!("Name \"{}\" (host {}), MAC {}, save_dir {}", config.computer_name, config.hostname, fmt_mac(&mac), config.save_dir.path().display());

        let pipeline = match Pipeline::start(phy, config) {
            Ok(p) => p,
            Err(e) => {
                log::error!("Pipeline start failed: {e}");
                let _ = tx.send(WorkerMsg::Offline(OfflineReason::PipelineStartFailed));
                retry_at = Some(Instant::now() + RETRY_INTERVAL);
                continue;
            }
        };
        log::info!("Listening on [{}]:8770", pipeline.link_local());
        if browsing {
            pipeline.set_browsing(true);
        }
        let ready_at = Instant::now();
        let session = Arc::new(AtomicBool::new(false));
        if tx.send(WorkerMsg::Ready(session.clone(), opts.hw_block_ack_beta)).is_err() {
            return;
        }

        let mut pause_ack = None;
        let mut user_reconnect = false;
        let mut commands_closed = false;
        let mut send_tasks = Vec::<tokio::task::JoinHandle<()>>::new();
        let mut session_error = None;
        let mut forward_event = |event| {
            if let PipelineEvent::EngineStopped(Some(err)) = &event {
                session_error = Some(err.clone());
            }
            tx.send(WorkerMsg::Event(event)).is_ok()
        };
        'events: while !stop.load(Ordering::SeqCst) && pipeline.is_running() {
            if session.swap(false, Ordering::SeqCst) {
                pipeline.cancel_upload();
            }
            loop {
                let cmd = match cmds.try_recv() {
                    Ok(cmd) => cmd,
                    Err(TryRecvError::Empty) => break,
                    Err(TryRecvError::Disconnected) => {
                        commands_closed = true;
                        break 'events;
                    }
                };
                match cmd {
                    WorkerCmd::StartBrowse | WorkerCmd::StopBrowse => {
                        browsing = matches!(cmd, WorkerCmd::StartBrowse);
                        pipeline.set_browsing(browsing);
                    }
                    WorkerCmd::SendFiles { session: requested, peer, paths, icon_jpeg, cancel } => {
                        // 이 요청의 화면은 이전 Offline에서 이미 종료되었다.
                        if !Arc::ptr_eq(&requested, &session) { continue; }
                        browsing = false;
                        pipeline.set_browsing(false);
                        send_tasks.retain(|task| !task.is_finished());
                        if let Some(task) = pipeline.send_files_tracked(peer, paths, icon_jpeg, cancel) {
                            send_tasks.push(task);
                        }
                    }
                    WorkerCmd::CancelSend => pipeline.cancel_send(),
                    WorkerCmd::Pause(ack) => {
                        pause_ack = Some(ack);
                        break 'events;
                    }
                    WorkerCmd::Resume => {}
                    WorkerCmd::Reconnect => {
                        history = ResetHistory::default();
                        user_reconnect = true;
                        break 'events;
                    }
                    WorkerCmd::SetBleWakeup(on) => {
                        if opts.ble_wakeup != on {
                            opts.ble_wakeup = on;
                            user_reconnect = true;
                            break 'events;
                        }
                    }
                    WorkerCmd::SetHwBlockAckBeta(on) => {
                        if opts.hw_block_ack_beta != on {
                            log::info!("High-speed HW Block Ack (beta): {}", if on { "on" } else { "off" });
                            opts.hw_block_ack_beta = on;
                            user_reconnect = true;
                            break 'events;
                        }
                    }
                    WorkerCmd::SetName(name) => {
                        if opts.name != name {
                            log::info!("Changing AirDrop display name: \"{}\" -> \"{name}\"", opts.name);
                            opts.name = name;
                            user_reconnect = true;
                            break 'events;
                        }
                    }
                }
            }
            let Ok(event) = pipeline.events().recv_timeout(Duration::from_millis(50)) else { continue };
            log::debug!("{event:?}");
            if !forward_event(event) {
                let _ = pipeline.stop();
                return;
            }
        }
        let stopped_at = Instant::now();
        history.finish_session(ready_at, stopped_at);
        pipeline.cancel_send();
        // Keep reading the bounded queue until send tasks can no longer publish an event.
        while !stop.load(Ordering::SeqCst) && send_tasks.iter().any(|task| !task.is_finished()) {
            if let Ok(event) = pipeline.events().recv_timeout(Duration::from_millis(50))
                && !forward_event(event)
            {
                return;
            }
        }
        while let Ok(event) = pipeline.events().try_recv() {
            let _ = forward_event(event);
        }
        // stop()이 mDNS goodbye를 보내고 엔진과 USB 핸들을 정리한다.
        match pipeline.stop() {
            Ok(stats) => log::info!("Stopped: {stats:?}"),
            Err(e) => log::warn!("Stop error: {e}"),
        }
        if commands_closed || stop.load(Ordering::SeqCst) {
            break;
        }
        if let Some(ack) = pause_ack {
            pauses = 1;
            let _ = ack.send(());
            let _ = tx.send(WorkerMsg::Offline(OfflineReason::DriverSwitchPending));
            continue;
        }
        if user_reconnect {
            let _ = tx.send(WorkerMsg::Offline(OfflineReason::Reconnecting));
            retry_at = Some(Instant::now() + Duration::from_millis(300));
            continue;
        }
        if opts.phy == PhyChoice::Sim { break; }
        match history.record(stopped_at, session_error) {
            Ok(delay) => {
                log::warn!("Pipeline stopped unexpectedly; auto-resetting dongle in {delay:?}");
                let _ = tx.send(WorkerMsg::Offline(OfflineReason::AutoReset));
                retry_at = Some(Instant::now() + delay);
            }
            Err(reason) => {
                log::warn!("Dongle unstable after repeated resets; waiting for manual reconnect: {reason:?}");
                let _ = tx.send(WorkerMsg::Offline(reason));
                retry_at = None;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;

    const TIMEOUT: Duration = Duration::from_secs(5);

    fn send_request(session: Arc<AtomicBool>, cancelled: bool) -> WorkerCmd {
        let peer = PeerInfo { id: "peer".into(), ip: std::net::Ipv6Addr::LOCALHOST, port: 8770,
            computer_name: None, model_name: None, discoverable: true, cert_sha256: None };
        WorkerCmd::SendFiles {
            session, peer, paths: vec!["file".into()], icon_jpeg: None, cancel: Arc::new(AtomicBool::new(cancelled)),
        }
    }

    fn test_worker(
        phy: PhyChoice,
        cmds: Receiver<WorkerCmd>,
        open: impl FnMut(&Options) -> Result<OpenedPhy, String> + Send + 'static,
    ) -> (Receiver<WorkerMsg>, JoinHandle<()>) {
        let (tx, events) = mpsc::channel();
        let worker = std::thread::spawn(move || {
            let temp = tempfile::tempdir().unwrap();
            let opts = Options { phy, fw: None, init_table: None, name: "test".into(),
                save_dir: SaveDir::new(temp.path()).unwrap(), ble_wakeup: false, hw_block_ack_beta: false };
            let (ask, _requests) = tokio::sync::mpsc::channel(1);
            run(opts, ask, tx, cmds, Arc::new(AtomicBool::new(false)), open);
        });
        (events, worker)
    }

    #[test]
    fn reset_backoff_stops_at_the_sixth_failure_and_keeps_the_last_error() {
        let start = Instant::now();
        let mut history = ResetHistory::default();
        for (index, millis) in [1500, 3000, 6000, 12000, 24000].into_iter().enumerate() {
            let at = start + Duration::from_secs(index as u64);
            history.finish_session(at, at);
            assert_eq!(history.record(at, Some(index.to_string())), Ok(Duration::from_millis(millis)));
        }
        let at = start + Duration::from_secs(5);
        history.finish_session(at, at);
        assert_eq!(history.record(at, None), Err(OfflineReason::Unstable(Some("4".into()))));
    }

    #[test]
    fn reset_history_expires_after_five_minutes_or_a_healthy_session() {
        let start = Instant::now();
        let mut history = ResetHistory::default();
        history.record(start, None).unwrap();
        let at = start + HEALTHY_SESSION;
        history.finish_session(start, at);
        assert_eq!(history.record(at, None), Ok(Duration::from_secs(3)));
        let at = start + RESET_WINDOW;
        history.finish_session(at, at);
        assert_eq!(history.record(at, None), Ok(Duration::from_secs(3)));
        let healthy_end = at + HEALTHY_SESSION + Duration::from_millis(1);
        history.finish_session(at, healthy_end);
        assert_eq!(history.record(healthy_end, None), Ok(Duration::from_millis(1500)));
    }

    #[test]
    fn unstable_worker_waits_for_reconnect_and_restarts_with_a_fresh_budget() {
        let (commands, rx) = mpsc::channel();
        let (events, worker) = test_worker(PhyChoice::Auto, rx, |_| {
            let (phy, peer) = SimPhy::pair();
            drop(peer);
            Ok((Box::new(phy), Some([2, 1, 2, 3, 4, 5]), None))
        });
        let wait = || events.recv_timeout(TIMEOUT).unwrap();
        let failure = || {
            let mut engine_error = None;
            loop {
                match wait() {
                    WorkerMsg::Event(PipelineEvent::EngineStopped(err)) => engine_error = err,
                    WorkerMsg::Offline(reason) => return (reason, engine_error),
                    _ => {}
                }
            }
        };
        for _ in 0..MAX_AUTO_RESETS {
            assert_eq!(failure().0, OfflineReason::AutoReset);
            // 설정 작업 후 즉시 다시 여는 기존 경로를 사용해 백오프 대기를 건너뛴다.
            while_paused(&commands, || {
                assert!(matches!(wait(), WorkerMsg::Offline(OfflineReason::DriverSwitchPending)));
            }).unwrap();
        }
        let (reason, engine_error) = failure();
        assert!(engine_error.is_some());
        assert_eq!(reason, OfflineReason::Unstable(engine_error));
        while_paused(&commands, || {}).unwrap();
        commands.send(WorkerCmd::SetName("changed".into())).unwrap();
        assert!(matches!(events.recv_timeout(Duration::from_millis(250)), Err(RecvTimeoutError::Timeout)));
        commands.send(WorkerCmd::Reconnect).unwrap();
        assert!(matches!(wait(), WorkerMsg::Offline(OfflineReason::Reconnecting)));
        assert_eq!(failure().0, OfflineReason::AutoReset);
        drop(commands);
        worker.join().unwrap();
    }

    #[test]
    fn helper_waits_for_release_and_resumes_after_every_result() {
        for result in [Ok(true), Ok(false), Err(crate::strings::helper_exit::UAC_CANCELLED)] {
            let (cmd, rx) = mpsc::channel();
            let (called, seen) = mpsc::channel();
            let task = std::thread::spawn(move || while_paused(&cmd, || {
                called.send(()).unwrap();
                result
            }));
            let WorkerCmd::Pause(ack) = rx.recv().unwrap() else { panic!("expected Pause"); };
            assert!(matches!(seen.try_recv(), Err(mpsc::TryRecvError::Empty)));
            ack.send(()).unwrap();
            seen.recv().unwrap();
            assert!(matches!(rx.recv().unwrap(), WorkerCmd::Resume));
            assert_eq!(task.join().unwrap(), Ok(result));
        }
    }

    #[test]
    fn offline_worker_acknowledges_pause_and_retries_after_resume() {
        let (commands, rx) = mpsc::channel();
        let (events, worker) = test_worker(PhyChoice::Sim, rx, |_| Err("offline".into()));
        let wait = || events.recv_timeout(TIMEOUT).unwrap();
        assert!(matches!(wait(), WorkerMsg::Offline(OfflineReason::NoDongle)));
        while_paused(&commands, || {
            assert!(matches!(wait(), WorkerMsg::Offline(OfflineReason::DriverSwitchPending)));
        }).unwrap();
        assert!(matches!(wait(), WorkerMsg::Offline(OfflineReason::NoDongle)));
        drop(commands);
        worker.join().unwrap();
    }

    #[test]
    fn manual_reconnect_cannot_open_usb_until_all_pauses_end() {
        let (commands, rx) = mpsc::channel();
        let (ack, released) = mpsc::channel();
        commands.send(WorkerCmd::Pause(ack.clone())).unwrap();
        commands.send(WorkerCmd::Pause(ack)).unwrap();
        let (opened, attempts) = mpsc::channel();
        let (_events, worker) = test_worker(PhyChoice::Sim, rx, move |_| {
            opened.send(()).unwrap();
            Err("offline".into())
        });
        released.recv_timeout(TIMEOUT).unwrap();
        released.recv_timeout(TIMEOUT).unwrap();
        commands.send(WorkerCmd::Reconnect).unwrap();
        commands.send(WorkerCmd::Resume).unwrap();
        assert_eq!(attempts.recv_timeout(Duration::from_millis(250)), Err(RecvTimeoutError::Timeout));
        commands.send(WorkerCmd::Resume).unwrap();
        attempts.recv_timeout(TIMEOUT).unwrap();
        drop(commands);
        worker.join().unwrap();
    }

    #[test]
    fn offline_send_gets_a_terminal_error() {
        let (commands, rx) = mpsc::channel();
        let (events, worker) = test_worker(PhyChoice::Sim, rx, |_| Err("offline".into()));
        assert!(matches!(events.recv_timeout(TIMEOUT).unwrap(), WorkerMsg::Offline(OfflineReason::NoDongle)));
        for (cancelled, expected) in [(false, SendError::EngineStopped), (true, SendError::Cancelled)] {
            commands.send(send_request(Arc::new(AtomicBool::new(false)), cancelled)).unwrap();
            assert!(matches!(events.recv_timeout(TIMEOUT).unwrap(),
                WorkerMsg::Event(PipelineEvent::SendFailed(error)) if error == expected));
        }
        drop(commands);
        worker.join().unwrap();
    }

    #[test]
    fn toggles_during_open_report_the_opened_setting() {
        let (commands, rx) = mpsc::channel();
        let (opened, opens) = mpsc::channel();
        let (release, barrier) = mpsc::channel();
        let (events, worker) = test_worker(PhyChoice::Sim, rx, move |opts| {
            opened.send(opts.hw_block_ack_beta).unwrap();
            barrier.recv_timeout(TIMEOUT).unwrap();
            let (phy, peer) = SimPhy::pair();
            Ok((Box::new(phy), Some([2, 1, 2, 3, 4, 5]), Some(peer)))
        });
        let ready = || loop {
            if let WorkerMsg::Ready(_, applied) = events.recv_timeout(TIMEOUT).unwrap() { break applied; }
        };
        assert!(!opens.recv_timeout(TIMEOUT).unwrap());
        release.send(()).unwrap();
        assert!(!ready());
        commands.send(WorkerCmd::SetHwBlockAckBeta(true)).unwrap();
        commands.send(WorkerCmd::SetHwBlockAckBeta(false)).unwrap();
        assert!(!opens.recv_timeout(TIMEOUT).unwrap());
        commands.send(WorkerCmd::SetHwBlockAckBeta(true)).unwrap();
        release.send(()).unwrap();
        assert!(!ready());
        assert!(opens.recv_timeout(TIMEOUT).unwrap());
        release.send(()).unwrap();
        assert!(ready());
        drop(commands);
        worker.join().unwrap();
        assert!(opens.try_recv().is_err());
    }

    #[test]
    fn reconnected_worker_isolates_cancel_and_stops_when_commands_disconnect() {
        let (commands, rx) = mpsc::channel();
        let (events, worker) = test_worker(PhyChoice::Sim, rx, |_| {
            let (phy, peer) = SimPhy::pair();
            Ok((Box::new(phy), Some([2, 1, 2, 3, 4, 5]), Some(peer)))
        });
        let ready = || {
            let deadline = Instant::now() + TIMEOUT;
            loop {
                let message = events.recv_timeout(deadline.saturating_duration_since(Instant::now())).unwrap();
                if let WorkerMsg::Ready(cancel, _) = message { return cancel; }
            }
        };
        let old = ready();
        commands.send(WorkerCmd::Reconnect).unwrap();
        let current = ready();
        old.store(true, Ordering::SeqCst);
        current.store(true, Ordering::SeqCst);
        let deadline = Instant::now() + TIMEOUT;
        while current.load(Ordering::SeqCst) {
            assert!(Instant::now() < deadline, "worker did not acknowledge cancellation");
            std::thread::sleep(Duration::from_millis(5));
        }
        assert!(old.load(Ordering::SeqCst));
        commands.send(send_request(old, false)).unwrap();
        commands.send(send_request(current, false)).unwrap();
        commands.send(WorkerCmd::Reconnect).unwrap();
        let deadline = Instant::now() + TIMEOUT;
        let mut failures = Vec::new();
        loop {
            match events.recv_timeout(deadline.saturating_duration_since(Instant::now())).unwrap() {
                WorkerMsg::Event(PipelineEvent::SendFailed(error)) => failures.push(error),
                WorkerMsg::Offline(OfflineReason::Reconnecting) => break,
                _ => {}
            }
        }
        assert_eq!(failures, [SendError::PeerIdentityChanged]);
        let _session = ready();
        drop(commands);
        let deadline = Instant::now() + TIMEOUT;
        loop {
            match events.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
                Ok(_) => continue,
                Err(RecvTimeoutError::Disconnected) => break,
                Err(RecvTimeoutError::Timeout) => panic!("worker retained the pipeline after UI disconnect"),
            }
        }
        worker.join().unwrap();
    }

    #[test]
    fn exit_waits_for_cleanup_and_returns_if_the_worker_stalls() {
        let normal = std::thread::spawn(|| {});
        assert_eq!(join_with_timeout(normal, TIMEOUT), Ok(()));
        let (release, blocked) = mpsc::channel();
        let (finished, after_cleanup) = mpsc::channel();
        let stalled = std::thread::spawn(move || {
            blocked.recv().unwrap();
            finished.send(()).unwrap();
        });
        assert_eq!(join_with_timeout(stalled, Duration::from_millis(25)), Err("Receiver worker shutdown timed out"));
        release.send(()).unwrap();
        after_cleanup.recv_timeout(TIMEOUT).unwrap();
    }

    #[test]
    fn busy_dongle_does_not_hide_a_second_ready_dongle() {
        use crate::dongle::{DongleEntry, DriverMode, SupportLevel};
        let device = |id: &str, mode| DongleEntry {
            vid: 0x0bda, pid: 0xb812, instance_id: id.into(), physical_id: id.into(), usb_port: None,
            friendly_name: String::new(), chipset_hint: String::new(), driver_mode: mode,
            driver_inf: None, driver_provider: None, support: SupportLevel::Supported5G, usb_link: None, usb2_bottleneck: false,
        };
        let devices = [device("wifi", DriverMode::StandardWifi), device("busy", DriverMode::WinUsb), device("ready", DriverMode::WinUsb)];
        let mut attempts = Vec::new();
        let result = open_bound(&devices, PhyChoice::Auto, |entry| {
            attempts.push(entry.instance_id.clone());
            if entry.instance_id == "ready" { Ok(()) } else { Err("unavailable".into()) }
        });
        assert_eq!(attempts, ["busy", "ready"]);
        assert_eq!(result, Ok(()));
    }

    #[test]
    fn lost_ack_skips_helper_and_still_requests_resume() {
        let (cmd, rx) = mpsc::channel();
        let task = std::thread::spawn(move || while_paused(&cmd, || panic!("unacknowledged operation")));
        drop(rx.recv().unwrap());
        assert!(matches!(rx.recv().unwrap(), WorkerCmd::Resume));
        assert!(task.join().unwrap().is_err());
    }
}
