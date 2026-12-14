//! 수신 파이프라인: `RadioPhy` ↔ AWDL 엔진 ↔ `airdrop-stack`(smoltcp + mDNS + rustls HTTPS 8770) ↔ UI.
//!
//! 스레드 구성:
//! - **엔진 스레드**: 고해상도 타이머 틱마다 PHY RX를 비우고, PSF/MIF로 마스터 동기화, ADDBA 협상·BA 재정렬,
//!   802.11 Data ↔ Ethernet II(IPv6) 변환, smoltcp 구동, AW 안에서 MIF/PSF·데이터 송신.
//! - **tokio 런타임**: TCP 연결마다 TLS + HTTP(`/Discover`, `/Ask`, `/Upload`) 처리,
//!   `/Ask` 결정 채널(Toast 또는 자동 수락), 수신기 이벤트 전달.
//! - **BLE 감시자**(선택): AirDrop BLE 광고가 보이면 AWDL을 깨워 일정 시간 활성 상태로 유지.

use std::collections::{HashMap, HashSet, VecDeque};
use std::net::Ipv6Addr;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, SyncSender};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use airdrop_stack::cpio::{DiskSpaceFn, ExtractLimits};
use airdrop_stack::mdns::{DiscoveredPeer, MdnsConfig, MdnsResponder};
use airdrop_stack::net::{NetConfig, NetStack, TcpBridgeStream};
pub use airdrop_stack::{AskDecision, AskInfo, PeerInfo, PendingAsk, SendProgress, SenderIdentity};
use airdrop_stack::{AirDropReceiver, ReceiverConfig, ReceiverEvent, client, tls};
use awdl_core::{
    AWDL_CHANNEL, ActionFrame, ActionKind, ActionTx, AddbaRequest, Arpa, AwSchedule, BaReorderBuffer,
    ClockSynchronizer, ElectionParamsV2, MacAddr, SyncParams, Tlv, build_addba_accept,
    build_addba_decline, decode_data_frames_with_meta, detect_addba_request, detect_bar,
    detect_delba, encapsulate_ethernet_into,
};
use radio_phy::{ChannelWidth, PhyError, RadioPhy, RxFrame, TxRate};
use awdl_core::reorder::BA_REORDER_TIMEOUT;
use win_ui::{BleWakeupEvent, SaveDir};
use tokio::sync::mpsc as async_mpsc;

const PIPELINE_EVENT_CAPACITY: usize = 32;
const ENGINE_COMMAND_CAPACITY: usize = 16;
const CONNECT_BUSY_RETRY: Duration = Duration::from_millis(200);
const ACTION_RATE: TxRate = TxRate::Ofdm6M;
const DATA_RATE: TxRate = TxRate::Ofdm12M;
const REANNOUNCE_INTERVAL: Duration = Duration::from_millis(1500);
/// 802.11 프레임을 받지 못한 상태가 지속되면 동글 상태를 확인한다.
const RX_WATCHDOG_TIMEOUT: Duration = Duration::from_secs(15);
const RX_ERROR_TIMEOUT: Duration = Duration::from_secs(2);
const MASTER_TIMEOUT: Duration = Duration::from_secs(15);
const MASTER_SWITCH_STALE: Duration = Duration::from_millis(1500);
/// 채널 전환 경계에서 비워 둘 보호 시간.
const AW_GUARD_TU: u16 = 1;
/// 한 틱에 처리할 최대 RX 프레임 수 (A-MPDU 버스트를 밀리지 않게 소비하되 TX가 굶지 않도록).
const MAX_RX_PER_TICK: usize = 512;
/// Block Ack 수신 윈도우 크기 (USB 2.0 + 24 KB RXFF 오버플로 방지와 집계 효율의 균형점).
const BA_WINDOW_SIZE: u16 = 32;
/// 5 GHz 짧은 유니캐스트 프레임(TCP ACK·제어 패킷)의 송신 속도 사다리. 항상 첫 단계에서 시작한다.
/// `radio_phy::TxRate`에 `Ofdm48M`이 생기면 두 단계 사이에 넣는다.
const ADAPTIVE_RATES: [TxRate; 2] = [TxRate::Ofdm24M, TxRate::Ofdm54M];
/// 링크 품질을 한 번 판정하는 데 필요한 수신 데이터 프레임 수.
const RATE_WINDOW_FRAMES: u64 = 64;
/// 한 단계 올리기 전에 연속으로 건강해야 하는 평가 창 수.
const RATE_HEALTHY_WINDOWS: u8 = 2;
const RATE_STEP_UP_RETRY_PCT: u64 = 10;
const RATE_FALLBACK_RETRY_PCT: u64 = 35;
/// 재전송 급증 판정의 최소 분모. 프레임 몇 개뿐인 구간의 잡음으로 떨어지지 않게 한다.
const RATE_SPIKE_MIN_FRAMES: u64 = 16;
const RATE_IDLE_RESET: Duration = Duration::from_secs(5);
const BA_STALL_TIMEOUT: Duration = Duration::from_secs(3);
/// 응답 없는 유니캐스트 송신(TCP 재전송)이 이만큼 쌓여야 송신 방향 정지로 본다.
const BA_STALL_MIN_UNICAST_TX: u64 = 3;
/// IEEE 802.11 reason code 37: the recipient no longer uses the Block Ack agreement.
const DELBA_REASON_END_BA: u16 = 37;
/// 벌크 전송 판정 창. 이 창 안에 유니캐스트 데이터 프레임이 [`BULK_MIN_FRAMES`]개 이상 흐르면 벌크 스트리밍이다.
const BULK_WINDOW: Duration = Duration::from_millis(250);
const BULK_MIN_FRAMES: u64 = 32;
/// 마지막으로 벌크 판정이 난 뒤 억제를 유지하는 시간 (TCP 창이 잠깐 마를 때 흔들리지 않게).
const BULK_HOLD: Duration = Duration::from_secs(1);
/// 벌크 스트리밍 중의 탐색 질의 주기. 평소 [`REANNOUNCE_INTERVAL`] 대신 이만큼 늘려 에어타임을 TCP에 양보한다.
const BULK_DISCOVERY_INTERVAL: Duration = Duration::from_secs(15);
const PROBE_COOLDOWN_CAP: usize = 128;
const PROBE_COOLDOWN_OK: Duration = Duration::from_secs(60);
const PROBE_COOLDOWN_FAIL: Duration = Duration::from_secs(3);
const ACTIVE_PEER_TTL: Duration = Duration::from_secs(15);
const MAX_ADVERTISED_PEERS: usize = 64;

#[derive(Default)]
struct AdvertisedPeers(Vec<Advertisement>);

struct Advertisement {
    peer: DiscoveredPeer,
    seen: Instant,
    pending: bool,
}

impl AdvertisedPeers {
    fn remember(&mut self, peer: DiscoveredPeer, now: Instant, pending: bool) {
        self.0.retain(|ad| {
            now.saturating_duration_since(ad.seen) < ACTIVE_PEER_TTL
                && !(ad.peer.ip == peer.ip && ad.peer.id.eq_ignore_ascii_case(&peer.id))
        });
        if self.0.len() == MAX_ADVERTISED_PEERS {
            self.0.remove(0);
        }
        self.0.push(Advertisement { peer, seen: now, pending });
    }

    fn recent(&self, now: Instant) -> impl Iterator<Item = &DiscoveredPeer> {
        self.0.iter().filter(move |ad| now.saturating_duration_since(ad.seen) < ACTIVE_PEER_TTL)
            .map(|ad| &ad.peer)
    }

    fn port_for(&self, peer: &PeerInfo, now: Instant) -> u16 {
        self.recent(now).find(|p| p.ip == peer.ip && p.id.eq_ignore_ascii_case(&peer.id))
            .map_or(peer.port, |p| p.port)
    }
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

/// 가장 최근 역방향 송신의 취소 핸들 (플래그 + 멈춘 `/Ask`·`/Upload`를 깨우는 Notify).
#[derive(Clone)]
struct SendCancel {
    flag: Arc<AtomicBool>,
    notify: Arc<tokio::sync::Notify>,
}

impl SendCancel {
    fn new(flag: Arc<AtomicBool>) -> Self {
        Self { flag, notify: Arc::new(tokio::sync::Notify::new()) }
    }

    fn cancel(&self) {
        self.flag.store(true, Ordering::SeqCst);
        self.notify.notify_waiters();
    }

    /// 취소될 때까지 대기한다. Notify 등록 뒤 플래그를 확인해 깨움 유실을 막는다.
    async fn cancelled(&self) {
        loop {
            let notified = self.notify.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            if self.flag.load(Ordering::SeqCst) {
                return;
            }
            notified.await;
        }
    }

    /// 플래그만 세우는 호출자를 위해 플래그를 Notify로 중계한다. 가드 drop 시 중단.
    fn spawn_flag_bridge(&self) -> AbortOnDrop {
        let this = self.clone();
        AbortOnDrop(tokio::spawn(async move {
            loop {
                tokio::time::sleep(Duration::from_millis(100)).await;
                if this.flag.load(Ordering::SeqCst) {
                    this.notify.notify_waiters();
                    return;
                }
            }
        }))
    }
}

struct AbortOnDrop(tokio::task::JoinHandle<()>);

impl Drop for AbortOnDrop {
    fn drop(&mut self) {
        self.0.abort();
    }
}

struct ProbeHold {
    until: Instant,
    fallback_id: Option<String>,
}

enum ProbeSource {
    Awdl,
    Mdns,
}

#[derive(Default)]
struct ProbeState {
    // An advertised ID can arrive while a probe started from the AWDL MAC is in flight.
    in_flight: HashMap<String, InFlightProbe>,
    holds: HashMap<String, ProbeHold>,
    next_attempt: u64,
    ready: VecDeque<(PeerInfo, tokio::sync::OwnedSemaphorePermit)>,
}

struct InFlightProbe {
    attempt: u64,
    advertised_id: Option<String>,
}

impl ProbeState {
    fn suppresses(&mut self, key: &str, advertised_id: Option<&str>, now: Instant) -> bool {
        if let Some(probe) = self.in_flight.get_mut(key) {
            if let Some(id) = advertised_id {
                probe.advertised_id.get_or_insert_with(|| id.to_owned());
            }
            return true;
        }
        self.holds.get(key).is_some_and(|hold| {
            // A different advertised ID needs a fresh TLS probe before it can inherit this endpoint.
            let new_advertisement = matches!((&hold.fallback_id, advertised_id),
                (Some(mac_id), Some(id)) if !mac_id.eq_ignore_ascii_case(id));
            now < hold.until && !new_advertisement
        })
    }

    fn forget(&mut self, id: &str, ip: Ipv6Addr) {
        let addr = ip.to_string();
        let at_ip = |key: &str| key.rsplit_once(':').is_some_and(|(host, _)| host == addr);
        self.holds.retain(|key, _| !at_ip(key));
        self.in_flight.retain(|key, probe| !(at_ip(key)
            && probe.advertised_id.as_ref().is_none_or(|name| name.eq_ignore_ascii_case(id))));
        self.ready.retain(|(p, _)| !(p.ip == ip && p.id.eq_ignore_ascii_case(id)));
    }

    fn publish_ready(&mut self, events: &SyncSender<PipelineEvent>) {
        while let Some((peer, permit)) = self.ready.pop_front() {
            if let Err(mpsc::TrySendError::Full(PipelineEvent::PeerDiscovered(peer))) =
                events.try_send(PipelineEvent::PeerDiscovered(peer))
            {
                self.ready.push_front((peer, permit));
                break;
            }
        }
    }

    /// 가득 차면 만료 항목을 먼저 지우고, 그래도 가득하면 가장 먼저 만료되는 항목을 내보낸다.
    fn set(&mut self, key: String, now: Instant, hold: Duration, fallback_id: Option<String>) {
        if !self.holds.contains_key(&key) && self.holds.len() >= PROBE_COOLDOWN_CAP {
            self.holds.retain(|_, entry| now < entry.until);
            while self.holds.len() >= PROBE_COOLDOWN_CAP {
                let Some(oldest) = self.holds.iter().min_by_key(|(_, e)| e.until).map(|(k, _)| k.clone()) else {
                    break;
                };
                self.holds.remove(&oldest);
            }
        }
        self.holds.insert(key, ProbeHold { until: now + hold, fallback_id });
    }
}

/// 프로브 태스크가 성공/오류/타임아웃/패닉 중 무엇으로 끝나든 in-flight 키를 지우고 쿨다운을 건다.
struct ProbeGuard {
    key: String,
    state: Arc<Mutex<ProbeState>>,
    attempt: u64,
}

impl ProbeGuard {
    fn start(state: &Arc<Mutex<ProbeState>>, probes: &mut ProbeState, key: String, id: Option<&str>) -> Self {
        let attempt = probes.next_attempt;
        probes.next_attempt = attempt.wrapping_add(1);
        probes.in_flight.insert(key.clone(), InFlightProbe { attempt, advertised_id: id.map(str::to_owned) });
        Self { key, state: state.clone(), attempt }
    }

    fn is_current(&self, state: &ProbeState) -> bool {
        state.in_flight.get(&self.key).is_some_and(|probe| probe.attempt == self.attempt)
    }

    fn mark_ok(&self, state: &mut ProbeState, peer: &mut PeerInfo) -> bool {
        if !self.is_current(state) {
            return false;
        }
        let fallback_id = match state.in_flight.remove(&self.key).and_then(|probe| probe.advertised_id) {
            Some(id) => {
                peer.id = id;
                None
            }
            None => Some(peer.id.clone()),
        };
        state.set(self.key.clone(), Instant::now(), PROBE_COOLDOWN_OK, fallback_id);
        true
    }
}

impl Drop for ProbeGuard {
    fn drop(&mut self) {
        let mut state = lock(&self.state);
        if self.is_current(&state) {
            state.in_flight.remove(&self.key);
            state.set(self.key.clone(), Instant::now(), PROBE_COOLDOWN_FAIL, None);
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub enum PipelineError {
    #[error("AirDrop stack error: {0}")]
    Stack(#[from] airdrop_stack::Error),
    #[error("Radio error: {0}")]
    Phy(#[from] PhyError),
    #[error("UI error: {0}")]
    Ui(#[from] win_ui::Error),
    #[error("AWDL encode error: {0}")]
    Wire(#[from] awdl_core::WireError),
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
    #[error("Engine thread panicked")]
    EnginePanicked,
}

/// `/Ask` 요청에 대한 결정 방식.
#[derive(Debug, Clone)]
pub enum AskMode {
    /// 헤드리스 테스트용: 모든 요청을 즉시 수락한다.
    AutoAccept,
    /// Forward the request to the GUI, which owns the response until the deadline.
    Channel(tokio::sync::mpsc::Sender<PendingAsk>),
    /// Windows Toast(수락/거절 버튼)로 사용자에게 묻는다.
    #[cfg(windows)]
    Toast { aumid: String },
}

impl PartialEq for AskMode {
    fn eq(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::AutoAccept, Self::AutoAccept) => true,
            (Self::Channel(a), Self::Channel(b)) => a.same_channel(b),
            #[cfg(windows)]
            (Self::Toast { aumid: a }, Self::Toast { aumid: b }) => a == b,
            _ => false,
        }
    }
}

impl Eq for AskMode {}

/// AWDL 송신 게이트 정책. 알려진 피어 채널은 두 모드에서 모두 확인한다.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TxGating {
    /// AW 보호 시간 없이 송신 (시뮬레이션/리플레이용).
    Always,
    /// 마스터 동기화로 계산한 AW 안에서만 송신.
    AvailabilityWindow,
}

#[derive(PartialEq, Eq)]
enum TxOutcome {
    Sent,
    Busy,
    Error,
    Disconnected,
}

#[derive(Debug, Clone)]
pub struct PipelineConfig {
    pub mac: MacAddr,
    /// AirDrop에 표시되는 이름(`ReceiverComputerName`).
    pub computer_name: String,
    /// mDNS/ARPA 호스트 레이블.
    pub hostname: String,
    pub save_dir: SaveDir,
    pub ask_mode: AskMode,
    /// `true`이면 BLE 광고를 볼 때만 AWDL을 깨운다. `false`이면 항상 활성.
    pub ble_wakeup: bool,
    /// Allow browsing and sender wakeup to advertise through the host Bluetooth adapter.
    pub ble_advertising: bool,
    /// Discover only advertised service IDs when an operation requires an exact mDNS recipient.
    pub require_mdns_id: bool,
    pub tx_gating: TxGating,
    /// 엔진 틱 간격.
    pub tick: Duration,
    /// MIF/PSF 송신 주기.
    pub action_interval: Duration,
    /// BLE 감지·데이터 수신 후 AWDL을 유지할 시간.
    pub awake_duration: Duration,
    pub ask_timeout: Duration,
    pub limits: ExtractLimits,
    pub disk_space: DiskSpaceFn,
}

impl PipelineConfig {
    pub fn new(mac: MacAddr, computer_name: impl Into<String>, save_dir: SaveDir) -> Self {
        let computer_name = computer_name.into();
        let defaults = ReceiverConfig::new(&computer_name, save_dir.path());
        Self {
            mac,
            hostname: hostname_label(&computer_name),
            computer_name,
            save_dir,
            ask_mode: AskMode::AutoAccept,
            ble_wakeup: false,
            ble_advertising: true,
            require_mdns_id: false,
            tx_gating: TxGating::AvailabilityWindow,
            tick: Duration::from_millis(1),
            action_interval: Duration::from_millis(50),
            awake_duration: Duration::from_secs(30),
            ask_timeout: defaults.ask_timeout,
            limits: defaults.limits,
            disk_space: defaults.disk_space,
        }
    }
}

/// 컴퓨터 이름을 DNS 레이블(영숫자와 `-`, 최대 63자)로 바꾼다.
pub fn hostname_label(name: &str) -> String {
    let mut label = String::new();
    for c in name.chars() {
        if c.is_ascii_alphanumeric() {
            label.push(c);
        } else if !label.ends_with('-') {
            label.push('-');
        }
    }
    let label: String = label.trim_matches('-').chars().take(63).collect();
    let label = label.trim_end_matches('-');
    if label.is_empty() { "windrop".into() } else { label.into() }
}

/// 역방향 파일 전송 실패 사유 (GUI는 언어별 문구로 매핑한다).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SendError {
    Prepare(String),
    EngineStopped,
    ConnectFailed,
    ConnectTimeout,
    TlsFailed,
    TlsTimeout,
    PeerIdentityChanged,
    PeerDeclined,
    RejectedHttp(u16),
    Cancelled,
    Other(String),
}

impl std::fmt::Display for SendError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Prepare(e) => write!(f, "Failed to prepare files: {e}"),
            Self::EngineStopped => f.write_str("Engine stopped"),
            Self::ConnectFailed => f.write_str("Could not connect to peer"),
            Self::ConnectTimeout => f.write_str("Connection timed out"),
            Self::TlsFailed => f.write_str("TLS handshake failed"),
            Self::TlsTimeout => f.write_str("TLS handshake timed out"),
            Self::PeerIdentityChanged => f.write_str("Peer certificate changed; rediscover and retry"),
            Self::PeerDeclined => f.write_str("Transfer declined by peer"),
            Self::RejectedHttp(code) => write!(f, "Peer rejected request (HTTP {code})"),
            Self::Cancelled => f.write_str("Transfer cancelled"),
            Self::Other(msg) => f.write_str(msg),
        }
    }
}

/// 파이프라인이 외부(CLI 로그, 테스트)에 알리는 사건.
#[derive(Debug)]
pub enum PipelineEvent {
    /// AWDL 활성화 (BLE 감지 또는 시작 시 상시 활성).
    Awake,
    /// 활성 시간 만료로 AWDL 송신 중지.
    Asleep,
    BleWakeup(BleWakeupEvent),
    /// PSF/MIF에서 새 마스터를 선택해 동기화했다.
    MasterSynced(MacAddr),
    /// 마스터 채널 시퀀스에 따라 수신 채널을 바꿨다 (6 또는 149).
    ChannelChanged(u8),
    AddbaDeclined { peer: MacAddr, tid: u8 },
    TcpAccepted(Option<std::net::SocketAddr>),
    AskDecided { info: AskInfo, decision: AskDecision },
    Receiver(ReceiverEvent),
    /// 역방향 송신 탐색 중 주변 AirDrop 피어(`/Discover`)를 발견했다.
    PeerDiscovered(PeerInfo),
    /// 해당 mDNS 서비스의 goodbye(TTL 0 PTR)를 수신했다.
    PeerLost { id: String, ip: Ipv6Addr },
    /// 역방향 송신 `/Ask`를 보냈고 상대방 수락을 기다리는 중.
    SendWaitingAccept { peer_name: String, file_count: usize },
    /// 역방향 파일 전송 진행률.
    SendProgress(SendProgress),
    /// 역방향 파일 전송 완료.
    SendCompleted { peer_name: String, file_count: usize, bytes: u64, elapsed: Duration },
    /// 역방향 파일 전송 실패 또는 거절.
    SendFailed(SendError),
    EngineStopped(Option<String>),
}

// Only the latest requested radio state needs to survive until the next engine tick.
#[derive(Default)]
struct RadioControls {
    browsing: Option<bool>,
    send_wakeup: Option<bool>,
}

enum EngineCommand {
    NudgePeer,
    Connect {
        ip: Ipv6Addr,
        port: u16,
        reply: tokio::sync::oneshot::Sender<std::io::Result<TcpBridgeStream>>,
    },
}

/// 엔진 누적 통계.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct EngineStats {
    pub frames_rx: u64,
    pub data_frames_rx: u64,
    pub rx_errors: u64,
    pub watchdog_checks: u64,
    pub sync_frames: u64,
    pub master_switches: u64,
    pub data_rx: u64,
    pub addressed_data_rx: u64,
    pub data_rx_retry: u64,
    pub last_rx_rate: Option<u8>,
    pub data_tx: u64,
    pub action_tx: u64,
    pub addba_accepted: u64,
    pub addba_declined: u64,
    /// HW Block Ack 정지 감시가 세션을 내리고 소프트웨어 경로로 되돌린 횟수.
    pub ba_stall_fallbacks: u64,
    pub connections: u64,
    pub tx_errors: u64,
    pub tx_busy: u64,
}

/// 실행 중인 수신/송신 파이프라인. drop 시 정지한다.
pub struct Pipeline {
    stop: Arc<AtomicBool>,
    disk_space: DiskSpaceFn,
    receiver: Arc<AirDropReceiver>,
    send_cancel: Arc<Mutex<Option<SendCancel>>>,
    controls: Arc<Mutex<RadioControls>>,
    cmd_tx: SyncSender<EngineCommand>,
    advertised: Arc<Mutex<AdvertisedPeers>>,
    connector: tokio_rustls::TlsConnector,
    sender_identity: SenderIdentity,
    events_tx: SyncSender<PipelineEvent>,
    busy_notice_pending: Arc<AtomicBool>,
    send_delivery: Arc<tokio::sync::Mutex<()>>,
    engine: Option<JoinHandle<Result<EngineStats, PipelineError>>>,
    runtime: Option<tokio::runtime::Runtime>,
    events: Option<Receiver<PipelineEvent>>,
    link_local: std::net::Ipv6Addr,
    mac: MacAddr,
    #[cfg(windows)]
    _ble: Option<win_ui::BleDiscoveryWatcher>,
}

impl Pipeline {
    pub fn start(mut phy: Box<dyn RadioPhy>, config: PipelineConfig) -> Result<Self, PipelineError> {
        let caps = phy.capabilities();
        let initial_channel = if caps.supports_5ghz { 149 } else { AWDL_CHANNEL };
        let initial_width = if initial_channel > 14 { caps.max_width } else { ChannelWidth::Bw20 };
        phy.set_rx_rssi(false)?;
        phy.set_mac_addr(config.mac)?;
        phy.set_channel_width(initial_channel, initial_width)?;

        let identity = tls::generate_self_signed(&config.hostname)?;
        let acceptor = tls::acceptor(&identity)?;
        let connector = tls::connector(&identity)?;
        let mut receiver_config = ReceiverConfig::new(config.computer_name.clone(), config.save_dir.path());
        receiver_config.ask_timeout = config.ask_timeout;
        receiver_config.limits = config.limits.clone();
        receiver_config.disk_space = config.disk_space;
        let (receiver, ask_rx, receiver_events) = AirDropReceiver::new(receiver_config);

        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .thread_name("windrop-io")
            .enable_all()
            .build()?;
        let (events_tx, events) = mpsc::sync_channel(PIPELINE_EVENT_CAPACITY);
        let (cmd_tx, cmd_rx) = mpsc::sync_channel(ENGINE_COMMAND_CAPACITY);
        runtime.spawn_blocking(|| client::sweep_stale_spools(Duration::from_secs(3600)));
        runtime.spawn(ask_loop(ask_rx, config.ask_mode.clone(), events_tx.clone()));
        let inbound_upload = Arc::new(AtomicBool::new(false));
        let upload_failed = Arc::new(AtomicBool::new(false));
        runtime.spawn(forward_receiver_events(receiver_events, events_tx.clone(), inbound_upload.clone(), upload_failed.clone()));

        let epoch = Instant::now();
        let mut net = NetConfig::new(config.mac);
        net.outbound_tcp_segment_limit = phy.outbound_tcp_segment_limit();
        let mut stack = NetStack::new(net, smol_now(epoch));
        let link_local = stack.link_local();
        let sender_id = instance_id(config.mac);
        stack.set_mdns_responder(MdnsResponder::new(MdnsConfig::new(
            sender_id.clone(),
            config.hostname.clone(),
            link_local,
        )));

        let sender_identity = SenderIdentity {
            sender_id,
            computer_name: config.computer_name.clone(),
            model_name: "WinDrop".into(),
        };

        let (ble_rx, ble_watcher) = start_ble(config.ble_wakeup);
        let always_awake = !config.ble_wakeup || ble_rx.is_none();
        let advertised = Arc::default();
        let _ = events_tx.try_send(PipelineEvent::ChannelChanged(initial_channel));
        let controls = Arc::default();
        let engine = AwdlEngine {
            phy,
            active_channel: initial_channel,
            active_width: initial_width,
            channel_since: epoch,
            mac: config.mac,
            stack,
            reorder: BaReorderBuffer::new(),
            recent_unicast: VecDeque::new(),
            tx_rate: AdaptiveTxRate { max_tx_rate: caps.max_tx_rate, ..Default::default() },
            ba_watchdog: BaStallWatchdog::default(),
            ba_blacklisted: HashSet::new(),
            pending_delba: Vec::new(),
            unicast_tx: 0,
            inbound_upload,
            upload_failed,
            clock: ClockSynchronizer::new(),
            master: None,
            arpa: Arpa::new(&config.hostname)?,
            mac_seq: 0,
            awdl_seq: 0,
            tx_frame: Vec::new(),
            epoch,
            last_action: None,
            send_psf: false,
            always_awake,
            awake_until: None,
            awake: false,
            gating: config.tx_gating,
            action_interval: config.action_interval,
            awake_duration: config.awake_duration,
            ble_rx,
            receiver: receiver.clone(),
            acceptor,
            connector: connector.clone(),
            controls: Arc::clone(&controls),
            cmd_tx: cmd_tx.clone(),
            cmd_rx,
            browsing: false,
            require_mdns_id: config.require_mdns_id,
            send_wakeup: false,
            last_browse_query: None,
            active_awdl_peers: HashMap::new(),
            advertised: Arc::clone(&advertised),
            pending_mdns_probe: false,
            probes: Arc::default(),
            probe_limit: Arc::new(tokio::sync::Semaphore::new(2)),
            #[cfg(windows)]
            ble_adv: None,
            #[cfg(windows)]
            ble_advertising: config.ble_advertising,
            io: runtime.handle().clone(),
            events: events_tx.clone(),
            stats: EngineStats::default(),
            last_rx_at: epoch,
            rx_err_since: None,
            rx_err_count: 0,
            last_stats_log: epoch,
            last_announce: None,
            bulk: BulkActivity::default(),
            status_base: (0, 0),
            rx_batch_max: 0,
        };

        let stop = Arc::new(AtomicBool::new(false));
        let engine_stop = stop.clone();
        let tick = config.tick;
        let engine = std::thread::Builder::new()
            .name("windrop-awdl".into())
            .spawn(move || engine.run(&engine_stop, tick))?;
        #[cfg(not(windows))]
        let _ = ble_watcher;
        Ok(Self {
            stop,
            disk_space: config.disk_space,
            receiver,
            send_cancel: Arc::default(),
            controls,
            cmd_tx,
            advertised,
            connector,
            sender_identity,
            events_tx,
            busy_notice_pending: Arc::default(),
            send_delivery: Arc::default(),
            engine: Some(engine),
            runtime: Some(runtime),
            events: Some(events),
            link_local,
            mac: config.mac,
            #[cfg(windows)]
            _ble: ble_watcher,
        })
    }

    /// 현재 진행 중인 파일 업로드를 즉시 취소한다.
    pub fn cancel_upload(&self) {
        self.receiver.cancel_upload();
    }

    /// 진행 중인 역방향 송신을 취소한다: 플래그를 세우고 멈춘 `/Ask`·`/Upload` 대기를 즉시 깨운다.
    pub fn cancel_send(&self) {
        if let Some(cancel) = lock(&self.send_cancel).as_ref() {
            cancel.cancel();
        }
    }

    /// 주변 AirDrop 기기 탐색(BLE 깨우기 광고 + 주기적 mDNS 질의)을 켜거나 끈다.
    pub fn set_browsing(&self, active: bool) {
        lock(&self.controls).browsing = Some(active);
    }

    /// 선택한 피어로 파일을 비동기 전송한다. 진행/완료/실패는 [`PipelineEvent`]로 전달된다.
    pub fn send_files(
        &self,
        peer: PeerInfo,
        paths: Vec<PathBuf>,
        icon_jpeg: Option<Vec<u8>>,
        cancel: Arc<AtomicBool>,
    ) {
        drop(self.send_files_tracked(peer, paths, icon_jpeg, cancel));
    }

    /// The task finishes after its terminal event is queued. A synchronous refusal has no task.
    pub fn send_files_tracked(
        &self,
        peer: PeerInfo,
        paths: Vec<PathBuf>,
        icon_jpeg: Option<Vec<u8>>,
        cancel: Arc<AtomicBool>,
    ) -> Option<tokio::task::JoinHandle<()>> {
        let rt = self.runtime.as_ref()?;
        let events = self.events_tx.clone();
        let send_cancel = SendCancel::new(cancel);
        {
            let mut active = lock(&self.send_cancel);
            if active.is_some() {
                log::warn!("Refusing concurrent send_files while another transfer is active");
                let busy = PipelineEvent::SendFailed(SendError::Prepare("Another transfer is already in progress".into()));
                if let Err(mpsc::TrySendError::Full(event)) = events.try_send(busy)
                    && !self.busy_notice_pending.swap(true, Ordering::AcqRel)
                {
                    // Repeated refusals while the reader is stalled need only one pending notice.
                    let pending = self.busy_notice_pending.clone();
                    return Some(rt.spawn(async move {
                        deliver_event(&events, event).await;
                        pending.store(false, Ordering::Release);
                    }));
                }
                return None;
            }
            *active = Some(send_cancel.clone());
        }
        struct ActiveGuard(Arc<Mutex<Option<SendCancel>>>);
        impl Drop for ActiveGuard {
            fn drop(&mut self) {
                lock(&self.0).take();
            }
        }
        let active = ActiveGuard(self.send_cancel.clone());
        let disk_space = self.disk_space;
        let cmd_tx = self.cmd_tx.clone();
        let advertised = self.advertised.clone();
        let connector = self.connector.clone();
        let sender = self.sender_identity.clone();
        let controls = self.controls.clone();
        let progress_events = events.clone();
        let transfer = async move {
            struct SendWakeupGuard(Arc<Mutex<RadioControls>>);
            impl Drop for SendWakeupGuard {
                fn drop(&mut self) {
                    lock(&self.0).send_wakeup = Some(false);
                }
            }
            if peer.cert_sha256.is_none() {
                log::warn!("Peer {} has no pinned TLS certificate -> refusing to send", peer.id);
                return Err(SendError::PeerIdentityChanged);
            }
            if send_cancel.flag.load(Ordering::Acquire) {
                return Err(SendError::Cancelled);
            }
            // 스풀 준비부터 업로드 종료까지 피어를 깨워 두고 새 /Discover 연결을 보류한다.
            lock(&controls).send_wakeup = Some(true);
            let _wakeup_guard = SendWakeupGuard(controls);
            let mut peer = peer;
            let peer_name = peer.display_name();
            let _bridge = send_cancel.spawn_flag_bridge();
            // 대용량 압축 중 수신 측 유휴 헤더 타임아웃(15초)을 피하기 위해 TLS 연결 전에 스풀을 먼저 만든다 (R4-ENG-A9).
            let pack_cancel = send_cancel.flag.clone();
            let (prepared, spool) = tokio::select! {
                biased;
                () = send_cancel.cancelled() => return Err(SendError::Cancelled),
                res = tokio::task::spawn_blocking(move || {
                    let prepared = client::prepare_files(&paths, icon_jpeg)
                        .map_err(|e| SendError::Prepare(e.to_string()))?;
                    let temp = std::env::temp_dir();
                    let free = disk_space(&temp).map_err(|e| SendError::Prepare(format!(
                        "Could not check free space in {}: {e}", temp.display()
                    )))?;
                    let required = client::spool_space_required(prepared.total_bytes);
                    if free < required {
                        return Err(SendError::Prepare(format!(
                            "Transfer spool needs {required} bytes in {}, {free} bytes available", temp.display()
                        )));
                    }
                    let spool = client::build_dvzip_spool_with_cancel(&prepared, &pack_cancel).map_err(map_client_error)?;
                    Ok((prepared, spool))
                }) => res.map_err(|e| SendError::Prepare(e.to_string()))?,
            }?;
            let file_count = prepared.count();
            let (tls_stream, connected_port) = tokio::select! {
                biased;
                () = send_cancel.cancelled() => return Err(SendError::Cancelled),
                res = connect_peer_tls_retrying(cmd_tx, connector, advertised, &peer) => res,
            }?;
            peer.port = connected_port;
            let (ev_wait, ev_prog, wait_name) = (progress_events.clone(), progress_events, peer_name.clone());
            // 인증서 지문 재검증 직후 미리 만들어 둔 스풀로 즉시 /Ask → /Upload를 진행한다.
            let abort_upload = tls_stream.get_ref().0.abort_handle();
            let result = client::send_files_tls_with_spool(
                tls_stream,
                &peer,
                &sender,
                &prepared,
                spool,
                send_cancel.flag.clone(),
                send_cancel.notify.clone(),
                move || {
                    let _ = ev_wait.try_send(PipelineEvent::SendWaitingAccept { peer_name: wait_name.clone(), file_count });
                },
                move |prog| {
                    let _ = ev_prog.try_send(PipelineEvent::SendProgress(prog));
                },
            )
            .await;
            if matches!(result, Err(airdrop_stack::Error::Cancelled)) {
                abort_upload();
            }
            let elapsed = result.map_err(map_client_error)?;
            log::info!("Sent {file_count} file(s) to {peer_name} ({})", peer.ip);
            Ok(PipelineEvent::SendCompleted { peer_name, file_count, bytes: prepared.total_bytes, elapsed })
        };
        let delivery = self.send_delivery.clone();
        Some(rt.spawn(async move {
            let event = transfer.await.unwrap_or_else(|e| {
                log::warn!("Send failed: {e}");
                PipelineEvent::SendFailed(e)
            });
            // Only one completed send can wait for the UI. Release the active slot before notifying it.
            let _delivery = delivery.lock().await;
            drop(active);
            deliver_event(&events, event).await;
        }))
    }

    pub fn events(&self) -> &Receiver<PipelineEvent> {
        self.events.as_ref().expect("running pipeline")
    }

    pub fn mac(&self) -> MacAddr {
        self.mac
    }

    pub fn link_local(&self) -> std::net::Ipv6Addr {
        self.link_local
    }

    pub fn runtime_handle(&self) -> tokio::runtime::Handle {
        self.runtime.as_ref().expect("런타임").handle().clone()
    }

    pub fn is_running(&self) -> bool {
        self.engine.as_ref().is_some_and(|e| !e.is_finished())
    }

    /// 엔진을 멈추고 통계를 반환한다.
    pub fn stop(mut self) -> Result<EngineStats, PipelineError> {
        self.shutdown()
    }

    fn shutdown(&mut self) -> Result<EngineStats, PipelineError> {
        self.cancel_send();
        self.cancel_upload();
        self.stop.store(true, Ordering::SeqCst);
        self.events.take(); // Wake any terminal reporter before joining the engine and runtime.
        let result = match self.engine.take() {
            Some(engine) => engine.join().unwrap_or(Err(PipelineError::EnginePanicked)),
            None => Ok(EngineStats::default()),
        };
        if let Some(runtime) = self.runtime.take() {
            runtime.shutdown_timeout(Duration::from_secs(1));
        }
        result
    }
}

impl Drop for Pipeline {
    fn drop(&mut self) {
        if self.engine.is_some() || self.runtime.is_some() {
            let _ = self.shutdown();
        }
    }
}

#[cfg(windows)]
type BleWatcher = win_ui::BleDiscoveryWatcher;
#[cfg(not(windows))]
type BleWatcher = ();

fn start_ble(enabled: bool) -> (Option<Receiver<BleWakeupEvent>>, Option<BleWatcher>) {
    if !enabled {
        return (None, None);
    }
    #[cfg(windows)]
    match win_ui::BleDiscoveryWatcher::start() {
        Ok((watcher, rx)) => return (Some(rx), Some(watcher)),
        Err(e) => log::warn!("BLE watcher start failed -> falling back to always-awake AWDL: {e}"),
    }
    #[cfg(not(windows))]
    log::warn!("BLE monitoring is unavailable on this platform. AWDL will stay awake.");
    (None, None)
}

async fn queue_connect(
    cmd_tx: &SyncSender<EngineCommand>, ip: Ipv6Addr, port: u16,
    deadline: tokio::time::Instant,
) -> Result<tokio::sync::oneshot::Receiver<std::io::Result<TcpBridgeStream>>, SendError> {
    let (reply, result) = tokio::sync::oneshot::channel();
    let mut command = EngineCommand::Connect { ip, port, reply };
    while tokio::time::Instant::now() < deadline {
        match cmd_tx.try_send(command) {
            Ok(()) => return Ok(result),
            Err(mpsc::TrySendError::Disconnected(_)) => return Err(SendError::EngineStopped),
            Err(mpsc::TrySendError::Full(pending)) => command = pending,
        }
        tokio::time::sleep_until(deadline.min(tokio::time::Instant::now() + CONNECT_BUSY_RETRY)).await;
    }
    Err(SendError::ConnectTimeout)
}

async fn connect_peer_tls(
    cmd_tx: SyncSender<EngineCommand>,
    connector: tokio_rustls::TlsConnector,
    ip: Ipv6Addr,
    port: u16,
) -> Result<tokio_rustls::client::TlsStream<TcpBridgeStream>, SendError> {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(15);
    let reply_rx = queue_connect(&cmd_tx, ip, port, deadline).await?;
    let tcp = match tokio::time::timeout_at(deadline, reply_rx).await {
        Ok(Ok(Ok(s))) => s,
        Ok(Ok(Err(e))) if e.kind() == std::io::ErrorKind::TimedOut => return Err(SendError::ConnectTimeout),
        Ok(Ok(Err(e))) => {
            log::warn!("Outbound TCP connect to {ip} failed: {e}");
            return Err(SendError::ConnectFailed);
        }
        Ok(Err(_)) => return Err(SendError::EngineStopped),
        Err(_) => return Err(SendError::ConnectTimeout),
    };
    match tokio::time::timeout(Duration::from_secs(15), tls::connect_ip(&connector, ip, tcp)).await {
        Ok(Ok(s)) => Ok(s),
        Ok(Err(e)) => {
            log::warn!("Outbound TLS handshake to {ip} failed: {e}");
            Err(SendError::TlsFailed)
        }
        Err(_) => Err(SendError::TlsTimeout),
    }
}

/// 역방향 송신용 TCP+TLS 연결: iPhone `sharingd`가 BLE 깨우기 직후 8770 리스너를 여는 중이면
/// 첫 SYN에 TCP RST(`ConnectionRefused`)가 올 수 있으므로 BLE/mDNS를 유지하며 최대 12초 재시도한다.
async fn connect_peer_tls_retrying(
    cmd_tx: SyncSender<EngineCommand>,
    connector: tokio_rustls::TlsConnector,
    advertised: Arc<Mutex<AdvertisedPeers>>,
    peer: &PeerInfo,
) -> Result<(tokio_rustls::client::TlsStream<TcpBridgeStream>, u16), SendError> {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(12);
    let mut attempt = 0u32;
    let ip = peer.ip;
    let (tcp, connected_port) = loop {
        attempt += 1;
        let port = lock(&advertised).port_for(peer, Instant::now());
        let reply_rx = queue_connect(&cmd_tx, ip, port, deadline).await?;
        match tokio::time::timeout_at(deadline, reply_rx).await {
            Ok(Ok(Ok(s))) => break (s, port),
            Ok(Ok(Err(e))) if e.kind() == std::io::ErrorKind::WouldBlock => {
                tokio::time::sleep_until(deadline.min(tokio::time::Instant::now() + CONNECT_BUSY_RETRY)).await;
            }
            Ok(Ok(Err(e))) if e.kind() == std::io::ErrorKind::ConnectionRefused => {
                let left = deadline.saturating_duration_since(tokio::time::Instant::now());
                if left <= Duration::from_millis(500) {
                    log::warn!("Outbound TCP connect to [{ip}]:{port} refused after {attempt} attempt(s): {e}");
                    return Err(SendError::ConnectFailed);
                }
                if attempt == 1 || attempt.is_multiple_of(5) {
                    log::info!(
                        "Outbound TCP to [{ip}]:{port} refused (peer waking up, attempt {attempt}) -> nudging mDNS/BLE & retrying"
                    );
                }
                let _ = cmd_tx.try_send(EngineCommand::NudgePeer);
                tokio::time::sleep(Duration::from_millis(450).min(left)).await;
            }
            Ok(Ok(Err(e))) if e.kind() == std::io::ErrorKind::TimedOut => return Err(SendError::ConnectTimeout),
            Ok(Ok(Err(e))) => {
                log::warn!("Outbound TCP connect to [{ip}]:{port} failed: {e}");
                return Err(SendError::ConnectFailed);
            }
            Ok(Err(_)) => return Err(SendError::EngineStopped),
            Err(_) => return Err(SendError::ConnectTimeout),
        }
    };
    match tokio::time::timeout(Duration::from_secs(15), tls::connect_ip(&connector, ip, tcp)).await {
        Ok(Ok(s)) => Ok((s, connected_port)),
        Ok(Err(e)) => {
            log::warn!("Outbound TLS handshake to {ip} failed: {e}");
            Err(SendError::TlsFailed)
        }
        Err(_) => Err(SendError::TlsTimeout),
    }
}

fn map_client_error(err: airdrop_stack::Error) -> SendError {
    match err {
        airdrop_stack::Error::PeerIdentityChanged => SendError::PeerIdentityChanged,
        airdrop_stack::Error::Cancelled => SendError::Cancelled,
        airdrop_stack::Error::Io(e) if e.kind() == std::io::ErrorKind::Interrupted => SendError::Cancelled,
        airdrop_stack::Error::Http(s) if s.eq_ignore_ascii_case("Transfer cancelled") => SendError::Cancelled,
        airdrop_stack::Error::Http(s) if s.contains("declined") => SendError::PeerDeclined,
        airdrop_stack::Error::Http(s) => {
            if let Some(code) = s
                .rsplit_once("HTTP ")
                .and_then(|(_, rest)| rest.trim_end_matches(')').parse::<u16>().ok())
            {
                SendError::RejectedHttp(code)
            } else {
                SendError::Other(s)
            }
        }
        other => SendError::Other(other.to_string()),
    }
}

/// mDNS 인스턴스 이름: MAC 기반 12자리 16진수.
fn instance_id(mac: MacAddr) -> String {
    mac.iter().map(|b| format!("{b:02x}")).collect()
}

fn smol_now(epoch: Instant) -> smoltcp::time::Instant {
    smoltcp::time::Instant::from_micros(epoch.elapsed().as_micros() as i64)
}

async fn ask_loop(
    mut ask_rx: tokio::sync::mpsc::Receiver<PendingAsk>,
    mode: AskMode,
    events: SyncSender<PipelineEvent>,
) {
    while let Some(mut ask) = ask_rx.recv().await {
        let deadline = ask.deadline();
        if ask.is_closed() {
            continue;
        }
        let decision = match &mode {
            AskMode::AutoAccept => AskDecision::Accept,
            AskMode::Channel(tx) => tokio::select! {
                biased;
                () = ask.closed() => continue,
                slot = tokio::time::timeout_at(deadline, tx.reserve()) => match slot {
                    Ok(Ok(permit)) => {
                        if !ask.is_closed() {
                            permit.send(ask);
                        }
                        continue;
                    }
                    Ok(Err(_)) => AskDecision::Decline,
                    Err(_) => continue,
                },
            },
            #[cfg(windows)]
            AskMode::Toast { aumid } => {
                let aumid = aumid.clone();
                let toast_info = ask.info.clone();
                tokio::task::spawn_blocking(move || toast_decide(&aumid, &toast_info, deadline))
                    .await
                    .unwrap_or(AskDecision::Decline)
            }
        };
        let info = ask.info.clone();
        if ask.respond(decision) {
            if info.files.is_empty() && !info.items.is_empty() {
                log::info!("Ask items({}) -> {decision:?}", info.items.len());
            } else {
                log::info!("Ask {:?} -> {decision:?}", info.files.iter().map(|f| &f.name).collect::<Vec<_>>());
            }
            let delivery = deliver_event(&events, PipelineEvent::AskDecided { info, decision });
            tokio::pin!(delivery);
            // While this decision waits for the UI, reject new work before asking for approval.
            loop {
                tokio::select! {
                    biased;
                    _ = &mut delivery => break,
                    next = ask_rx.recv() => match next {
                        Some(next) => next.reject_busy(),
                        None => {
                            delivery.await;
                            return;
                        }
                    }
                }
            }
        }
    }
}

/// Ask 요약 문자열 (Toast 본문).
pub fn ask_summary(info: &AskInfo) -> String {
    match info.files.as_slice() {
        [] => match info.items.as_slice() {
            [] => "0 files".into(),
            [one] => truncate_item(one, 64),
            [first, rest @ ..] => format!("{} (+{} more)", truncate_item(first, 48), rest.len()),
        },
        [one] => one.name.clone(),
        [first, rest @ ..] => format!("{} (+{} more)", first.name, rest.len()),
    }
}

fn truncate_item(s: &str, max_chars: usize) -> String {
    let single: String = s.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut out: String = single.chars().take(max_chars).collect();
    if single.chars().count() > max_chars {
        out.push_str("...");
    }
    out
}

#[cfg(windows)]
fn toast_decide(_aumid: &str, info: &AskInfo, deadline: tokio::time::Instant) -> AskDecision {
    let now = tokio::time::Instant::now();
    if now >= deadline {
        return AskDecision::Decline;
    }
    let sender = info
        .sender_computer_name
        .as_deref()
        .or(info.sender_model_name.as_deref())
        .unwrap_or("iPhone");
    let summary = ask_summary(info);
    log::info!("AirDrop accept dialog shown: sender=\"{sender}\", files=\"{summary}\"");
    match win_ui::prompt_accept_dialog(sender, &summary, deadline.saturating_duration_since(now)) {
        win_ui::Decision::Accept => AskDecision::Accept,
        win_ui::Decision::Decline => AskDecision::Decline,
    }
}

// Sequential callers bound the number of waiting reporters. A full UI queue never parks a Tokio worker.
async fn deliver_event(events: &SyncSender<PipelineEvent>, event: PipelineEvent) -> bool {
    match events.try_send(event) {
        Ok(()) => true,
        Err(mpsc::TrySendError::Disconnected(_)) => false,
        Err(mpsc::TrySendError::Full(event)) => {
            let events = events.clone();
            tokio::task::spawn_blocking(move || events.send(event).is_ok()).await.unwrap_or(false)
        }
    }
}

async fn forward_receiver_events(
    mut rx: async_mpsc::Receiver<ReceiverEvent>,
    events: SyncSender<PipelineEvent>,
    inbound_upload: Arc<AtomicBool>,
    upload_failed: Arc<AtomicBool>,
) {
    while let Some(ev) = rx.recv().await {
        // 엔진의 BA 정지 감시가 "데이터가 와야 하는 구간"을 알 수 있게 업로드 진행 여부를 공유한다.
        match ev {
            ReceiverEvent::UploadProgress { .. } => inbound_upload.store(true, Ordering::Relaxed),
            ReceiverEvent::UploadCompleted(..) => inbound_upload.store(false, Ordering::Relaxed),
            ReceiverEvent::UploadFailed(_) => {
                inbound_upload.store(false, Ordering::Relaxed);
                upload_failed.store(true, Ordering::Release);
            }
            ReceiverEvent::AskTimedOut(_) | ReceiverEvent::ItemsAccepted(_) => {}
        }
        if matches!(ev, ReceiverEvent::UploadProgress { .. }) {
            let _ = events.try_send(PipelineEvent::Receiver(ev));
        } else if !deliver_event(&events, PipelineEvent::Receiver(ev)).await {
            break;
        }
    }
}

/// [`AdaptiveTxRate`]가 평가 창의 시작점으로 잡아 두는 누적 카운터.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct LinkSample {
    data_rx: u64,
    data_rx_retry: u64,
    tx_errors: u64,
    master_switches: u64,
}

impl From<&EngineStats> for LinkSample {
    fn from(stats: &EngineStats) -> Self {
        Self {
            data_rx: stats.addressed_data_rx,
            data_rx_retry: stats.data_rx_retry,
            tx_errors: stats.tx_errors,
            master_switches: stats.master_switches,
        }
    }
}

/// 5 GHz 유니캐스트 프레임의 적응형 송신 속도 제어기.
///
/// 수신 프레임 [`RATE_WINDOW_FRAMES`]개마다 재전송 비율을 평가해, 연속 [`RATE_HEALTHY_WINDOWS`]개 창이
/// 건강하면 [`ADAPTIVE_RATES`]를 한 단계 올린다. 재전송 급증(>35%), 송신 오류, 마스터 전환, 5 GHz 이탈,
/// 유휴 상태에서는 즉시 첫 단계로 돌아간다. 송신 완료 통지가 없으므로 수신 재전송 비율을 링크 품질로 쓴다.
#[derive(Debug, Default)]
struct AdaptiveTxRate {
    max_tx_rate: Option<TxRate>,
    level: usize,
    healthy_windows: u8,
    /// 현재 평가 창의 시작 표본. 5 GHz 링크 밖에서는 `None`.
    window: Option<LinkSample>,
    /// 마지막으로 본 `data_rx`와 그 값이 마지막으로 늘어난 시각.
    progress: Option<(u64, Instant)>,
}

impl AdaptiveTxRate {
    fn rate(&self) -> TxRate {
        ADAPTIVE_RATES[self.level]
    }

    fn observe(&mut self, stats: &EngineStats, five_ghz: bool, now: Instant) {
        let sample = LinkSample::from(stats);
        let (Some(base), true) = (self.window, five_ghz) else {
            // 5 GHz 링크를 벗어나면 다음 링크는 처음부터 다시 검증한다.
            *self = Self { max_tx_rate: self.max_tx_rate, window: five_ghz.then_some(sample), progress: Some((sample.data_rx, now)), ..Self::default() };
            return;
        };
        let progress_at = match self.progress {
            Some((data_rx, at)) if data_rx == sample.data_rx => at,
            _ => now,
        };
        self.progress = Some((sample.data_rx, progress_at));
        let frames = sample.data_rx.saturating_sub(base.data_rx);
        let retries = sample.data_rx_retry.saturating_sub(base.data_rx_retry);
        let fallback = if sample.tx_errors != base.tx_errors {
            Some("TX error")
        } else if sample.master_switches != base.master_switches {
            Some("master switch")
        } else if retries * 100 > RATE_FALLBACK_RETRY_PCT * frames.max(RATE_SPIKE_MIN_FRAMES) {
            Some("retry spike")
        } else if now.saturating_duration_since(progress_at) >= RATE_IDLE_RESET {
            Some("idle link")
        } else {
            None
        };
        if let Some(reason) = fallback {
            if self.level != 0 {
                log::info!("Adaptive TX rate: {:?} -> {:?} ({reason})", self.rate(), ADAPTIVE_RATES[0]);
            }
            self.level = 0;
            self.healthy_windows = 0;
            self.window = Some(sample);
            return;
        }
        if frames < RATE_WINDOW_FRAMES {
            return;
        }
        self.window = Some(sample);
        if retries * 100 > RATE_STEP_UP_RETRY_PCT * frames {
            self.healthy_windows = 0;
        } else if self.level + 1 < ADAPTIVE_RATES.len()
            && self.max_tx_rate.is_none_or(|cap| self.rate() != cap)
        {
            self.healthy_windows += 1;
            if self.healthy_windows >= RATE_HEALTHY_WINDOWS {
                self.level += 1;
                self.healthy_windows = 0;
                log::info!("Adaptive TX rate: stepped up to {:?}", self.rate());
            }
        }
    }
}

/// 벌크 AirDrop 데이터 스트리밍 감지기.
///
/// TCP 연결이 열려 있고 유니캐스트 데이터 프레임(`data_rx` + 유니캐스트 `data_tx`)이 [`BULK_WINDOW`] 안에
/// [`BULK_MIN_FRAMES`]개 이상 진행하면 벌크로 판정하고 [`BULK_HOLD`] 동안 유지한다. 벌크 중에는 주기적
/// mDNS 알림·탐색 질의와 오프채널 스캔만 미루고, PSF/MIF 동기화 프레임은 건드리지 않는다.
#[derive(Debug, Default)]
struct BulkActivity {
    /// 현재 판정 창의 시작 카운터와 시각.
    window: Option<(u64, Instant)>,
    active_until: Option<Instant>,
}

impl BulkActivity {
    fn observe(&mut self, frames: u64, connected: bool, now: Instant) -> bool {
        if !connected {
            *self = Self::default();
            return false;
        }
        let (base, since) = *self.window.get_or_insert((frames, now));
        if frames.saturating_sub(base) >= BULK_MIN_FRAMES {
            self.active_until = Some(now + BULK_HOLD);
            self.window = Some((frames, now));
        } else if now.saturating_duration_since(since) >= BULK_WINDOW {
            self.window = Some((frames, now));
        }
        self.is_active(now)
    }

    fn is_active(&self, now: Instant) -> bool {
        self.active_until.is_some_and(|until| now < until)
    }
}

/// `Status(5s)` 로그용 송신 속도 표기 (`24M`, `54M`, ...).
fn tx_rate_label(rate: TxRate) -> &'static str {
    match rate {
        TxRate::Ofdm6M => "6M",
        TxRate::Ofdm12M => "12M",
        TxRate::Ofdm24M => "24M",
        TxRate::Ofdm54M => "54M",
        TxRate::HtMcs0 => "MCS0",
        TxRate::HtMcs7 => "MCS7",
        TxRate::Mcs { .. } => "MCS",
    }
}

/// 구간 재전송 비율(%, 반올림). 수신 프레임이 없으면 0.
fn retry_pct(retries: u64, frames: u64) -> u64 {
    (retries * 100 + frames / 2).checked_div(frames).unwrap_or(0)
}

/// [`BaStallWatchdog`]가 비교하는 누적 카운터.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct BaProgress {
    data_rx: u64,
    sync_frames: u64,
    unicast_tx: u64,
}

/// HW Block Ack 정지 감시.
///
/// RX BA 세션이 있는 동안 `data_rx`가 [`BA_STALL_TIMEOUT`] 내내 멈췄는데 라디오는 살아 있다는 증거가 있으면
/// 정지로 판정한다. 전송이 끝난 뒤의 유휴 세션을 정지로 오인하지 않도록, 데이터가 와야 하는 구간만 본다:
/// 수신 업로드 중에 동기화 프레임만 계속 들리거나, 유니캐스트를 계속 보내는데 응답이 전혀 없는 경우.
#[derive(Debug, Default)]
struct BaStallWatchdog {
    /// `data_rx`가 마지막으로 진행한 시점의 카운터와 시각. 세션이 없으면 `None`.
    mark: Option<(BaProgress, Instant)>,
}

impl BaStallWatchdog {
    fn observe(&mut self, progress: BaProgress, session_active: bool, rx_expected: bool, now: Instant) -> bool {
        let Some((mark, since)) = self.mark.filter(|(mark, _)| session_active && mark.data_rx == progress.data_rx) else {
            self.mark = session_active.then_some((progress, now));
            return false;
        };
        if now.saturating_duration_since(since) < BA_STALL_TIMEOUT {
            return false;
        }
        self.mark = Some((progress, now));
        (rx_expected && progress.sync_frames > mark.sync_frames)
            || progress.unicast_tx.saturating_sub(mark.unicast_tx) >= BA_STALL_MIN_UNICAST_TX
    }
}

/// Build a recipient-side DELBA (Category 3, Action 2) that releases our RX agreement with `peer`.
fn build_delba(peer: MacAddr, local: MacAddr, tid: u8, mac_sequence: u16) -> Vec<u8> {
    let mut frame = vec![0xd0, 0x00, 0x00, 0x00];
    frame.extend(peer);
    frame.extend(local);
    frame.extend(awdl_core::AWDL_BSSID);
    frame.extend(((mac_sequence & 0x0fff) << 4).to_le_bytes());
    frame.extend([3, 2]);
    // bit 11: initiator (0 = recipient), bits 12..15: TID
    frame.extend((u16::from(tid & 0x0f) << 12).to_le_bytes());
    frame.extend(DELBA_REASON_END_BA.to_le_bytes());
    frame
}

/// 선택된 AWDL 마스터의 최신 동기화 상태. 시각은 로컬 단조 시계 기준으로 고정한다.
struct MasterState {
    addr: MacAddr,
    peer: MacAddr,
    sync: SyncParams,
    election: ElectionParamsV2,
    schedule: AwSchedule,
    reference_tsf_us: u64,
    reference_local: Instant,
}

impl MasterState {
    /// 수신 시점 앵커에서 경과 시간을 더해 현재 로컬 TSF를 추정한다.
    fn now_tsf(&self, now: Instant) -> u64 {
        self.reference_tsf_us + now.saturating_duration_since(self.reference_local).as_micros() as u64
    }
}

/// 항상-슬레이브 AWDL 엔진. 라디오, 시계 동기화, smoltcp 스택을 소유한다.
struct AwdlEngine {
    phy: Box<dyn RadioPhy>,
    active_channel: u8,
    active_width: ChannelWidth,
    channel_since: Instant,
    mac: MacAddr,
    stack: NetStack,
    reorder: BaReorderBuffer,
    recent_unicast: VecDeque<(MacAddr, Option<u8>, u16, Instant)>,
    tx_rate: AdaptiveTxRate,
    ba_watchdog: BaStallWatchdog,
    /// HW BA가 정지했던 `(peer, tid)`. 엔진이 사는 동안 이 조합의 ADDBA는 거절한다.
    ba_blacklisted: HashSet<(MacAddr, u8)>,
    /// 정지한 세션의 상대에게 아직 보내지 못한 DELBA.
    pending_delba: Vec<(MacAddr, u8)>,
    /// 송신에 성공한 유니캐스트 데이터 프레임 수 (`data_tx`에서 멀티캐스트를 뺀 값).
    unicast_tx: u64,
    /// 수신 업로드가 진행 중인가 (수신기 이벤트 전달 태스크가 갱신).
    inbound_upload: Arc<AtomicBool>,
    upload_failed: Arc<AtomicBool>,
    clock: ClockSynchronizer,
    master: Option<MasterState>,
    arpa: Arpa,
    mac_seq: u16,
    awdl_seq: u16,
    tx_frame: Vec<u8>,
    epoch: Instant,
    last_action: Option<Instant>,
    send_psf: bool,
    always_awake: bool,
    awake_until: Option<Instant>,
    awake: bool,
    gating: TxGating,
    action_interval: Duration,
    awake_duration: Duration,
    ble_rx: Option<Receiver<BleWakeupEvent>>,
    receiver: Arc<AirDropReceiver>,
    acceptor: tokio_rustls::TlsAcceptor,
    connector: tokio_rustls::TlsConnector,
    controls: Arc<Mutex<RadioControls>>,
    cmd_tx: SyncSender<EngineCommand>,
    cmd_rx: Receiver<EngineCommand>,
    browsing: bool,
    require_mdns_id: bool,
    send_wakeup: bool,
    last_browse_query: Option<Instant>,
    active_awdl_peers: HashMap<MacAddr, Instant>,
    advertised: Arc<Mutex<AdvertisedPeers>>,
    probes: Arc<Mutex<ProbeState>>,
    pending_mdns_probe: bool,
    probe_limit: Arc<tokio::sync::Semaphore>,
    #[cfg(windows)]
    ble_adv: Option<win_ui::BleAirDropAdvertiser>,
    #[cfg(windows)]
    ble_advertising: bool,
    io: tokio::runtime::Handle,
    events: SyncSender<PipelineEvent>,
    stats: EngineStats,
    last_rx_at: Instant,
    rx_err_since: Option<Instant>,
    rx_err_count: u32,
    last_stats_log: Instant,
    last_announce: Option<Instant>,
    bulk: BulkActivity,
    /// 직전 `Status(5s)` 로그 시점의 `(data_rx, data_rx_retry)`.
    status_base: (u64, u64),
    /// 이번 상태 창에서 한 틱에 비운 RX 프레임 수의 최댓값.
    rx_batch_max: usize,
}

impl AwdlEngine {
    fn run(mut self, stop: &AtomicBool, tick: Duration) -> Result<EngineStats, PipelineError> {
        let ticker = Ticker::new();
        let result = loop {
            if stop.load(Ordering::SeqCst) {
                break Ok(());
            }
            match self.step(Instant::now()) {
                Ok(true) => {}
                Ok(false) => {
                    let wait = self.stack.held_ack_delay(smol_now(self.epoch))
                        .map_or(tick, |delay| tick.min(Duration::from_micros(delay.total_micros())));
                    if !wait.is_zero() {
                        ticker.sleep(wait);
                    }
                }
                Err(e) => break Err(e),
            }
        };
        if result.is_ok() && self.is_awake(Instant::now()) && self.awake {
            self.stack.goodbye();
            // Bound shutdown while waiting for a previously active peer's TX window.
            let deadline = Instant::now() + Duration::from_secs(1);
            while self.stats.action_tx > 0 && self.is_awake(Instant::now())
                && !self.tx_gate(Instant::now()) && Instant::now() < deadline {
                ticker.sleep(Duration::from_millis(1));
            }
            self.stack.device.set_tx_gate(self.tx_gate(Instant::now()));
            self.stack.poll(smol_now(self.epoch));
            if let Err(e) = self.flush_data_tx() {
                log::debug!("Goodbye flush skipped: {e}");
            }
        }
        for (peer, tid) in self.reorder.session_keys().collect::<Vec<_>>() {
            self.stop_rx_ba(peer, tid, Instant::now());
        }
        let stopped = PipelineEvent::EngineStopped(result.as_ref().err().map(|e| e.to_string()));
        // The engine has stopped accepting connections. shutdown() closes the reader before join().
        let _ = self.events.send(stopped);
        log::info!("AWDL engine stopped: {:?}", self.stats);
        result.map(|()| self.stats)
    }

    fn step(&mut self, now: Instant) -> Result<bool, PipelineError> {
        if self.upload_failed.swap(false, Ordering::Acquire) {
            self.reset_after_failed_upload(now);
        }
        self.poll_ble(now);
        self.poll_commands(now);
        self.maintain_channel(now)?;
        let prev_rx = self.stats.frames_rx;
        let prev_tx = self.stats.data_tx;
        let mut rx_batch = 0usize;
        for _ in 0..MAX_RX_PER_TICK {
            let frame = match self.phy.rx() {
                Ok(frame) => frame,
                Err(e) => {
                    self.stats.rx_errors += 1;
                    self.rx_err_count = self.rx_err_count.saturating_add(1);
                    let since = *self.rx_err_since.get_or_insert(now);
                    if self.rx_err_count == 1 || self.rx_err_count.is_multiple_of(100) {
                        log::warn!("PHY RX error: {e} ({} consecutive)", self.rx_err_count);
                    }
                    if matches!(e, PhyError::NotReady) || now.duration_since(since) >= RX_ERROR_TIMEOUT {
                        return Err(PhyError::NotReady.into());
                    }
                    break;
                }
            };
            self.rx_err_since = None;
            self.rx_err_count = 0;
            let Some(frame) = frame else { break };
            rx_batch += 1;
            self.last_rx_at = now;
            self.handle_rx(frame, now)?;
        }
        self.rx_batch_max = self.rx_batch_max.max(rx_batch);
        for (peer, tid) in self.reorder.expired_sessions(now) {
            self.stop_rx_ba(peer, tid, now);
        }
        let expired = self.reorder.flush_expired(now, BA_REORDER_TIMEOUT);
        self.deliver_data_frames(expired, now);
        if self.gating == TxGating::AvailabilityWindow
            && now.duration_since(self.last_rx_at) >= RX_WATCHDOG_TIMEOUT
        {
            self.stats.watchdog_checks += 1;
            self.phy.health_check()?;
            self.last_rx_at = now;
        }
        self.update_awake(now);

        let gate = self.tx_gate(Instant::now());
        self.stack.device.set_tx_gate(gate);
        // iOS `awdl0`이 데이터 프레임을 받기 전에 우리 MAC을 피어 테이블에 등록할 수 있도록
        // 항상 PSF/MIF 액션 프레임을 먼저 송신한 뒤 데이터를 내보낸다.
        self.maybe_send_action(Instant::now())?;
        let five_ghz = self.phy.capabilities().supports_5ghz && self.active_channel > 14;
        self.tx_rate.observe(&self.stats, five_ghz, now);
        self.check_ba_stall(now)?;
        let connections = self.stack.active_connections();
        let bulk = self.bulk.observe(self.stats.data_rx + self.unicast_tx, connections > 0, now);
        self.send_periodic_discovery(now, connections, bulk);
        for stream in self.stack.poll(smol_now(self.epoch)) {
            self.spawn_connection(stream, now);
        }
        // 수동 탐색 중이 아니더라도 주변 iPhone의 mDNS 알림이 들리면 미리 캐시에 채워둔다.
        for (id, ip) in self.stack.take_departed_peers() {
            lock(&self.advertised).0.retain(|ad| !(ad.peer.ip == ip && ad.peer.id.eq_ignore_ascii_case(&id)));
            lock(&self.probes).forget(&id, ip);
            let _ = self.events.try_send(PipelineEvent::PeerLost { id, ip });
        }
        lock(&self.probes).publish_ready(&self.events);
        let discovered = self.stack.take_discovered_peers();
        self.handle_discovered_peers(discovered, now);
        self.flush_data_tx()?;
        if now.duration_since(self.last_stats_log) >= Duration::from_secs(5) {
            self.last_stats_log = now;
            let link_health = self.take_link_health(now);
            // Hardware diagnostics: a few control reads, at most once per status window.
            let diag = self.phy.diag_summary().map_or_else(String::new, |s| format!(" diag={s}"));
            log::info!(
                "Status(5s): awake={} ch={} bw={:?} rx_80211={} data_frames_rx={} rx_errors={} watchdog_checks={} awdl_sync={} action_tx={} ba_ok={} data_rx={} (retry={}) data_tx={} (busy={}) rx_rate={:?} master={} {link_health}{diag}",
                self.awake,
                self.active_channel,
                self.active_width,
                self.stats.frames_rx,
                self.stats.data_frames_rx,
                self.stats.rx_errors,
                self.stats.watchdog_checks,
                self.stats.sync_frames,
                self.stats.action_tx,
                self.stats.addba_accepted,
                self.stats.data_rx,
                self.stats.data_rx_retry,
                self.stats.data_tx,
                self.stats.tx_busy,
                self.stats.last_rx_rate,
                self.master.as_ref().map_or_else(|| "none".into(), |m| fmt_mac(&m.addr)),
            );
        }
        Ok(self.stats.frames_rx != prev_rx || self.stats.data_tx != prev_tx)
    }

    /// 주기적 mDNS 알림과 탐색 질의. 필수 PSF/MIF 동기화 프레임은 [`Self::maybe_send_action`]이 따로 보내므로
    /// 여기서 무엇을 미루든 피어 동기화에는 영향이 없다.
    ///
    /// `bulk`(벌크 AirDrop 데이터 스트리밍 중)이면 알림은 생략하고 탐색 질의는 [`BULK_DISCOVERY_INTERVAL`]로
    /// 늦춰 5 GHz 에어타임을 TCP 페이로드와 ACK에 남긴다. 사용자가 직접 요청한 질의(`poll_commands`)와
    /// 수신된 mDNS 응답 처리는 그대로다.
    fn send_periodic_discovery(&mut self, now: Instant, connections: usize, bulk: bool) {
        if self.awake
            && self.master.is_some()
            && self.last_action.is_some()
            && connections == 0
            && !bulk
            && self.last_announce.is_none_or(|t| now.duration_since(t) >= REANNOUNCE_INTERVAL)
        {
            self.stack.announce();
            self.last_announce = Some(now);
        }
        if self.browsing {
            self.extend_awake(now);
            let interval = if bulk { BULK_DISCOVERY_INTERVAL } else { REANNOUNCE_INTERVAL };
            if self.awake
                && (self.master.is_some() || self.gating == TxGating::Always)
                && self.last_browse_query.is_none_or(|t| now.duration_since(t) >= interval)
            {
                self.broadcast_browse_queries(now);
                self.last_browse_query = Some(now);
            }
        }
    }

    fn ba_label(&self) -> &'static str {
        if self.reorder.session_keys().next().is_some() {
            "active"
        } else if !self.ba_blacklisted.is_empty() {
            "blacklisted"
        } else {
            "off"
        }
    }

    /// `Status(5s)` 줄의 링크 상태 요약을 만들고 5초 창(재전송 기준점, RX 배치 최댓값)을 새로 시작한다.
    fn take_link_health(&mut self, now: Instant) -> String {
        let (base_rx, base_retry) = self.status_base;
        let frames = self.stats.addressed_data_rx.saturating_sub(base_rx);
        let retries = self.stats.data_rx_retry.saturating_sub(base_retry);
        let line = format!(
            "tx_rate={} ba={} retry_5s={}% ({retries}/{frames}) rx_batch_max={} bulk={}",
            tx_rate_label(self.tx_rate.rate()),
            self.ba_label(),
            retry_pct(retries, frames),
            self.rx_batch_max,
            self.bulk.is_active(now),
        );
        self.status_base = (self.stats.addressed_data_rx, self.stats.data_rx_retry);
        self.rx_batch_max = 0;
        line
    }

    fn sync_ble_advertiser(&mut self) {
        #[cfg(windows)]
        {
            if !self.ble_advertising {
                return;
            }
            // 블루투스가 꺼졌다 켜지면 publisher는 Aborted로 남으므로 버리고 새로 시작한다.
            if self.ble_adv.as_ref().is_some_and(|adv| !adv.is_active()) {
                log::info!("BLE AirDrop wakeup advertiser aborted (radio off?); recreating");
                self.ble_adv = None;
            }
            if self.browsing || self.send_wakeup {
                if self.ble_adv.is_none() {
                    match win_ui::BleAirDropAdvertiser::start() {
                        Ok(adv) => {
                            log::info!("BLE AirDrop wakeup advertiser started");
                            self.ble_adv = Some(adv);
                        }
                        Err(e) => log::warn!("BLE advertiser skipped (Wi-Fi-only browse): {e}"),
                    }
                }
            } else if self.ble_adv.take().is_some() {
                log::info!("BLE AirDrop wakeup advertiser stopped");
            }
        }
    }

    fn broadcast_browse_queries(&mut self, now: Instant) {
        self.stack.send_mdns_query();
        self.active_awdl_peers.retain(|_, seen| now.saturating_duration_since(*seen) < ACTIVE_PEER_TTL);
        if !self.send_wakeup {
            self.probe_advertisements(now, true);
        }
        let advertised = lock(&self.advertised);
        for &mac in self.active_awdl_peers.keys() {
            let ip = airdrop_stack::net::eui64_link_local(mac);
            self.stack.send_mdns_query_to(ip);
            if !self.send_wakeup && !self.require_mdns_id && !advertised.recent(now).any(|p| p.ip == ip) {
                self.try_probe(instance_id(mac), ip, airdrop_stack::net::AIRDROP_PORT, now, ProbeSource::Awdl);
            }
        }
    }

    /// Returns false when the probe needs to wait for a free slot.
    fn try_probe(&self, id: String, ip: Ipv6Addr, port: u16, now: Instant, source: ProbeSource) -> bool {
        let key = format!("{ip}:{port}");
        let advertised_id = matches!(source, ProbeSource::Mdns).then_some(id.as_str());
        let mut probes = lock(&self.probes);
        if probes.suppresses(&key, advertised_id, now) {
            return true;
        }
        let Ok(permit) = self.probe_limit.clone().try_acquire_owned() else {
            return false;
        };
        let guard = ProbeGuard::start(&self.probes, &mut probes, key, advertised_id);
        drop(probes);
        log::info!("Probing AirDrop peer {id} at [{ip}]:{port}");
        let cmd_tx = self.cmd_tx.clone();
        let connector = self.connector.clone();
        self.io.spawn(async move {
            let Ok(Ok(tls_stream)) = tokio::time::timeout(
                Duration::from_secs(8),
                connect_peer_tls(cmd_tx, connector, ip, port),
            )
            .await
            else {
                return;
            };
            match tokio::time::timeout(
                Duration::from_secs(6),
                client::discover_tls(tls_stream, id.clone(), ip, port),
            )
            .await
            {
                Ok(Ok(mut info)) => {
                    let mut probes = lock(&guard.state);
                    if !guard.mark_ok(&mut probes, &mut info) {
                        return;
                    }
                    log::info!(
                        "Discovered peer {} ({:?}, {:?}, discoverable={}, cert_pinned={})",
                        info.id,
                        info.computer_name,
                        info.model_name,
                        info.discoverable,
                        info.cert_sha256.is_some(),
                    );
                    // The engine publishes after processing goodbyes. The permit bounds the queue.
                    probes.ready.push_back((info, permit));
                }
                Ok(Err(e)) => log::debug!("/Discover to {id} failed: {e}"),
                Err(_) => log::debug!("/Discover to {id} timed out"),
            }
        });
        true
    }

    fn poll_commands(&mut self, now: Instant) {
        let controls = std::mem::take(&mut *lock(&self.controls));
        if let Some(active) = controls.send_wakeup {
            self.send_wakeup = active;
            if active {
                self.extend_awake(now);
                self.stack.send_mdns_query();
            }
            self.sync_ble_advertiser();
        }
        if let Some(active) = controls.browsing {
            self.browsing = active;
            if active {
                log::info!("AirDrop peer browsing started");
                lock(&self.probes).holds.clear();
                self.last_browse_query = None;
                self.extend_awake(now);
                self.sync_ble_advertiser();
                self.broadcast_browse_queries(now);
                self.last_browse_query = Some(now);
            } else {
                log::info!("AirDrop peer browsing stopped");
                self.sync_ble_advertiser();
            }
        }
        for _ in 0..ENGINE_COMMAND_CAPACITY {
            let Ok(cmd) = self.cmd_rx.try_recv() else { break };
            match cmd {
                EngineCommand::NudgePeer => {
                    self.extend_awake(now);
                    self.stack.send_mdns_query();
                    self.active_awdl_peers.retain(|_, seen| now.saturating_duration_since(*seen) < ACTIVE_PEER_TTL);
                    for &mac in self.active_awdl_peers.keys() {
                        self.stack.send_mdns_query_to(airdrop_stack::net::eui64_link_local(mac));
                    }
                }
                EngineCommand::Connect { ip, port, reply } => {
                    self.extend_awake(now);
                    self.stack.connect_with_reply(ip, port, smol_now(self.epoch), reply);
                }
            }
        }
    }

    fn handle_discovered_peers(&mut self, peers: Vec<DiscoveredPeer>, now: Instant) {
        for peer in peers {
            if !peer.ip.is_unicast_link_local() || peer.ip == self.stack.link_local() || peer.port == 0 {
                continue;
            }
            log::info!("mDNS discovered AirDrop peer {} at [{}]:{}", peer.id, peer.ip, peer.port);
            let pending = self.send_wakeup || !self.try_probe(peer.id.clone(), peer.ip, peer.port, now, ProbeSource::Mdns);
            self.pending_mdns_probe |= pending;
            lock(&self.advertised).remember(peer, now, pending);
        }
        if !self.send_wakeup && self.pending_mdns_probe && self.probe_limit.available_permits() > 0 {
            self.probe_advertisements(now, false);
        }
    }

    fn probe_advertisements(&mut self, now: Instant, browse: bool) {
        let mut advertised = lock(&self.advertised);
        advertised.0.retain(|ad| now.saturating_duration_since(ad.seen) < ACTIVE_PEER_TTL);
        self.pending_mdns_probe = false;
        for ad in &mut advertised.0 {
            if ad.pending || browse {
                let peer = &ad.peer;
                ad.pending = !self.try_probe(peer.id.clone(), peer.ip, peer.port, now, ProbeSource::Mdns);
                self.pending_mdns_probe |= ad.pending;
            }
        }
    }

    fn poll_ble(&mut self, now: Instant) {
        let Some(rx) = &self.ble_rx else { return };
        let mut seen = false;
        let mut disconnected = false;
        loop {
            match rx.try_recv() {
                Ok(ev) => {
                    seen = true;
                    let _ = self.events.try_send(PipelineEvent::BleWakeup(ev));
                }
                Err(mpsc::TryRecvError::Empty) => break,
                Err(mpsc::TryRecvError::Disconnected) => {
                    disconnected = true;
                    break;
                }
            }
        }
        if disconnected {
            log::warn!("BLE watcher stopped -> switching to always-awake Wi-Fi-only AWDL");
            self.ble_rx = None;
            self.always_awake = true;
            return;
        }
        if seen {
            self.extend_awake(now);
        }
    }

    fn extend_awake(&mut self, now: Instant) {
        self.awake_until = Some(now + self.awake_duration);
    }

    fn is_awake(&self, now: Instant) -> bool {
        self.always_awake || self.browsing || self.send_wakeup
            || self.stack.active_connections() > 0 || self.awake_until.is_some_and(|t| now < t)
    }

    fn update_awake(&mut self, now: Instant) {
        let awake = self.is_awake(now);
        if awake == self.awake {
            return;
        }
        self.awake = awake;
        if awake {
            log::info!("AWDL awake (channel {})", self.active_channel);
            self.stack.announce();
            let _ = self.events.try_send(PipelineEvent::Awake);
        } else {
            log::info!("AWDL idle");
            let _ = self.events.try_send(PipelineEvent::Asleep);
        }
    }

    fn deliver_data_frames(&mut self, frames: Vec<(MacAddr, MacAddr, Vec<u8>)>, now: Instant) {
        for (destination, source, ethernet) in frames {
            if source == self.mac {
                continue;
            }
            let unicast = destination == self.mac;
            if self.stack.device.push_rx_frame_owned(ethernet) {
                self.stats.data_rx += 1;
                if unicast && !self.always_awake {
                    self.extend_awake(now);
                }
            }
        }
    }

    fn handle_rx(&mut self, rx: RxFrame, now: Instant) -> Result<(), PhyError> {
        self.stats.frames_rx += 1;
        let frame = rx.payload.as_slice();
        let is_data = frame.first().is_some_and(|fc| fc & 0x0c == 0x08);
        self.stats.data_frames_rx += u64::from(is_data);
        if let Ok(action) = ActionFrame::parse(frame) {
            if action.source != self.mac {
                self.handle_action(&action, &rx, now)?;
            }
            return Ok(());
        }
        if let Ok(Some(request)) = detect_addba_request(frame) {
            if request.destination == self.mac {
                self.handle_addba(&request, now)?;
            }
            return Ok(());
        }
        if let Ok(Some(delba)) = detect_delba(frame) {
            if delba.destination == self.mac {
                if delba.initiator {
                    if self.reorder.has_session(delba.source, delba.tid) {
                        self.stop_rx_ba(delba.source, delba.tid, now);
                    }
                    log::info!("DELBA received: peer={} tid={}", fmt_mac(&delba.source), delba.tid);
                } else {
                    log::debug!("DELBA for TX session: peer={} tid={}", fmt_mac(&delba.source), delba.tid);
                }
            }
            return Ok(());
        }
        if let Ok(Some(bar)) = detect_bar(frame) {
            if bar.destination == self.mac {
                let flushed = self.reorder.on_bar(bar.source, bar.tid, bar.starting_sequence_number, now);
                self.deliver_data_frames(flushed, now);
            }
            return Ok(());
        }
        if is_data && frame.get(4..10) == Some(&self.mac) {
            self.stats.addressed_data_rx += 1;
            self.stats.last_rx_rate = rx.rx_rate;
            if frame.get(1).is_some_and(|b| b & 0x08 != 0) {
                self.stats.data_rx_retry += 1;
            }
        }
        if let Ok(decoded) = decode_data_frames_with_meta(frame) {
            if decoded.destination == self.mac
                && !decoded.qos_tid.is_some_and(|tid| self.reorder.has_session(decoded.source, tid))
            {
                // Without Block Ack, a repeated MPDU must not become another TCP ACK or SYN.
                let key = (decoded.source, decoded.qos_tid);
                if let Some(i) = self.recent_unicast.iter().position(|&(src, tid, _, _)| (src, tid) == key) {
                    let (_, _, seq, at) = self.recent_unicast[i];
                    if frame[1] & 0x08 != 0 && seq == decoded.mac_sequence
                        && now.saturating_duration_since(at) < Duration::from_secs(1)
                    {
                        return Ok(());
                    }
                    self.recent_unicast.remove(i);
                }
                if self.recent_unicast.len() == 32 {
                    self.recent_unicast.pop_back();
                }
                self.recent_unicast.push_front((key.0, key.1, decoded.mac_sequence, now));
            }
            if decoded.destination == self.mac && let Some(tid) = decoded.qos_tid {
                let ordered = self.reorder.receive(decoded.source, tid, decoded.mac_sequence, decoded.frames, now);
                self.deliver_data_frames(ordered, now);
            } else {
                self.deliver_data_frames(decoded.frames, now);
            }
        }
        Ok(())
    }

    fn reset_after_failed_upload(&mut self, now: Instant) {
        self.tx_rate = AdaptiveTxRate { max_tx_rate: self.phy.capabilities().max_tx_rate, ..Default::default() };
        self.bulk = BulkActivity::default();
        self.ba_watchdog = BaStallWatchdog::default();
        self.last_announce = None;
        self.last_browse_query = None;
        self.ba_blacklisted.clear();
        for (peer, tid) in self.reorder.session_keys().collect::<Vec<_>>() {
            self.stop_rx_ba(peer, tid, now);
            self.pending_delba.push((peer, tid));
        }
    }

    fn stop_rx_ba(&mut self, peer: MacAddr, tid: u8, now: Instant) {
        if let Err(e) = self.phy.stop_rx_ba(peer, tid) {
            log::warn!("RX BA stop failed for {} TID {tid}: {e}", fmt_mac(&peer));
        }
        let flushed = self.reorder.stop_session(peer, tid);
        self.deliver_data_frames(flushed, now);
    }

    /// HW BA 정지를 감지하면 세션을 내리고 DELBA를 보낸 뒤, 그 `(peer, tid)`의 ADDBA를 더는 받지 않는다.
    fn check_ba_stall(&mut self, now: Instant) -> Result<(), PhyError> {
        let progress = BaProgress {
            data_rx: self.stats.data_rx,
            sync_frames: self.stats.sync_frames,
            unicast_tx: self.unicast_tx,
        };
        let session_active = self.reorder.active_sessions() > 0;
        let rx_expected = self.inbound_upload.load(Ordering::Relaxed);
        if self.ba_watchdog.observe(progress, session_active, rx_expected, now) {
            for (peer, tid) in self.reorder.session_keys().collect::<Vec<_>>() {
                log::warn!(
                    "HW Block Ack stall: no data RX for {BA_STALL_TIMEOUT:?} with peer {} TID {tid} -> BA disabled for this peer",
                    fmt_mac(&peer),
                );
                self.stop_rx_ba(peer, tid, now);
                self.ba_blacklisted.insert((peer, tid));
                self.pending_delba.push((peer, tid));
                self.stats.ba_stall_fallbacks += 1;
            }
        }
        // TX 창 밖이어서 못 보낸 DELBA는 다음 틱에 다시 시도한다.
        while let Some(&(peer, tid)) = self.pending_delba.last() {
            let seq = self.next_mac_seq();
            let delba = build_delba(peer, self.mac, tid, seq);
            match self.transmit(&delba, ACTION_RATE) {
                TxOutcome::Sent => log::info!("DELBA sent: peer={} tid={tid}", fmt_mac(&peer)),
                TxOutcome::Busy => break,
                TxOutcome::Disconnected => return Err(PhyError::NotReady),
                TxOutcome::Error => {}
            }
            self.pending_delba.pop();
        }
        Ok(())
    }

    fn handle_addba(&mut self, request: &AddbaRequest, now: Instant) -> Result<(), PhyError> {
        let peer = request.source;
        let tid = request.tid();
        let seq = self.next_mac_seq();
        let blacklisted = self.ba_blacklisted.contains(&(peer, tid));
        if blacklisted {
            log::debug!("Declining ADDBA for {} TID {tid}: HW BA stalled earlier in this session", fmt_mac(&peer));
        }
        if !blacklisted && !self.pending_delba.contains(&(peer, tid)) && self.phy.capabilities().supports_hw_ba && tid == 0 && self.reorder.can_start_session(peer, tid) {
            let ssn = request.starting_sequence_number();
            let (accept, window) = build_addba_accept(request, seq, BA_WINDOW_SIZE, true);
            let amsdu = request.amsdu_supported();
            match self.phy.start_rx_ba(peer, tid, ssn, window, amsdu) {
                Ok(()) => {
                    let outcome = self.transmit(&accept, ACTION_RATE);
                    if outcome == TxOutcome::Sent {
                        self.stats.addba_accepted += 1;
                        let inactivity = Duration::from_micros(u64::from(request.timeout_tu) * 1024);
                        let flushed = self.reorder.start_session_with_timeout(peer, tid, ssn, window, now, inactivity);
                        self.deliver_data_frames(flushed, now);
                        log::info!("ADDBA accepted: peer={} tid={tid} ssn={ssn} win={window} amsdu={amsdu}", fmt_mac(&peer));
                    } else {
                        self.stop_rx_ba(peer, tid, now);
                        if outcome == TxOutcome::Disconnected {
                            return Err(PhyError::NotReady);
                        }
                    }
                    return Ok(());
                }
                Err(e) => {
                    log::warn!("Declining ADDBA for {} TID {tid}: {e}", fmt_mac(&peer));
                    if self.reorder.has_session(peer, tid) {
                        self.stop_rx_ba(peer, tid, now);
                    }
                }
            }
        }

        let decline = build_addba_decline(request, seq);
        match self.transmit(&decline, ACTION_RATE) {
            TxOutcome::Sent => {
                // `addba_accepted`와 같이 실제로 나간 응답만 센다(TX 창 밖에서 버려진 거절은 세지 않는다).
                self.stats.addba_declined += 1;
                let _ = self.events.try_send(PipelineEvent::AddbaDeclined { peer, tid });
            }
            TxOutcome::Disconnected => return Err(PhyError::NotReady),
            TxOutcome::Busy | TxOutcome::Error => {}
        }
        Ok(())
    }

    fn handle_action(&mut self, action: &ActionFrame, rx: &RxFrame, now: Instant) -> Result<(), PhyError> {
        let sync = action.tlvs.iter().find_map(|t| match t {
            Tlv::SyncParams(s) => Some(s.clone()),
            _ => None,
        });
        let election = action.tlvs.iter().find_map(|t| match t {
            Tlv::ElectionParamsV2(e) => Some(*e),
            _ => None,
        });
        let (Some(mut sync), Some(election)) = (sync, election) else { return Ok(()) };
        let master = election.master;
        if master == self.mac || master == [0; 6] || master[0] & 1 != 0 || sync.master != master {
            return Ok(());
        }
        if let Some(m) = &self.master && m.addr != master {
            let stale = now.saturating_duration_since(m.reference_local) >= MASTER_SWITCH_STALE;
            let handover = action.source == m.addr || action.source == m.peer;
            if !stale && !handover {
                return Ok(());
            }
            // Validate the proposed timing before discarding the current master's clock.
            if AwSchedule::from_sync(u64::from(rx.tsf_us), &sync).is_err() {
                return Ok(());
            }
            log::info!(
                "AWDL master switch: {} -> {} (peer {})",
                fmt_mac(&m.addr), fmt_mac(&master), fmt_mac(&action.source),
            );
            self.master = None;
            self.clock.reset();
            self.last_action = None;
            self.send_psf = false;
            self.stats.master_switches += 1;
        }
        sync.channel_sequence = action.tlvs.iter().find_map(|t| match t {
            Tlv::ChannelSequence(sequence) => Some(sequence.clone()),
            _ => None,
        }).or(sync.channel_sequence.take()).or_else(|| {
            self.master.as_ref()
                .filter(|m| m.addr == master && m.peer == action.source)?
                .sync.channel_sequence.clone()
        });
        if !self.clock.observe_rx(rx) {
            return Ok(());
        }
        let Some(raw_tsf_us) = self.clock.unwrap_tsf(rx.tsf_us) else { return Ok(()) };
        let tx_delay_us = u64::from(action.tx.phy_tx_us.wrapping_sub(action.tx.target_tx_us)).min(32_768);
        let reference_tsf_us = raw_tsf_us.saturating_sub(tx_delay_us);
        let Ok(schedule) = AwSchedule::from_sync(reference_tsf_us, &sync) else { return Ok(()) };
        // 모든 동기화·시각·스케줄 검증을 통과한 유니캐스트 송신자만 제한된 TTL 이웃 캐시에 등록한다 (R4-ENG-B5).
        if action.source[0] & 1 == 0 {
            self.stack.device.learn_peer(action.source);
            if self.active_awdl_peers.len() >= 32 {
                self.active_awdl_peers.retain(|_, seen| now.saturating_duration_since(*seen) < ACTIVE_PEER_TTL);
            }
            if self.active_awdl_peers.len() < 32 || self.active_awdl_peers.contains_key(&action.source) {
                self.active_awdl_peers.insert(action.source, now);
            }
        }
        let channel = sync.channel_sequence.as_ref()
            .filter(|_| self.phy.capabilities().supports_5ghz)
            .and_then(|seq| [149, 44].into_iter().find(|&ch| {
                (0..seq.slots.len()).any(|i| seq.channel(i) == Some(ch))
            })).unwrap_or(AWDL_CHANNEL);
        self.change_channel(channel, now)?;
        self.stats.sync_frames += 1;
        if self.master.is_none() {
            if let Some(seq) = &sync.channel_sequence {
                let chans: Vec<_> = (0..seq.slots.len()).filter_map(|i| seq.resolved_channel(i)).collect();
                log::info!(
                    "AWDL master synced: {} (channel {channel}, step={}, seq={chans:?})",
                    fmt_mac(&master),
                    seq.step_count
                );
            } else {
                log::info!("AWDL master synced: {}", fmt_mac(&master));
            }
            let _ = self.events.try_send(PipelineEvent::MasterSynced(master));
        }
        self.master = Some(MasterState {
            addr: master,
            peer: action.source,
            sync,
            election,
            schedule,
            reference_tsf_us: raw_tsf_us,
            reference_local: now,
        });
        Ok(())
    }

    fn change_channel(&mut self, channel: u8, now: Instant) -> Result<(), PhyError> {
        let width = if channel > 14 { self.phy.capabilities().max_width } else { ChannelWidth::Bw20 };
        if channel != self.active_channel || width != self.active_width {
            let channel_changed = channel != self.active_channel;
            self.phy.set_channel_width(channel, width)?;
            self.active_channel = channel;
            self.active_width = width;
            self.channel_since = now.max(Instant::now());
            if channel_changed {
                let _ = self.events.try_send(PipelineEvent::ChannelChanged(channel));
            }
        }
        Ok(())
    }

    fn maintain_channel(&mut self, now: Instant) -> Result<(), PhyError> {
        if let Some(master) = &self.master {
            if now.saturating_duration_since(master.reference_local) <= MASTER_TIMEOUT {
                return Ok(());
            }
            log::info!("AWDL master expired: {}", fmt_mac(&master.addr));
            self.master = None;
            self.clock.reset();
            self.last_action = None;
            self.last_announce = None;
            self.send_psf = false;
            self.channel_since = now;
            if self.phy.capabilities().supports_5ghz {
                self.change_channel(149, now)?;
            }
        }
        // 벌크 데이터가 현재 채널에서 흐르는 동안에는 마스터 탐색용 오프채널 순회를 멈춘다.
        if self.phy.capabilities().supports_5ghz && !self.bulk.is_active(now) {
            let (dwell_ms, next) = match self.active_channel {
                149 => (400, AWDL_CHANNEL),
                AWDL_CHANNEL => (250, 44),
                _ => (200, 149),
            };
            if now.saturating_duration_since(self.channel_since) >= Duration::from_millis(dwell_ms) {
                self.change_channel(next, now)?;
            }
        }
        Ok(())
    }

    fn tx_gate(&self, now: Instant) -> bool {
        if !self.is_awake(now) {
            return false;
        }
        let Some(master) = &self.master else { return self.gating == TxGating::Always };
        let schedule = master.schedule;
        let now_tsf = master.now_tsf(now);
        let guard_tu = match self.gating {
            TxGating::Always => 0,
            TxGating::AvailabilityWindow => AW_GUARD_TU,
        };
        schedule.is_in_channel_tx_window(now_tsf, master.sync.channel_sequence.as_ref(), self.active_channel, guard_tu)
    }

    fn maybe_send_action(&mut self, now: Instant) -> Result<(), PhyError> {
        if self.last_action.is_some_and(|t| now.duration_since(t) < self.action_interval) || !self.tx_gate(now) {
            return Ok(());
        }
        let Some(master) = &self.master else { return Ok(()) };
        let schedule = master.schedule;
        let now_tsf = master.now_tsf(now);
        let Some(counter) = schedule.tx_down_counter_tu(now_tsf) else { return Ok(()) };
        let mut sync = master.sync.clone();
        sync.aw_sequence = schedule.aw_sequence_at(now_tsf);
        sync.tx_down_counter_tu = counter;
        let election = master.election;
        let kind = if self.send_psf { ActionKind::Psf } else { ActionKind::Mif };
        let tx = ActionTx { mac_sequence: self.next_mac_seq(), phy_tx_us: now_tsf as u32, target_tx_us: now_tsf as u32 };
        let high_throughput_vht = self.phy.capabilities().supports_hw_ba
            && self.active_width == ChannelWidth::Bw80
            && self.active_channel > 14;
        match ActionFrame::always_slave_with_vht_profile(
            kind, self.mac, tx, &sync, &election, &self.arpa, self.active_channel,
            if high_throughput_vht { self.phy.vht_profile() } else { None },
        )
            .and_then(|f| f.encode()) {
            Ok(frame) => match self.transmit(&frame, ACTION_RATE) {
                TxOutcome::Sent => self.stats.action_tx += 1,
                TxOutcome::Disconnected => return Err(PhyError::NotReady),
                TxOutcome::Busy | TxOutcome::Error => return Ok(()),
            },
            Err(e) => { log::debug!("AWDL action frame encoding failed: {e}"); return Ok(()); }
        }
        self.send_psf = !self.send_psf;
        self.last_action = Some(now);
        Ok(())
    }

    fn flush_data_tx(&mut self) -> Result<(), PhyError> {
        if self.gating == TxGating::AvailabilityWindow && self.last_action.is_none() {
            return Ok(());
        }
        let mut frame = std::mem::take(&mut self.tx_frame);
        while self.tx_gate(Instant::now()) {
            let Some(ethernet) = self.stack.device.pop_tx_frame() else { break };
            let is_multicast = ethernet.first().is_some_and(|b| b & 0x01 != 0);
            let five_ghz = self.phy.capabilities().supports_5ghz && self.active_channel > 14;
            let rate = if is_multicast {
                ACTION_RATE
            } else if five_ghz {
                self.tx_rate.rate()
            } else {
                DATA_RATE
            };
            match encapsulate_ethernet_into(&ethernet, self.mac_seq, self.awdl_seq, &mut frame) {
                Ok(()) => match self.transmit(&frame, rate) {
                    TxOutcome::Sent => {
                        self.next_mac_seq();
                        self.awdl_seq = self.awdl_seq.wrapping_add(1);
                        self.stats.data_tx += 1;
                        self.unicast_tx += u64::from(!is_multicast);
                    }
                    TxOutcome::Busy => {
                        self.stack.device.requeue_tx_frame(ethernet);
                        break;
                    }
                    TxOutcome::Disconnected => {
                        self.stack.device.requeue_tx_frame(ethernet);
                        return Err(PhyError::NotReady);
                    }
                    TxOutcome::Error => self.tx_rate.observe(&self.stats, five_ghz, Instant::now()),
                },
                Err(e) => log::debug!("AWDL data encapsulation failed: {e}"),
            }
        }
        self.tx_frame = frame;
        Ok(())
    }

    fn spawn_connection(&mut self, stream: TcpBridgeStream, now: Instant) {
        self.stats.connections += 1;
        if !self.always_awake {
            self.extend_awake(now);
        }
        let remote = stream.remote;
        log::info!("TCP 8770 accepted: {remote:?}");
        let _ = self.events.try_send(PipelineEvent::TcpAccepted(remote));
        let receiver = self.receiver.clone();
        let acceptor = self.acceptor.clone();
        self.io.spawn(async move {
            if let Err(e) = receiver.serve_tls_from(&acceptor, stream, remote.map(|a| a.ip())).await {
                log::info!("Connection closed ({remote:?}): {e}");
            }
        });
    }

    fn transmit(&mut self, frame: &[u8], rate: TxRate) -> TxOutcome {
        if !self.tx_gate(Instant::now()) {
            return TxOutcome::Busy;
        }
        match self.phy.tx(frame, rate) {
            Ok(()) => TxOutcome::Sent,
            Err(PhyError::Busy) => {
                self.stats.tx_busy += 1;
                TxOutcome::Busy
            }
            Err(PhyError::NotReady) => {
                self.stats.tx_errors += 1;
                log::warn!("PHY TX: device not ready -> stopping engine for dongle recovery");
                TxOutcome::Disconnected
            }
            Err(e) => {
                self.stats.tx_errors += 1;
                log::debug!("PHY TX failed: {e}");
                TxOutcome::Error
            }
        }
    }

    fn next_mac_seq(&mut self) -> u16 {
        let seq = self.mac_seq;
        self.mac_seq = (self.mac_seq + 1) & 0x0fff;
        seq
    }
}

pub fn fmt_mac(mac: &MacAddr) -> String {
    mac.iter().map(|b| format!("{b:02x}")).collect::<Vec<_>>().join(":")
}

/// 엔진 틱 대기: Windows에서는 고해상도 waitable timer, 그 외/실패 시 `thread::sleep`.
struct Ticker {
    #[cfg(windows)]
    timer: Option<win_ui::HighResTimer>,
}

impl Ticker {
    fn new() -> Self {
        Self {
            #[cfg(windows)]
            timer: win_ui::HighResTimer::new()
                .inspect_err(|e| log::warn!("High-resolution timer unavailable, using thread::sleep: {e}"))
                .ok(),
        }
    }

    fn sleep(&self, d: Duration) {
        #[cfg(windows)]
        if let Some(timer) = &self.timer
            && timer.sleep(d).is_ok()
        {
            return;
        }
        std::thread::sleep(d);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use awdl_core::{ChannelSequence, DataFrame};
    use radio_phy::RadioCapabilities;
    use std::collections::VecDeque;
    use std::sync::mpsc::Sender;

    const LOCAL: MacAddr = [2, 0, 0, 0, 0, 1];
    const PEER: MacAddr = [2, 0, 0, 0, 0, 2];

    #[derive(Debug, PartialEq, Eq)]
    enum BaCall {
        Start(MacAddr, u8, u16, u16, bool),
        Stop(MacAddr, u8),
    }

    struct TestPhy {
        dual_band: bool,
        ba_calls: Option<Sender<BaCall>>,
        tunes: Sender<u8>,
        attempts: Sender<Vec<u8>>,
        results: std::vec::IntoIter<Result<(), PhyError>>,
    }

    impl RadioPhy for TestPhy {
        fn vht_profile(&self) -> Option<radio_phy::VhtProfile> { Some(radio_phy::VhtProfile::OneStreamBcc) }
        fn capabilities(&self) -> RadioCapabilities {
            RadioCapabilities {
                supports_5ghz: self.dual_band,
                max_tx_rate: None,
                supports_hw_ba: self.ba_calls.is_some(),
                max_width: if self.ba_calls.is_some() { ChannelWidth::Bw80 } else { ChannelWidth::Bw20 },
            }
        }
        fn start_rx_ba(&mut self, peer: MacAddr, tid: u8, ssn: u16, window: u16, amsdu: bool) -> Result<(), PhyError> {
            self.ba_calls.as_ref().unwrap().send(BaCall::Start(peer, tid, ssn, window, amsdu)).unwrap();
            self.results.next().unwrap_or(Ok(()))
        }
        fn stop_rx_ba(&mut self, peer: MacAddr, tid: u8) -> Result<(), PhyError> {
            self.ba_calls.as_ref().unwrap().send(BaCall::Stop(peer, tid)).unwrap();
            Ok(())
        }
        fn set_channel(&mut self, channel: u8) -> Result<(), PhyError> {
            self.tunes.send(channel).unwrap();
            Ok(())
        }
        fn tx(&mut self, frame: &[u8], _: TxRate) -> Result<(), PhyError> {
            self.attempts.send(frame.to_vec()).unwrap();
            self.results.next().unwrap_or(Ok(()))
        }
        fn rx(&mut self) -> Result<Option<RxFrame>, PhyError> { Ok(None) }
        fn set_mac_addr(&mut self, _: MacAddr) -> Result<(), PhyError> { Ok(()) }
    }

    fn engine(phy: impl RadioPhy + 'static) -> AwdlEngine {
        let now = Instant::now();
        let identity = tls::generate_self_signed("test").unwrap();
        let (receiver, _, _) = AirDropReceiver::new(ReceiverConfig::new("test", "."));
        let (cmd_tx, cmd_rx) = mpsc::sync_channel(ENGINE_COMMAND_CAPACITY);
        AwdlEngine {
            phy: Box::new(phy), active_channel: AWDL_CHANNEL, active_width: ChannelWidth::Bw20,
            channel_since: now, mac: LOCAL,
            stack: NetStack::new(NetConfig::new(LOCAL), smol_now(now)),
            reorder: BaReorderBuffer::new(),
            recent_unicast: VecDeque::new(),
            tx_rate: AdaptiveTxRate::default(), ba_watchdog: BaStallWatchdog::default(),
            ba_blacklisted: HashSet::new(), pending_delba: Vec::new(), unicast_tx: 0, inbound_upload: Arc::default(), upload_failed: Arc::default(),
            clock: ClockSynchronizer::new(), master: None, arpa: Arpa::new("test").unwrap(),
            mac_seq: 0, awdl_seq: 0, tx_frame: Vec::new(), epoch: now, last_action: None, send_psf: false,
            always_awake: true, awake_until: None, awake: true, gating: TxGating::Always,
            action_interval: Duration::ZERO, awake_duration: Duration::ZERO, ble_rx: None,
            receiver, acceptor: tls::acceptor(&identity).unwrap(),
            connector: tls::connector(&identity).unwrap(),
            controls: Arc::default(), cmd_tx, cmd_rx, browsing: false, require_mdns_id: false, send_wakeup: false, last_browse_query: None,
            active_awdl_peers: HashMap::new(),
            advertised: Arc::default(), pending_mdns_probe: false,
            probes: Arc::default(),
            probe_limit: Arc::new(tokio::sync::Semaphore::new(2)),
            #[cfg(windows)]
            ble_adv: None,
            #[cfg(windows)]
            ble_advertising: false,
            io: tokio::runtime::Handle::current(),
            events: mpsc::sync_channel(PIPELINE_EVENT_CAPACITY).0, stats: EngineStats::default(), last_rx_at: now,
            rx_err_since: None, rx_err_count: 0, last_stats_log: now, last_announce: None,
            bulk: BulkActivity::default(), status_base: (0, 0), rx_batch_max: 0,
        }
    }

    #[test]
    fn adaptive_rate_respects_24m_cap_across_link_resets() {
        let mut rate = AdaptiveTxRate { max_tx_rate: Some(TxRate::Ofdm24M), ..Default::default() };
        let mut stats = EngineStats::default();
        let now = Instant::now();
        for _ in 0..2 {
            rate.observe(&stats, true, now);
            for _ in 0..RATE_HEALTHY_WINDOWS * 2 {
                stats.addressed_data_rx += RATE_WINDOW_FRAMES;
                rate.observe(&stats, true, now);
                assert_eq!(rate.rate(), TxRate::Ofdm24M);
            }
            rate.observe(&stats, false, now);
        }
    }

    #[test]
    fn adaptive_tx_rate_ramps_up_only_after_consecutive_healthy_windows() {
        let t0 = Instant::now();
        let mut stats = EngineStats::default();
        let mut rate = AdaptiveTxRate::default();
        rate.observe(&stats, true, t0);
        assert_eq!(rate.rate(), TxRate::Ofdm24M);

        // 창이 다 차기 전에는 판정하지 않는다.
        stats.addressed_data_rx += RATE_WINDOW_FRAMES - 1;
        rate.observe(&stats, true, t0);
        assert_eq!((rate.rate(), rate.healthy_windows), (TxRate::Ofdm24M, 0));
        stats.addressed_data_rx += 1;
        stats.data_rx_retry += 2;
        rate.observe(&stats, true, t0);
        assert_eq!((rate.rate(), rate.healthy_windows), (TxRate::Ofdm24M, 1));

        // 재전송이 많은 창(20%)은 떨어뜨리지는 않지만 연속 기록을 끊는다.
        stats.addressed_data_rx += RATE_WINDOW_FRAMES;
        stats.data_rx_retry += 13;
        rate.observe(&stats, true, t0);
        assert_eq!((rate.rate(), rate.healthy_windows), (TxRate::Ofdm24M, 0));

        for expected in [TxRate::Ofdm24M, TxRate::Ofdm54M, TxRate::Ofdm54M, TxRate::Ofdm54M] {
            stats.addressed_data_rx += RATE_WINDOW_FRAMES;
            stats.data_rx_retry += 6;
            rate.observe(&stats, true, t0);
            assert_eq!(rate.rate(), expected);
        }
        assert_eq!(rate.rate(), *ADAPTIVE_RATES.last().unwrap());
    }

    #[test]
    fn adaptive_tx_rate_falls_back_at_once_on_retry_spike_error_master_switch_or_lost_link() {
        let t0 = Instant::now();
        let ramped = |stats: &mut EngineStats| {
            let mut rate = AdaptiveTxRate::default();
            rate.observe(stats, true, t0);
            for _ in 0..RATE_HEALTHY_WINDOWS {
                stats.addressed_data_rx += RATE_WINDOW_FRAMES;
                rate.observe(stats, true, t0);
            }
            assert_eq!(rate.rate(), TxRate::Ofdm54M);
            rate
        };

        // 재전송 급증: 창이 차기 전이라도 35%를 넘으면 바로 떨어진다.
        let mut stats = EngineStats::default();
        let mut rate = ramped(&mut stats);
        stats.addressed_data_rx += 20;
        stats.data_rx_retry += 7; // 35%: 아직 한계 이내
        rate.observe(&stats, true, t0);
        assert_eq!(rate.rate(), TxRate::Ofdm54M);
        stats.data_rx_retry += 1; // 40%
        rate.observe(&stats, true, t0);
        assert_eq!((rate.rate(), rate.healthy_windows), (TxRate::Ofdm24M, 0));
        // 떨어진 뒤에는 다시 연속 건강 창을 채워야 올라간다.
        stats.addressed_data_rx += RATE_WINDOW_FRAMES;
        rate.observe(&stats, true, t0);
        assert_eq!(rate.rate(), TxRate::Ofdm24M);
        stats.addressed_data_rx += RATE_WINDOW_FRAMES;
        rate.observe(&stats, true, t0);
        assert_eq!(rate.rate(), TxRate::Ofdm54M);

        // 프레임 몇 개뿐인 구간의 재전송은 급증으로 보지 않는다.
        let mut stats = EngineStats::default();
        let mut rate = ramped(&mut stats);
        stats.addressed_data_rx += 4;
        stats.data_rx_retry += 4;
        rate.observe(&stats, true, t0);
        assert_eq!(rate.rate(), TxRate::Ofdm54M);

        type Disturb = fn(&mut EngineStats);
        let disturbances: [Disturb; 2] = [|s| s.tx_errors += 1, |s| s.master_switches += 1];
        for disturb in disturbances {
            let mut stats = EngineStats::default();
            let mut rate = ramped(&mut stats);
            disturb(&mut stats);
            rate.observe(&stats, true, t0);
            assert_eq!(rate.rate(), TxRate::Ofdm24M);
        }

        // 5 GHz 이탈과 유휴 상태도 처음부터 다시 검증한다.
        let mut stats = EngineStats::default();
        let mut rate = ramped(&mut stats);
        rate.observe(&stats, false, t0);
        assert_eq!(rate.rate(), TxRate::Ofdm24M);
        let mut rate = ramped(&mut stats);
        rate.observe(&stats, true, t0 + RATE_IDLE_RESET - Duration::from_millis(1));
        assert_eq!(rate.rate(), TxRate::Ofdm54M);
        rate.observe(&stats, true, t0 + RATE_IDLE_RESET);
        assert_eq!(rate.rate(), TxRate::Ofdm24M);
    }

    #[tokio::test]
    async fn adaptive_rate_promotes_and_resets_bulk_and_short_5ghz_unicast() {
        struct RatePhy(Sender<TxRate>, Arc<AtomicBool>);
        impl RadioPhy for RatePhy {
            fn capabilities(&self) -> RadioCapabilities {
                RadioCapabilities { supports_5ghz: true, ..Default::default() }
            }
            fn tx(&mut self, _: &[u8], rate: TxRate) -> Result<(), PhyError> {
                self.0.send(rate).unwrap();
                if self.1.swap(false, Ordering::Relaxed) { return Err(PhyError::Unsupported); }
                Ok(())
            }
            fn rx(&mut self) -> Result<Option<RxFrame>, PhyError> { Ok(None) }
            fn set_channel(&mut self, _: u8) -> Result<(), PhyError> { Ok(()) }
            fn set_mac_addr(&mut self, _: MacAddr) -> Result<(), PhyError> { Ok(()) }
        }
        let (rates_tx, rates) = mpsc::channel();
        let fail_next = Arc::new(AtomicBool::new(false));
        let mut engine = engine(RatePhy(rates_tx, fail_next.clone()));
        engine.active_channel = 149;
        let flush = |engine: &mut AwdlEngine| {
            // 짧은 유니캐스트, 풀-MTU 유니캐스트, 짧은 멀티캐스트 순서로 나간다.
            for (destination, len) in [([0x33, 0x33, 0, 0, 0, 0xfb], 54), (PEER, 1201), (PEER, 1200)] {
                let mut eth = vec![0; len];
                eth[..6].copy_from_slice(&destination);
                eth[6..12].copy_from_slice(&LOCAL);
                eth[12..15].copy_from_slice(&[0x86, 0xdd, 0x60]);
                // IPv6 페이로드 길이가 실제 길이와 맞아야 AWDL 캡슐화가 프레임을 받아들인다.
                eth[18..20].copy_from_slice(&((len - 54) as u16).to_be_bytes());
                engine.stack.device.requeue_tx_frame(eth);
            }
            engine.flush_data_tx().unwrap();
            rates.try_iter().collect::<Vec<_>>()
        };
        assert_eq!(flush(&mut engine), [TxRate::Ofdm24M, TxRate::Ofdm24M, ACTION_RATE]);
        assert_eq!((engine.stats.data_tx, engine.unicast_tx), (3, 2));

        // Both unicast sizes use the rate selected by the controller.
        let now = Instant::now();
        engine.step(now).unwrap();
        for _ in 0..RATE_HEALTHY_WINDOWS {
            engine.stats.addressed_data_rx += RATE_WINDOW_FRAMES;
            engine.step(now).unwrap();
        }
        assert_eq!(engine.active_channel, 149);
        let _ = flush(&mut engine);
        assert_eq!(flush(&mut engine), [TxRate::Ofdm54M, TxRate::Ofdm54M, ACTION_RATE]);

        // The second unicast in this batch must already use the fallback.
        fail_next.store(true, Ordering::Relaxed);
        assert_eq!(flush(&mut engine), [TxRate::Ofdm54M, TxRate::Ofdm24M, ACTION_RATE]);
        assert_eq!(flush(&mut engine), [TxRate::Ofdm24M, TxRate::Ofdm24M, ACTION_RATE]);

        // A recovered link can use 54M again, until a retry spike.
        for _ in 0..RATE_HEALTHY_WINDOWS {
            engine.stats.addressed_data_rx += RATE_WINDOW_FRAMES;
            engine.step(now).unwrap();
        }
        let _ = flush(&mut engine);
        assert_eq!(flush(&mut engine), [TxRate::Ofdm54M, TxRate::Ofdm54M, ACTION_RATE]);
        engine.stats.addressed_data_rx += 20;
        engine.stats.data_rx_retry += 8;
        engine.step(now).unwrap();
        let _ = flush(&mut engine);
        assert_eq!(flush(&mut engine), [TxRate::Ofdm24M, TxRate::Ofdm24M, ACTION_RATE]);

        // 2.4 GHz에서는 적응형 속도를 쓰지 않는다.
        engine.active_channel = AWDL_CHANNEL;
        assert_eq!(flush(&mut engine), [DATA_RATE, DATA_RATE, ACTION_RATE]);
    }

    #[test]
    fn ba_stall_watchdog_needs_a_session_three_flat_seconds_and_proof_of_a_live_radio() {
        let t0 = Instant::now();
        let at = |ms| t0 + Duration::from_millis(ms);
        let p = |data_rx, sync_frames, unicast_tx| BaProgress { data_rx, sync_frames, unicast_tx };

        // 세션이 없으면 감시하지 않는다.
        let mut dog = BaStallWatchdog::default();
        assert!(!dog.observe(p(0, 0, 0), false, true, at(0)));
        assert!(!dog.observe(p(0, 9, 9), false, true, at(5000)));

        // 업로드 수신 중: data_rx는 멈췄는데 동기화 프레임만 계속 들린다 → 3.0초에 정지 판정.
        assert!(!dog.observe(p(10, 0, 0), true, true, at(5000)));
        assert!(!dog.observe(p(10, 20, 0), true, true, at(7999)));
        assert!(dog.observe(p(10, 30, 0), true, true, at(8000)));
        // 판정 뒤에는 새 구간을 다시 잰다.
        assert!(!dog.observe(p(10, 40, 0), true, true, at(8001)));

        // data_rx가 조금이라도 진행하면 타이머가 다시 시작된다.
        let mut dog = BaStallWatchdog::default();
        assert!(!dog.observe(p(10, 0, 0), true, true, at(0)));
        assert!(!dog.observe(p(11, 5, 0), true, true, at(2900)));
        assert!(!dog.observe(p(11, 9, 0), true, true, at(3000)));
        assert!(dog.observe(p(11, 12, 0), true, true, at(5900)));

        // 유휴 세션(업로드 없음)은 동기화 프레임이 들려도 정지가 아니다.
        let mut dog = BaStallWatchdog::default();
        assert!(!dog.observe(p(10, 0, 0), true, false, at(0)));
        assert!(!dog.observe(p(10, 50, BA_STALL_MIN_UNICAST_TX - 1), true, false, at(3000)));
        // 송신 방향: 유니캐스트를 계속 보내는데 응답이 전혀 없다.
        assert!(dog.observe(p(10, 50, 2 * BA_STALL_MIN_UNICAST_TX - 1), true, false, at(6000)));

        // 라디오 자체가 조용하면(상대가 떠남) 정지로 보지 않는다.
        let mut dog = BaStallWatchdog::default();
        assert!(!dog.observe(p(10, 7, 7), true, true, at(0)));
        assert!(!dog.observe(p(10, 7, 7), true, true, at(3000)));
    }

    #[tokio::test]
    async fn hw_ba_stall_stops_the_session_sends_delba_and_blacklists_the_peer() {
        let (tunes, _channels) = mpsc::channel();
        let (attempts, frames) = mpsc::channel();
        let (ba_calls, calls) = mpsc::channel();
        let mut engine = engine(TestPhy {
            dual_band: true, ba_calls: Some(ba_calls), tunes, attempts, results: vec![].into_iter(),
        });
        let addba = |sequence: u16| {
            let mut req = vec![0xd0, 0x00, 0x00, 0x00];
            req.extend(LOCAL);
            req.extend(PEER);
            req.extend(awdl_core::AWDL_BSSID);
            req.extend((sequence << 4).to_le_bytes());
            req.extend([3, 0, 7]);
            req.extend((0x0001u16 | (1 << 1) | (64 << 6)).to_le_bytes()); // amsdu, immediate, tid 0, win 64
            req.extend(0u16.to_le_bytes());
            req.extend((10u16 << 4).to_le_bytes());
            RxFrame { payload: req, tsf_us: 2000, host_us: 0, rssi_dbm: -40, channel: 149, rx_rate: None }
        };
        let t0 = Instant::now();
        engine.handle_rx(addba(1), t0).unwrap();
        assert_eq!(calls.try_recv().unwrap(), BaCall::Start(PEER, 0, 10, BA_WINDOW_SIZE, true));
        assert_eq!((engine.stats.addba_accepted, engine.reorder.active_sessions()), (1, 1));
        assert_eq!(frames.try_iter().count(), 1); // ADDBA response

        // 전송이 없는 유휴 세션: 동기화 프레임만 들려도 세션을 건드리지 않는다.
        engine.check_ba_stall(t0).unwrap();
        engine.stats.sync_frames += 5;
        engine.check_ba_stall(t0 + BA_STALL_TIMEOUT).unwrap();
        assert!(calls.try_recv().is_err());
        assert_eq!((engine.reorder.active_sessions(), engine.stats.ba_stall_fallbacks), (1, 0));

        // 업로드 수신 중 data_rx가 3초간 멈추고 동기화 프레임만 진행 → stop_rx_ba + DELBA + 블랙리스트.
        engine.inbound_upload.store(true, Ordering::Relaxed);
        engine.stats.sync_frames += 5;
        engine.check_ba_stall(t0 + BA_STALL_TIMEOUT * 2 - Duration::from_millis(1)).unwrap();
        assert!(calls.try_recv().is_err());
        engine.check_ba_stall(t0 + BA_STALL_TIMEOUT * 2).unwrap();
        assert_eq!(calls.try_recv().unwrap(), BaCall::Stop(PEER, 0));
        assert_eq!((engine.reorder.active_sessions(), engine.stats.ba_stall_fallbacks), (0, 1));
        assert!(engine.ba_blacklisted.contains(&(PEER, 0)));
        let sent: Vec<_> = frames.try_iter().collect();
        assert_eq!(sent.len(), 1);
        let delba = detect_delba(&sent[0]).unwrap().expect("DELBA to the stalled peer");
        assert_eq!((delba.destination, delba.source, delba.tid, delba.initiator), (PEER, LOCAL, 0, false));
        assert_eq!(sent[0][sent[0].len() - 2..], DELBA_REASON_END_BA.to_le_bytes());
        assert!(engine.pending_delba.is_empty());

        // 같은 피어의 새 ADDBA는 하드웨어를 건드리지 않고 거절한다.
        engine.handle_rx(addba(2), t0 + BA_STALL_TIMEOUT * 2).unwrap();
        assert!(calls.try_recv().is_err());
        assert_eq!((engine.stats.addba_accepted, engine.stats.addba_declined), (1, 1));
        assert_eq!(engine.reorder.active_sessions(), 0);
        let decline = frames.try_recv().unwrap();
        assert_ne!(u16::from_le_bytes([decline[27], decline[28]]), 0);
        // 세션이 없으므로 이후에는 아무것도 다시 보내지 않는다.
        engine.stats.sync_frames += 5;
        engine.check_ba_stall(t0 + BA_STALL_TIMEOUT * 4).unwrap();
        assert!(frames.try_recv().is_err());

        let retry = t0 + BA_STALL_TIMEOUT * 4 + Duration::from_secs(1);
        engine.tx_rate.level = 2;
        engine.bulk.active_until = Some(retry + BULK_HOLD);
        engine.reset_after_failed_upload(retry);
        assert_eq!(engine.tx_rate.level, 0);
        assert!(!engine.bulk.is_active(retry));
        engine.handle_rx(addba(3), retry).unwrap();
        assert_eq!(calls.try_recv().unwrap(), BaCall::Start(PEER, 0, 10, BA_WINDOW_SIZE, true));
        engine.reset_after_failed_upload(retry);
        assert_eq!(calls.try_recv().unwrap(), BaCall::Stop(PEER, 0));
        assert_eq!(engine.reorder.active_sessions(), 0);
        assert_eq!(engine.pending_delba, [(PEER, 0)]);
    }

    #[tokio::test]
    async fn delba_for_a_stalled_session_is_retried_until_the_radio_accepts_it() {
        let (tunes, _channels) = mpsc::channel();
        let (attempts, frames) = mpsc::channel();
        let (ba_calls, _calls) = mpsc::channel();
        let mut engine = engine(TestPhy {
            dual_band: true, ba_calls: Some(ba_calls), tunes, attempts,
            results: vec![Err(PhyError::Busy)].into_iter(),
        });
        engine.pending_delba.push((PEER, 0));
        engine.check_ba_stall(Instant::now()).unwrap();
        assert_eq!((engine.pending_delba.len(), engine.stats.tx_busy), (1, 1));
        engine.check_ba_stall(Instant::now()).unwrap();
        assert!(engine.pending_delba.is_empty());
        let sent: Vec<_> = frames.try_iter().collect();
        assert_eq!(sent.len(), 2);
        assert_eq!(detect_delba(&sent[1]).unwrap().unwrap().destination, PEER);
    }

    #[tokio::test]
    async fn step_prunes_goodbyes_and_keeps_only_later_advertisements() {
        let (attempts, _frames) = mpsc::channel();
        let mut engine = engine(TestPhy {
            dual_band: false, ba_calls: None, tunes: mpsc::channel().0, attempts, results: vec![].into_iter(),
        });
        let (events, rx) = mpsc::sync_channel(8);
        engine.events = events;
        engine.send_wakeup = true; // Defer TLS probing while inspecting the advertisements.
        let mut remote = NetStack::new(NetConfig::new(PEER), smol_now(engine.epoch));
        let ip = remote.link_local();
        let key = format!("{ip}:8770");
        for reannounce in [false, true] {
            lock(&engine.probes).set(key.clone(), Instant::now(), PROBE_COOLDOWN_OK, None);
            let phone = || MdnsResponder::new(MdnsConfig::new("Phone", "host", ip));
            remote.set_mdns_responder(phone());
            remote.announce();
            remote.goodbye();
            remote.set_mdns_responder(phone());
            remote.goodbye();
            if reannounce {
                remote.set_mdns_responder(phone());
                remote.announce();
            }
            remote.poll(smol_now(engine.epoch));
            while let Some(frame) = remote.device.pop_tx_frame() {
                assert!(engine.stack.device.push_rx_frame(&frame));
            }
            engine.step(Instant::now()).unwrap();
            let losses: Vec<_> = rx.try_iter().filter_map(|ev| match ev {
                PipelineEvent::PeerLost { id, ip } => Some((id, ip)),
                _ => None,
            }).collect();
            assert_eq!(losses, vec![("Phone".into(), ip)]);
            assert_eq!(lock(&engine.advertised).recent(Instant::now()).count(), usize::from(reannounce));
            assert!(!lock(&engine.probes).holds.contains_key(&key));
        }
    }

    #[tokio::test]
    async fn awake_shutdown_transmits_multicast_goodbye() {
        use airdrop_stack::mdns::{parse_message, TYPE_AAAA, TYPE_PTR, TYPE_SRV, TYPE_TXT};
        use airdrop_stack::net::{MDNS_GROUP, MDNS_PORT};

        for awake in [true, false] {
            let (attempts, frames) = mpsc::channel();
            let mut engine = engine(TestPhy {
                dual_band: false, ba_calls: None, tunes: mpsc::channel().0, attempts, results: vec![].into_iter(),
            });
            engine.awake = awake;
            engine.always_awake = awake;
            engine.stack.set_mdns_responder(MdnsResponder::new(MdnsConfig::new(
                instance_id(LOCAL), "test", engine.stack.link_local(),
            )));
            engine.run(&AtomicBool::new(true), Duration::ZERO).unwrap();
            let mut records = Vec::new();
            for frame in frames.try_iter() {
                let ip = DataFrame::parse(&frame).unwrap().ipv6;
                if ip[6] == 17 && ip[24..40] == MDNS_GROUP.octets() && ip[42..44] == MDNS_PORT.to_be_bytes() {
                    let msg = parse_message(&ip[48..]).unwrap();
                    assert!(msg.is_response());
                    for rec in msg.records {
                        assert_eq!(rec.ttl, 0);
                        records.push(rec.rtype);
                    }
                }
            }
            if awake {
                assert_eq!(records, [TYPE_PTR, TYPE_SRV, TYPE_TXT, TYPE_AAAA]);
            } else {
                assert!(records.is_empty());
            }
        }
    }

    #[tokio::test]
    async fn large_upload_burst_survives_full_queue_and_phy_busy() {
        use smoltcp::phy::{Device, TxToken};

        const FRAMES: u16 = 1300;
        let (attempts, frames) = mpsc::channel();
        let mut engine = engine(TestPhy {
            dual_band: true, ba_calls: None, tunes: mpsc::channel().0, attempts,
            results: (0..FRAMES).flat_map(|_| [Err(PhyError::Busy), Ok(())]).collect::<Vec<_>>().into_iter(),
        });
        let peer = engine.stack.device.add_static_peer(PEER);
        let mtu = engine.stack.device.capabilities().max_transmission_unit;
        let now = smol_now(engine.epoch);
        let mut queued = 0u16;
        let mut saw_full = false;
        for _ in 0..=FRAMES {
            while queued < FRAMES {
                let Some(token) = engine.stack.device.transmit(now) else {
                    saw_full = true;
                    break;
                };
                token.consume(mtu, |ip| {
                    ip[0] = 0x60;
                    ip[4..6].copy_from_slice(&((mtu - 40) as u16).to_be_bytes());
                    ip[24..40].copy_from_slice(&peer.octets());
                    ip[40..42].copy_from_slice(&queued.to_be_bytes());
                });
                queued += 1;
            }
            engine.flush_data_tx().unwrap();
        }
        assert!(saw_full);
        assert_eq!(queued, FRAMES);
        assert_eq!(engine.stack.device.tx_pending(), 0);
        assert_eq!((engine.stats.data_tx, engine.stats.tx_busy), (FRAMES.into(), FRAMES.into()));
        for tag in 0..FRAMES {
            let busy = frames.try_recv().unwrap();
            let sent = frames.try_recv().unwrap();
            assert_eq!(busy, sent);
            let frame = DataFrame::parse(&sent).unwrap();
            assert_eq!((frame.mac_sequence, frame.awdl_sequence), (tag, tag));
            assert_eq!(frame.ipv6[40..42], tag.to_be_bytes());
        }
        assert!(frames.try_recv().is_err());
    }

    #[tokio::test]
    async fn busy_retries_queue_head_and_permanent_error_advances() {
        let (attempts, frames) = mpsc::channel();
        let mut engine = engine(TestPhy {
            dual_band: false, ba_calls: None, tunes: mpsc::channel().0, attempts,
            results: vec![Err(PhyError::Busy), Ok(()), Err(PhyError::InvalidFrame(54)), Ok(())].into_iter(),
        });
        for tag in (1..=3).rev() {
            let mut eth = vec![0; 54];
            eth[..6].copy_from_slice(&PEER);
            eth[6..12].copy_from_slice(&LOCAL);
            eth[12..15].copy_from_slice(&[0x86, 0xdd, 0x60]);
            eth[21] = tag;
            engine.stack.device.requeue_tx_frame(eth);
        }
        engine.flush_data_tx().unwrap();
        assert_eq!(engine.stack.device.tx_pending(), 3);
        assert_eq!((engine.stats.data_tx, engine.stats.tx_busy, engine.stats.tx_errors), (0, 1, 0));
        engine.flush_data_tx().unwrap();
        assert_eq!(engine.stack.device.tx_pending(), 0);
        assert_eq!((engine.stats.data_tx, engine.stats.tx_busy, engine.stats.tx_errors), (2, 1, 1));
        let tags: Vec<_> = frames.try_iter().map(|f| DataFrame::parse(&f).unwrap().ipv6[7]).collect();
        assert_eq!(tags, [1, 1, 2, 3]);
    }

    #[tokio::test]
    async fn switches_master_after_silence_or_on_current_master_or_peer_announcement() {
        const MASTER_A: MacAddr = [2, 0, 0, 0, 0, 3];
        const MASTER_B: MacAddr = [2, 0, 0, 0, 0, 4];
        const THIRD: MacAddr = [2, 0, 0, 0, 0, 5];
        let announcement = |source, master, tsf_us, down_counter_tu| {
            let action = ActionFrame {
                kind: ActionKind::Psf, destination: [0xff; 6], source, compatibility_version: 0x10,
                tx: ActionTx { mac_sequence: 0, phy_tx_us: 0, target_tx_us: 0 },
                tlvs: vec![Tlv::SyncParams(SyncParams::channel_6(master, 0, down_counter_tu)),
                    Tlv::ElectionParamsV2(ElectionParamsV2::always_slave(master, 600, 1))],
            };
            RxFrame { payload: action.encode().unwrap(), tsf_us, host_us: 0,
                rssi_dbm: -40, channel: AWDL_CHANNEL, rx_rate: None }
        };
        for (source, elapsed_ms, down_counter_tu, switch) in [
            (THIRD, 500, 4, false),
            (THIRD, 1500, 4, true),
            (THIRD, 2000, 4, true),
            (PEER, 100, 4, true),
            (MASTER_A, 100, 4, true),
            (PEER, 100, u16::MAX, false),
        ] {
            let mut engine = engine(awdl_core::SimPhy::pair().0);
            let (events_tx, events) = mpsc::sync_channel(PIPELINE_EVENT_CAPACITY);
            engine.events = events_tx;
            let now = Instant::now();
            engine.handle_rx(announcement(PEER, MASTER_A, 1000, 4), now).unwrap();
            assert!(matches!(events.try_recv(), Ok(PipelineEvent::MasterSynced(MASTER_A))));
            engine.last_action = Some(now);
            engine.send_psf = true;
            // A lower TSF can be accepted only with a fresh clock.
            let candidate = announcement(source, MASTER_B, 1, down_counter_tu);
            engine.handle_rx(candidate, now + Duration::from_millis(elapsed_ms)).unwrap();
            assert_eq!(engine.stats.master_switches, u64::from(switch));
            if switch {
                assert_eq!(engine.master.as_ref().unwrap().addr, MASTER_B);
                assert_eq!(engine.last_action, None);
                assert!(!engine.send_psf);
                assert!(matches!(events.try_recv(), Ok(PipelineEvent::MasterSynced(MASTER_B))));
            } else {
                let master = engine.master.as_ref().unwrap();
                assert_eq!(master.addr, MASTER_A);
                assert_eq!(master.reference_local, now);
                assert_eq!(engine.last_action, Some(now));
                assert!(engine.send_psf);
            }
            assert!(events.try_recv().is_err());
        }
    }

    #[tokio::test]
    async fn selects_and_advertises_only_supported_channels() {
        for dual_band in [false, true] {
            let (tunes, channels) = mpsc::channel();
            let (attempts, frames) = mpsc::channel();
            let mut engine = engine(TestPhy { dual_band, ba_calls: None, tunes, attempts, results: vec![].into_iter() });
            engine.gating = TxGating::AvailabilityWindow;
            let mut action = ActionFrame {
                kind: ActionKind::Psf, destination: [0xff; 6], source: PEER, compatibility_version: 0x10,
                tx: ActionTx { mac_sequence: 0, phy_tx_us: 0, target_tx_us: 0 },
                tlvs: vec![Tlv::SyncParams(SyncParams::channel_6(PEER, 0, 4)),
                    Tlv::ElectionParamsV2(ElectionParamsV2::always_slave(PEER, 600, 1)),
                    Tlv::ChannelSequence(ChannelSequence::channel_149())],
            };
            for (index, channel) in [149, 44, AWDL_CHANNEL].into_iter().enumerate() {
                action.tlvs.truncate(2);
                if channel != AWDL_CHANNEL {
                    let mut seq = ChannelSequence::for_channel(channel);
                    if channel == 149 { seq.slots[1] = [44, 0x80]; }
                    action.tlvs.push(Tlv::ChannelSequence(seq));
                }
                let rx = RxFrame { payload: action.encode().unwrap(), tsf_us: index as u32, host_us: 0,
                    rssi_dbm: -40, channel: engine.active_channel, rx_rate: None };
                let now = Instant::now();
                engine.handle_rx(rx, now).unwrap();
                engine.maybe_send_action(now).unwrap();
                if channel != AWDL_CHANNEL && !dual_band {
                    assert_eq!(engine.active_channel, AWDL_CHANNEL);
                    assert!(frames.try_recv().is_err());
                } else {
                    assert_eq!(engine.active_channel, channel);
                    let sent = ActionFrame::parse(&frames.try_recv().unwrap()).unwrap();
                    assert!(sent.tlvs.iter().any(|t| matches!(t, Tlv::ChannelSequence(s) if s.channel(0) == Some(channel))));
                }
            }
            let expected = if dual_band { vec![149, 44, AWDL_CHANNEL] } else { vec![] };
            assert_eq!(channels.try_iter().collect::<Vec<_>>(), expected);
        }
    }

    #[test]
    fn bulk_activity_needs_an_open_connection_and_a_fast_frame_flow_and_decays_after_the_hold() {
        let t0 = Instant::now();
        let mut bulk = BulkActivity::default();
        // 연결이 없으면 프레임이 아무리 흘러도 벌크가 아니다.
        assert!(!bulk.observe(0, false, t0));
        assert!(!bulk.observe(10_000, false, t0 + Duration::from_millis(10)));
        // 핸드셰이크 수준의 느린 흐름(창마다 기준 미만)은 벌크가 아니다.
        let mut frames = 10_000;
        for i in 0..8 {
            frames += BULK_MIN_FRAMES - 1;
            assert!(!bulk.observe(frames, true, t0 + BULK_WINDOW * i));
        }
        let t1 = t0 + BULK_WINDOW * 8;
        assert!(!bulk.observe(frames, true, t1));
        assert!(bulk.observe(frames + BULK_MIN_FRAMES, true, t1 + Duration::from_millis(50)));
        // 흐름이 멈춰도 BULK_HOLD 동안은 유지하고 그 뒤 풀린다.
        let stalled = frames + BULK_MIN_FRAMES;
        assert!(bulk.observe(stalled, true, t1 + Duration::from_millis(900)));
        assert!(!bulk.observe(stalled, true, t1 + Duration::from_millis(50) + BULK_HOLD));
        // 연결이 닫히면 즉시 풀린다.
        assert!(bulk.observe(stalled + BULK_MIN_FRAMES, true, t1 + Duration::from_secs(2)));
        assert!(!bulk.observe(stalled + 2 * BULK_MIN_FRAMES, false, t1 + Duration::from_secs(2)));
        assert!(!bulk.is_active(t1 + Duration::from_secs(2)));
    }

    #[tokio::test]
    async fn bulk_data_suppresses_redundant_discovery_but_never_the_sync_keepalive() {
        let (attempts, frames) = mpsc::channel();
        let mut engine = engine(TestPhy {
            dual_band: false, ba_calls: None, tunes: mpsc::channel().0, attempts, results: vec![].into_iter(),
        });
        engine.gating = TxGating::AvailabilityWindow;
        engine.browsing = true;
        let action = ActionFrame {
            kind: ActionKind::Psf, destination: [0xff; 6], source: PEER, compatibility_version: 0x10,
            tx: ActionTx { mac_sequence: 0, phy_tx_us: 0, target_tx_us: 0 },
            tlvs: vec![Tlv::SyncParams(SyncParams::channel_6(PEER, 0, 4)),
                Tlv::ElectionParamsV2(ElectionParamsV2::always_slave(PEER, 600, 1))],
        };
        let rx = RxFrame { payload: action.encode().unwrap(), tsf_us: 0, host_us: 0,
            rssi_dbm: -40, channel: engine.active_channel, rx_rate: None };
        let now = Instant::now();
        engine.handle_rx(rx, now).unwrap();
        assert!(engine.master.is_some());

        // 벌크 스트리밍 중: PSF/MIF 동기화 프레임은 그대로 나가고, 알림·탐색 질의는 나가지 않는다.
        engine.maybe_send_action(now).unwrap();
        assert_eq!(engine.stats.action_tx, 1);
        ActionFrame::parse(&frames.try_recv().unwrap()).unwrap();
        engine.last_browse_query = Some(now);
        for elapsed in [REANNOUNCE_INTERVAL, REANNOUNCE_INTERVAL * 4] {
            engine.send_periodic_discovery(now + elapsed, 0, true);
            assert_eq!((engine.last_announce, engine.last_browse_query), (None, Some(now)));
        }
        // 동기화 keepalive는 벌크 여부와 무관하게 계속 송신된다 (PSF와 MIF가 번갈아 나간다).
        let before = engine.send_psf;
        engine.maybe_send_action(Instant::now()).unwrap();
        assert_eq!(engine.stats.action_tx, 2);
        assert_ne!(engine.send_psf, before);
        // 벌크가 길어져도 탐색은 굶지 않는다: 늘어난 주기에는 한 번 나간다.
        let late = now + BULK_DISCOVERY_INTERVAL;
        engine.send_periodic_discovery(late, 0, true);
        assert_eq!((engine.last_announce, engine.last_browse_query), (None, Some(late)));
        // 벌크가 끝나면 평소 주기로 즉시 복귀한다.
        let idle = late + REANNOUNCE_INTERVAL;
        engine.send_periodic_discovery(idle, 0, false);
        assert_eq!((engine.last_announce, engine.last_browse_query), (Some(idle), Some(idle)));
        // 열린 연결이 있으면 벌크가 아니어도 알림은 보내지 않는다 (기존 동작 유지).
        engine.send_periodic_discovery(idle + REANNOUNCE_INTERVAL, 1, false);
        assert_eq!(engine.last_announce, Some(idle));
    }

    #[tokio::test]
    async fn bulk_data_pauses_the_masterless_off_channel_scan() {
        let (tunes, channels) = mpsc::channel();
        let mut engine = engine(TestPhy {
            dual_band: true, ba_calls: None, tunes, attempts: mpsc::channel().0, results: vec![].into_iter(),
        });
        let t0 = engine.channel_since;
        let dwell = Duration::from_secs(1);
        assert!(engine.bulk.observe(0, true, t0 + dwell) || engine.bulk.observe(BULK_MIN_FRAMES, true, t0 + dwell));
        engine.maintain_channel(t0 + dwell).unwrap();
        assert!(channels.try_recv().is_err());
        assert_eq!(engine.active_channel, AWDL_CHANNEL);
        // 벌크가 풀리면 스캔이 재개된다.
        let idle = t0 + dwell + BULK_HOLD;
        assert!(!engine.bulk.is_active(idle));
        engine.maintain_channel(idle).unwrap();
        assert_eq!(channels.try_recv().unwrap(), 44);
    }

    #[tokio::test]
    async fn status_link_health_reports_rate_ba_rolling_retry_and_peak_rx_batch() {
        let mut engine = engine(TestPhy {
            dual_band: false, ba_calls: None, tunes: mpsc::channel().0, attempts: mpsc::channel().0, results: vec![].into_iter(),
        });
        let now = Instant::now();
        assert_eq!(engine.take_link_health(now), "tx_rate=24M ba=off retry_5s=0% (0/0) rx_batch_max=0 bulk=false");
        engine.stats.addressed_data_rx = 200;
        engine.stats.data_rx_retry = 25;
        engine.rx_batch_max = 37;
        engine.ba_blacklisted.insert((PEER, 0));
        engine.tx_rate.level = 1;
        engine.bulk.active_until = Some(now + BULK_HOLD);
        assert_eq!(engine.take_link_health(now), "tx_rate=54M ba=blacklisted retry_5s=13% (25/200) rx_batch_max=37 bulk=true");
        // 창은 매 로그마다 새로 시작한다: 누적값이 아니라 5초 구간 델타를 보여 준다.
        engine.stats.addressed_data_rx += 50;
        engine.stats.data_rx_retry += 1;
        assert_eq!(engine.take_link_health(now + BULK_HOLD), "tx_rate=54M ba=blacklisted retry_5s=2% (1/50) rx_batch_max=0 bulk=false");
        assert_eq!((retry_pct(0, 0), retry_pct(1, 3), retry_pct(64, 64)), (0, 33, 100));
        assert_eq!([TxRate::Ofdm6M, TxRate::Ofdm12M, TxRate::HtMcs0, TxRate::HtMcs7].map(tx_rate_label), ["6M", "12M", "MCS0", "MCS7"]);
    }

    #[tokio::test]
    async fn non_ba_link_retry_reaches_tcp_once() {
        let mut engine = engine(TestPhy {
            dual_band: true, ba_calls: None, tunes: mpsc::channel().0,
            attempts: mpsc::channel().0, results: vec![].into_iter(),
        });
        let mut ethernet = Vec::from(LOCAL);
        ethernet.extend(PEER);
        ethernet.extend(0x86ddu16.to_be_bytes());
        ethernet.resize(14 + 40, 0);
        ethernet[14] = 0x60;
        for (seq, retry) in [(4095, false), (4095, true), (4095, true), (0, true)] {
            let mut payload = Vec::new();
            encapsulate_ethernet_into(&ethernet, seq, seq, &mut payload).unwrap();
            if retry { payload[1] |= 8; }
            engine.handle_rx(RxFrame {
                payload, tsf_us: 0, host_us: 0, rssi_dbm: -40, channel: 149, rx_rate: None,
            }, Instant::now()).unwrap();
        }
        assert_eq!(engine.stats.data_rx, 2);
        assert_eq!((engine.stats.data_rx_retry, engine.stats.addressed_data_rx), (3, 4));
    }

    #[tokio::test]
    async fn retry_and_rate_follow_addressed_data_frames() {
        let mut engine = engine(TestPhy {
            dual_band: false, ba_calls: None, tunes: mpsc::channel().0, attempts: mpsc::channel().0, results: vec![].into_iter(),
        });
        for (kind, flags, addr, rate) in [(0x08, 0, LOCAL, 1), (0x88, 8, LOCAL, 7),
            (0x08, 8, PEER, 9), (0xd0, 8, LOCAL, 11)] {
            let mut payload = vec![kind, flags, 0, 0];
            payload.extend(addr);
            let rx = RxFrame { payload, tsf_us: 0, host_us: 0, rssi_dbm: -40, channel: 6, rx_rate: Some(rate) };
            engine.handle_rx(rx, Instant::now()).unwrap();
        }
        assert_eq!(engine.stats.data_rx_retry, 1);
        assert_eq!(engine.stats.last_rx_rate, Some(7));
    }

    async fn write_photo_ask(client: &mut tokio::io::DuplexStream) {
        use tokio::io::AsyncWriteExt;

        let mut file = plist::Dictionary::new();
        file.insert("FileName".into(), plist::Value::String("photo.jpg".into()));
        let mut request = plist::Dictionary::new();
        request.insert("Files".into(), plist::Value::Array(vec![plist::Value::Dictionary(file)]));
        let mut body = Vec::new();
        plist::to_writer_binary(&mut body, &request).unwrap();
        let header = format!("POST /Ask HTTP/1.1\r\nContent-Length: {}\r\n\r\n", body.len());
        client.write_all(header.as_bytes()).await.unwrap();
        client.write_all(&body).await.unwrap();
    }

    #[tokio::test]
    async fn gui_channel_controls_ask_response() {
        use tokio::io::{AsyncBufReadExt, BufReader};

        for (decision, status) in [(AskDecision::Accept, 200), (AskDecision::Decline, 403)] {
            let (receiver, asks, _events) = AirDropReceiver::new(ReceiverConfig::new("PC", "."));
            let (tx, mut gui) = tokio::sync::mpsc::channel(1);
            let handler = tokio::spawn(ask_loop(asks, AskMode::Channel(tx), mpsc::sync_channel(1).0));
            let (mut client, stream) = tokio::io::duplex(4096);
            let server = tokio::spawn(async move { receiver.serve_connection(stream).await });
            write_photo_ask(&mut client).await;
            let ask = tokio::time::timeout(Duration::from_secs(2), gui.recv()).await.unwrap().unwrap();
            assert_eq!(ask.info.files[0].name, "photo.jpg");
            assert!(ask.respond(decision));
            let mut status_line = String::new();
            BufReader::new(client).read_line(&mut status_line).await.unwrap();
            assert!(status_line.starts_with(&format!("HTTP/1.1 {status} ")));
            server.await.unwrap().unwrap();
            handler.await.unwrap();
        }
    }

    #[tokio::test]
    async fn expired_ask_emits_no_decision() {
        let dir = tempfile::tempdir().unwrap();
        let mut config = ReceiverConfig::new("PC", dir.path());
        config.ask_timeout = Duration::from_millis(20);
        let (receiver, mut asks, mut server_events) = AirDropReceiver::new(config);
        let (mut client, stream) = tokio::io::duplex(4096);
        let server = tokio::spawn(async move { receiver.serve_connection(stream).await });
        write_photo_ask(&mut client).await;

        let pending = tokio::time::timeout(Duration::from_secs(2), asks.recv()).await.unwrap().unwrap();
        let event = tokio::time::timeout(Duration::from_secs(2), server_events.recv()).await.unwrap();
        assert!(matches!(event, Some(ReceiverEvent::AskTimedOut(_))));
        assert!(tokio::time::Instant::now() >= pending.deadline());

        let (queue, queued_asks) = tokio::sync::mpsc::channel(1);
        queue.send(pending).await.unwrap();
        drop(queue);
        let (events, received) = mpsc::sync_channel(PIPELINE_EVENT_CAPACITY);
        ask_loop(queued_asks, AskMode::AutoAccept, events).await;
        assert!(received.try_recv().is_err());
        server.abort();
    }

    #[test]
    fn hostname_label_sanitizes() {
        assert_eq!(hostname_label("Kim's PC (Home)"), "Kim-s-PC-Home");
        assert_eq!(hostname_label("김철수"), "windrop");
        assert_eq!(hostname_label(&"a".repeat(80)).len(), 63);
    }

    #[test]
    fn instance_id_is_hex_mac() {
        assert_eq!(instance_id([0x02, 0xab, 0, 1, 2, 0xff]), "02ab000102ff");
    }

    #[tokio::test]
    async fn tx_not_ready_stops_engine_like_rx_disconnect() {
        let frame = || {
            let mut eth = vec![0; 54];
            eth[..6].copy_from_slice(&PEER);
            eth[6..12].copy_from_slice(&LOCAL);
            eth[12..15].copy_from_slice(&[0x86, 0xdd, 0x60]);
            eth
        };
        let phy = || {
            let (tunes, tunes_rx) = mpsc::channel();
            let (attempts, attempts_rx) = mpsc::channel();
            (
                TestPhy {
                    dual_band: false,
                    ba_calls: None,
                    tunes,
                    attempts,
                    results: vec![Err(PhyError::NotReady)].into_iter(),
                },
                (tunes_rx, attempts_rx),
            )
        };
        let (p, _keep) = phy();
        let mut e = engine(p);
        e.stack.device.requeue_tx_frame(frame());
        assert!(matches!(e.flush_data_tx(), Err(PhyError::NotReady)));
        assert_eq!((e.stats.tx_errors, e.stats.data_tx), (1, 0));

        let (p, _keep2) = phy();
        let mut e = engine(p);
        let (events, received) = mpsc::sync_channel(PIPELINE_EVENT_CAPACITY);
        e.events = events;
        e.stack.device.requeue_tx_frame(frame());
        let err = e.run(&AtomicBool::new(false), Duration::ZERO).unwrap_err();
        assert!(matches!(err, PipelineError::Phy(PhyError::NotReady)));
        assert!(received.try_iter().any(|ev| matches!(ev, PipelineEvent::EngineStopped(Some(_)))));
    }

    #[derive(Default)]
    struct RxTestPhy {
        dual_band: bool,
        polls: VecDeque<Result<Option<RxFrame>, PhyError>>,
        checks: VecDeque<Result<(), PhyError>>,
    }

    impl RadioPhy for RxTestPhy {
        fn capabilities(&self) -> RadioCapabilities {
            RadioCapabilities { supports_5ghz: self.dual_band, ..Default::default() }
        }
        fn rx(&mut self) -> Result<Option<RxFrame>, PhyError> {
            self.polls.pop_front().unwrap_or(Ok(None))
        }
        fn health_check(&mut self) -> Result<(), PhyError> {
            self.checks.pop_front().expect("unexpected PHY health check")
        }
        fn set_channel(&mut self, _: u8) -> Result<(), PhyError> { Ok(()) }
        fn tx(&mut self, _: &[u8], _: TxRate) -> Result<(), PhyError> { Ok(()) }
        fn set_mac_addr(&mut self, _: MacAddr) -> Result<(), PhyError> { Ok(()) }
    }

    #[tokio::test]
    async fn continuous_rx_errors_stop_the_engine_at_two_seconds() {
        let error = || Err(PhyError::Transport("RX failed".into()));
        let mut engine = engine(RxTestPhy {
            polls: [error(), error(), error()].into(),
            ..Default::default()
        });
        let start = engine.epoch;
        engine.step(start).unwrap();
        engine.step(start + Duration::from_millis(1999)).unwrap();
        let result = engine.step(start + Duration::from_secs(2));
        assert!(matches!(result, Err(PipelineError::Phy(PhyError::NotReady))));
        assert_eq!(engine.stats.rx_errors, 3);
        assert_eq!(engine.stats.watchdog_checks, 0);
    }

    #[tokio::test]
    async fn successful_rx_polls_reset_the_error_streak() {
        let error = || Err(PhyError::Transport("RX failed".into()));
        let frame = RxFrame { payload: vec![], tsf_us: 0, host_us: 0, rssi_dbm: -40, channel: 6, rx_rate: None };
        let mut engine = engine(RxTestPhy {
            polls: [error(), Ok(Some(frame)), error(), Ok(None), error(), Err(PhyError::NotReady)].into(),
            ..Default::default()
        });
        let start = engine.epoch;
        engine.step(start).unwrap();
        let received = start + Duration::from_secs(2);
        engine.step(received).unwrap();
        assert_eq!(engine.last_rx_at, received);
        assert_eq!((engine.rx_err_since, engine.rx_err_count), (Some(received), 1));
        engine.step(received + Duration::from_secs(1)).unwrap();
        assert_eq!((engine.rx_err_since, engine.rx_err_count), (None, 0));
        let retry = received + Duration::from_secs(3);
        engine.step(retry).unwrap();
        assert_eq!(engine.stats.rx_errors, 3);
        assert!(matches!(engine.step(retry), Err(PipelineError::Phy(PhyError::NotReady))));
        assert_eq!(engine.stats.rx_errors, 4);
    }

    #[tokio::test]
    async fn silent_watchdog_checks_both_bands_every_fifteen_seconds() {
        for dual_band in [false, true] {
            let mut engine = engine(RxTestPhy {
                dual_band,
                checks: [Ok(()), Err(PhyError::Transport("watchdog probe failed".into()))].into(),
                ..Default::default()
            });
            engine.gating = TxGating::AvailabilityWindow;
            let start = engine.epoch;
            engine.step(start + Duration::from_millis(14_999)).unwrap();
            assert_eq!(engine.stats.watchdog_checks, 0);
            let first_check = start + Duration::from_secs(15);
            engine.step(first_check).unwrap();
            assert_eq!(engine.stats.watchdog_checks, 1);
            assert_eq!(engine.last_rx_at, first_check);
            engine.step(first_check + Duration::from_millis(14_999)).unwrap();
            assert_eq!(engine.stats.watchdog_checks, 1);
            let result = engine.step(first_check + Duration::from_secs(15));
            assert!(matches!(result, Err(PipelineError::Phy(PhyError::Transport(message)))
                if message == "watchdog probe failed"));
            assert_eq!(engine.stats.watchdog_checks, 2);
            assert_eq!(engine.last_rx_at, first_check);
        }
    }

    #[test]
    fn probe_cooldown_is_bounded_and_evicts_expired_then_oldest() {
        let t0 = Instant::now();
        let mut cd = ProbeState::default();
        cd.set("ok".into(), t0, PROBE_COOLDOWN_OK, None);
        cd.set("fail".into(), t0, PROBE_COOLDOWN_FAIL, None);
        assert!(cd.suppresses("ok", None, t0 + Duration::from_secs(59)) && !cd.suppresses("ok", None, t0 + PROBE_COOLDOWN_OK));
        assert!(cd.suppresses("fail", Some("new ID"), t0 + Duration::from_secs(2)) && !cd.suppresses("fail", None, t0 + PROBE_COOLDOWN_FAIL));
        for i in 0..PROBE_COOLDOWN_CAP * 2 {
            cd.set(format!("p{i}"), t0 + Duration::from_millis(i as u64), PROBE_COOLDOWN_OK, None);
            assert!(cd.holds.len() <= PROBE_COOLDOWN_CAP);
        }
        assert!(!cd.holds.contains_key("fail") && !cd.holds.contains_key("p0"));
        assert!(cd.holds.contains_key(&format!("p{}", PROBE_COOLDOWN_CAP * 2 - 1)));
        let later = t0 + Duration::from_secs(600);
        cd.set("new".into(), later, PROBE_COOLDOWN_FAIL, None);
        assert_eq!(cd.holds.len(), 1);
        cd.holds.clear();
        assert!(!cd.suppresses("new", None, later));
    }

    #[tokio::test]
    async fn exact_mdns_recipient_waits_for_an_advertised_id() {
        let mut engine = engine(TestPhy {
            dual_band: false, ba_calls: None, tunes: mpsc::channel().0,
            attempts: mpsc::channel().0, results: vec![].into_iter(),
        });
        let now = Instant::now();
        engine.active_awdl_peers.insert(PEER, now);
        engine.require_mdns_id = true;
        engine.broadcast_browse_queries(now);
        assert!(lock(&engine.probes).in_flight.is_empty());
        let ip = airdrop_stack::net::eui64_link_local(PEER);
        let occupied = engine.probe_limit.clone().try_acquire_many_owned(2).unwrap();
        lock(&engine.advertised).remember(DiscoveredPeer { id: "advertised-id".into(), ip, port: 8770, flags: None }, now, false);
        engine.broadcast_browse_queries(now);
        assert!(lock(&engine.probes).in_flight.is_empty());
        drop(occupied);
        engine.broadcast_browse_queries(now);
        assert_eq!(lock(&engine.probes).in_flight[&format!("{ip}:8770")].advertised_id.as_deref(), Some("advertised-id"));
    }

    #[test]
    fn advertised_port_matches_the_selected_service_and_expires() {
        let now = Instant::now();
        let mut peers = AdvertisedPeers::default();
        let peer = PeerInfo {
            id: "phone".into(), ip: airdrop_stack::net::eui64_link_local(PEER), port: 8770,
            computer_name: None, model_name: None, discoverable: true, cert_sha256: Some([1; 32]),
        };
        let mut ad = DiscoveredPeer { id: "PHONE".into(), ip: peer.ip, port: 9000, flags: None };
        peers.remember(ad.clone(), now, false);
        ad.port += 1;
        peers.remember(ad.clone(), now, false);
        assert_eq!(peers.recent(now).count(), 1);
        peers.remember(DiscoveredPeer { id: "other".into(), port: 9002, ..ad.clone() }, now, false);
        assert_eq!(peers.port_for(&peer, now), 9001);
        assert_eq!(peers.port_for(&peer, now + ACTIVE_PEER_TTL), 8770);
        for i in 0..MAX_ADVERTISED_PEERS {
            peers.remember(DiscoveredPeer { id: format!("another-{i}"), ..ad.clone() }, now, false);
        }
        assert_eq!(peers.recent(now).count(), MAX_ADVERTISED_PEERS);
        assert_eq!(peers.port_for(&peer, now), 8770);
    }

    #[tokio::test]
    async fn send_defers_discovery_until_the_next_idle_tick() {
        let mut engine = engine(TestPhy {
            dual_band: false, ba_calls: None, tunes: mpsc::channel().0,
            attempts: mpsc::channel().0, results: vec![].into_iter(),
        });
        let now = Instant::now();
        let ip = Ipv6Addr::new(0xfe80, 0, 0, 0, 0, 0, 0, 9);
        let peer = DiscoveredPeer { id: "phone".into(), ip, port: 9000, flags: None };
        engine.send_wakeup = true;
        engine.handle_discovered_peers(vec![peer], now);
        assert!(lock(&engine.probes).in_flight.is_empty());
        assert!(engine.pending_mdns_probe);

        engine.active_awdl_peers.insert(PEER, now);
        engine.broadcast_browse_queries(now);
        engine.handle_discovered_peers(Vec::new(), now);
        assert!(lock(&engine.probes).in_flight.is_empty());
        assert!(engine.pending_mdns_probe);

        engine.send_wakeup = false;
        engine.handle_discovered_peers(Vec::new(), now);
        assert!(!engine.pending_mdns_probe);
        let probes = lock(&engine.probes);
        assert_eq!(probes.in_flight.len(), 1);
        assert_eq!(probes.in_flight[&format!("{ip}:9000")].advertised_id.as_deref(), Some("phone"));
    }

    #[tokio::test]
    async fn passive_discovery_retries_only_the_waiting_peer_while_its_advertisement_is_fresh() {
        for elapsed in [PROBE_COOLDOWN_FAIL + Duration::from_secs(1), ACTIVE_PEER_TTL] {
            let mut engine = engine(TestPhy {
                dual_band: false, ba_calls: None, tunes: mpsc::channel().0,
                attempts: mpsc::channel().0, results: vec![].into_iter(),
            });
            assert!(!engine.browsing);
            // Close the local command receiver so the first two probes release their slots.
            engine.cmd_tx = mpsc::sync_channel(16).0;
            let peers: Vec<_> = (1..=3).map(|n| DiscoveredPeer {
                id: format!("phone-{n}"), ip: Ipv6Addr::new(0xfe80, 0, 0, 0, 0, 0, 0, n),
                port: 8770, flags: None,
            }).collect();
            let third = format!("{}:{}", peers[2].ip, peers[2].port);
            let now = Instant::now();
            engine.handle_discovered_peers(peers, now);
            assert!(engine.pending_mdns_probe);
            assert_eq!(lock(&engine.probes).in_flight.len(), 2);
            tokio::time::timeout(Duration::from_secs(2), async {
                while engine.probe_limit.available_permits() < 2 { tokio::task::yield_now().await; }
            }).await.unwrap();
            engine.handle_discovered_peers(Vec::new(), now + elapsed);
            let probes = lock(&engine.probes);
            assert!(!engine.pending_mdns_probe);
            assert_eq!(probes.in_flight.contains_key(&third), elapsed < ACTIVE_PEER_TTL);
            assert_eq!(probes.in_flight.len(), usize::from(elapsed < ACTIVE_PEER_TTL));
        }
    }

    #[tokio::test]
    async fn outgoing_connect_retries_full_queue_then_busy_stack() {
        let identity = tls::generate_self_signed("test").unwrap();
        let connector = tls::connector(&identity).unwrap();
        let peer = PeerInfo {
            id: "peer".into(), ip: airdrop_stack::net::eui64_link_local(PEER), port: 8770,
            computer_name: None, model_name: None, discoverable: true, cert_sha256: None,
        };
        let (tx, rx) = mpsc::sync_channel(1);
        tx.try_send(EngineCommand::NudgePeer).unwrap();
        let start = Instant::now();
        let mut connect = std::pin::pin!(connect_peer_tls_retrying(tx, connector, Arc::default(), &peer));
        tokio::select! {
            biased;
            _ = &mut connect => panic!("a full command queue ended the connect attempt"),
            () = std::future::ready(()) => {}
        }
        assert!(matches!(rx.try_recv(), Ok(EngineCommand::NudgePeer)));
        let engine = tokio::task::spawn_blocking(move || {
            let next_reply = || {
                let EngineCommand::Connect { reply, .. } = rx.recv_timeout(Duration::from_secs(2)).unwrap()
                    else { panic!("expected a connect request") };
                reply
            };
            let first = next_reply();
            assert!(start.elapsed() >= Duration::from_millis(150));
            let busy = Instant::now();
            assert!(first.send(Err(std::io::ErrorKind::WouldBlock.into())).is_ok());
            let retry = next_reply();
            assert!(busy.elapsed() >= Duration::from_millis(150));
            // A distinct terminal reply proves the caller received the retry's result.
            assert!(retry.send(Err(std::io::ErrorKind::TimedOut.into())).is_ok());
        });
        assert_eq!(connect.await.err(), Some(SendError::ConnectTimeout));
        engine.await.unwrap();
    }

    #[tokio::test]
    async fn full_connect_queue_expires_at_the_connect_deadline() {
        let (tx, _rx) = mpsc::sync_channel(1);
        tx.try_send(EngineCommand::NudgePeer).unwrap();
        let deadline = tokio::time::Instant::now() + Duration::from_millis(25);
        let result = queue_connect(&tx, Ipv6Addr::LOCALHOST, 8770, deadline).await;
        assert_eq!(result.err(), Some(SendError::ConnectTimeout));
        assert!(tokio::time::Instant::now() >= deadline);
    }

    #[tokio::test]
    async fn outgoing_connection_reports_the_stack_timeout_and_engine_stop() {
        let identity = tls::generate_self_signed("test").unwrap();
        let connector = tls::connector(&identity).unwrap();
        let peer = PeerInfo {
            id: "peer".into(), ip: airdrop_stack::net::eui64_link_local(PEER), port: 8770,
            computer_name: None, model_name: None, discoverable: true, cert_sha256: None,
        };
        for expected in [SendError::ConnectTimeout, SendError::EngineStopped] {
            let (tx, rx) = mpsc::sync_channel(ENGINE_COMMAND_CAPACITY);
            let timed_out = expected == SendError::ConnectTimeout;
            let engine = tokio::task::spawn_blocking(move || {
                for _ in 0..2 {
                    let EngineCommand::Connect { reply, .. } = rx.recv_timeout(Duration::from_secs(2)).unwrap()
                        else { panic!("expected a connect request") };
                    if timed_out {
                        let _ = reply.send(Err(std::io::ErrorKind::TimedOut.into()));
                    }
                }
            });
            assert_eq!(connect_peer_tls(tx.clone(), connector.clone(), peer.ip, peer.port).await.err(), Some(expected.clone()));
            let result = connect_peer_tls_retrying(tx, connector.clone(), Arc::default(), &peer).await;
            assert_eq!(result.err(), Some(expected));
            engine.await.unwrap();
        }
    }

    #[test]
    fn stalled_pipeline_reader_bounds_http_events_and_delivers_every_accepted_item() {
        use airdrop_stack::http::HttpConn;

        let dir = tempfile::tempdir().unwrap();
        let (phy, _other) = awdl_core::SimPhy::pair();
        let mut config = PipelineConfig::new(LOCAL, "PC", SaveDir::new(dir.path().to_owned()).unwrap());
        let (ui, mut prompts) = async_mpsc::channel(1);
        config.ask_mode = AskMode::Channel(ui);
        let pipeline = Pipeline::start(Box::new(phy), config).unwrap();
        while pipeline.events_tx.try_send(PipelineEvent::Awake).is_ok() {}
        let rt = pipeline.runtime_handle();
        let receiver = pipeline.receiver.clone();
        let accepted = rt.block_on(async move {
            let ui = tokio::spawn(async move {
                while let Some(ask) = prompts.recv().await {
                    assert!(ask.respond(AskDecision::Accept));
                }
            });
            let (peer, stream) = tokio::io::duplex(4096);
            let server = tokio::spawn(async move { receiver.serve_connection(stream).await.unwrap() });
            let mut client = HttpConn::new(peer);
            let count = tokio::time::timeout(Duration::from_secs(5), async {
                for i in 0..128 {
                    let mut dict = plist::Dictionary::new();
                    dict.insert("Items".into(), plist::Value::Array(vec![i.to_string().into()]));
                    let mut body = Vec::new();
                    plist::to_writer_binary(&mut body, &dict).unwrap();
                    client.write_request("POST", "/Ask", "PC", None, &body, &[]).await.unwrap();
                    let response = client.read_response().await.unwrap();
                    client.read_response_body(&response, 4096).await.unwrap();
                    if response.status == 503 {
                        return i;
                    }
                    assert_eq!(response.status, 200);
                }
                panic!("stalled UI never applied backpressure");
            }).await.expect("HTTP worker blocked on the UI");
            drop(client);
            server.await.unwrap();
            ui.abort();
            count
        });
        assert!(accepted > 0);
        let deadline = Instant::now() + Duration::from_secs(5);
        for i in 0..accepted {
            loop {
                let event = pipeline.events().recv_timeout(deadline.saturating_duration_since(Instant::now())).unwrap();
                if let PipelineEvent::Receiver(event) = event {
                    assert!(matches!(event, ReceiverEvent::ItemsAccepted(v) if v == [i.to_string()]));
                    break;
                }
            }
        }
        while pipeline.events_tx.try_send(PipelineEvent::Awake).is_ok() {}
        pipeline.stop().unwrap();
    }

    #[test]
    fn send_rejects_insufficient_temp_space_before_connecting() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("payload");
        std::fs::write(&path, [0; 256]).unwrap();
        let (phy, _peer) = awdl_core::SimPhy::pair();
        let mut config = PipelineConfig::new(LOCAL, "test", SaveDir::new(dir.path().to_owned()).unwrap());
        config.ble_wakeup = false;
        config.disk_space = |path| {
            assert_eq!(path, std::env::temp_dir());
            Ok(1024 * 1024 + 256)
        };
        let pipeline = Pipeline::start(Box::new(phy), config).unwrap();
        let peer = PeerInfo {
            id: "peer".into(), ip: airdrop_stack::net::eui64_link_local(PEER), port: 8770,
            computer_name: None, model_name: None, discoverable: true, cert_sha256: Some([1; 32]),
        };
        pipeline.send_files(peer, vec![path], None, Arc::new(AtomicBool::new(false)));
        let deadline = Instant::now() + Duration::from_secs(2);
        loop {
            let event = pipeline.events().recv_timeout(deadline.saturating_duration_since(Instant::now())).unwrap();
            if let PipelineEvent::SendFailed(error) = event {
                assert_eq!(error, SendError::Prepare(format!(
                    "Transfer spool needs 1048833 bytes in {}, 1048832 bytes available", std::env::temp_dir().display()
                )));
                break;
            }
        }
    }

    #[test]
    fn cancelled_send_releases_its_slot_before_reporting_and_stop_cancels_active_work() {
        let dir = tempfile::tempdir().unwrap();
        let (phy, _other) = awdl_core::SimPhy::pair();
        let config = PipelineConfig::new(LOCAL, "test", SaveDir::new(dir.path().to_owned()).unwrap());
        let pipeline = Pipeline::start(Box::new(phy), config).unwrap();
        let cancel = Arc::new(AtomicBool::new(true));
        let peer = PeerInfo {
            id: "peer".into(), ip: airdrop_stack::net::eui64_link_local(PEER), port: 8770,
            computer_name: None, model_name: None, discoverable: true, cert_sha256: Some([1; 32]),
        };
        for _ in 0..2 {
            pipeline.send_files(peer.clone(), vec![dir.path().join("missing")], None, cancel.clone());
            let deadline = Instant::now() + Duration::from_secs(2);
            loop {
                let event = pipeline.events().recv_timeout(deadline.saturating_duration_since(Instant::now())).unwrap();
                if let PipelineEvent::SendFailed(error) = event {
                    assert_eq!(error, SendError::Cancelled);
                    break;
                }
            }
            assert!(lock(&pipeline.send_cancel).is_none());
        }
        cancel.store(false, Ordering::Release);
        pipeline.cancel_send();
        assert!(!cancel.load(Ordering::Acquire));
        let active = Arc::new(AtomicBool::new(false));
        *lock(&pipeline.send_cancel) = Some(SendCancel::new(active.clone()));
        pipeline.stop().unwrap();
        assert!(active.load(Ordering::Acquire));
    }

    fn start_test_probe(state: &Arc<Mutex<ProbeState>>, key: &str, advertised_id: Option<&str>) -> ProbeGuard {
        ProbeGuard::start(state, &mut lock(state), key.into(), advertised_id)
    }

    #[test]
    fn goodbye_discards_queued_and_in_flight_discoveries_before_reprobe() {
        let state = Arc::new(Mutex::new(ProbeState::default()));
        let mut peer = PeerInfo {
            id: "phone".into(), ip: "fe80::1".parse().unwrap(), port: 9000,
            computer_name: None, model_name: None, discoverable: true, cert_sha256: None,
        };
        let key = format!("{}:{}", peer.ip, peer.port);
        let old = start_test_probe(&state, &key, Some("phone"));
        let permits = Arc::new(tokio::sync::Semaphore::new(1));
        {
            let mut probes = lock(&state);
            let now = Instant::now();
            probes.set("fe80::1:8770".into(), now, PROBE_COOLDOWN_OK, None);
            probes.set("fe80::1:2:8770".into(), now, PROBE_COOLDOWN_OK, None);
            probes.ready.push_back((peer.clone(), permits.clone().try_acquire_owned().unwrap()));
            probes.forget("PHONE", peer.ip);
            assert!(probes.ready.is_empty());
            assert_eq!(permits.available_permits(), 1);
            assert!(!probes.holds.contains_key("fe80::1:8770"));
            assert!(probes.holds.contains_key("fe80::1:2:8770"));
        }
        let fresh = start_test_probe(&state, &key, Some("phone"));
        assert!(!old.mark_ok(&mut lock(&state), &mut peer));
        drop(old);
        assert!(fresh.mark_ok(&mut lock(&state), &mut peer));
    }

    #[test]
    fn probe_guard_clears_in_flight_and_sets_cooldown_even_on_panic() {
        let state = Arc::new(Mutex::new(ProbeState::default()));
        let g = start_test_probe(&state, "a", None);
        assert!(std::thread::spawn(move || { let _g = g; panic!("probe panicked"); }).join().is_err());
        let mut state = lock(&state);
        assert!(state.in_flight.is_empty());
        let now = Instant::now();
        assert!(state.suppresses("a", Some("advertised"), now) && !state.suppresses("a", None, now + PROBE_COOLDOWN_FAIL));
    }

    #[test]
    fn advertised_id_during_or_after_mac_probe_keeps_endpoints_and_pins_separate() {
        let now = Instant::now();
        let state = Arc::new(Mutex::new(ProbeState::default()));
        let peer = |id: &str, ip: &str, cert| PeerInfo {
            id: id.into(), ip: ip.parse().unwrap(), port: 8770, computer_name: None, model_name: None,
            discoverable: true, cert_sha256: Some([cert; 32]),
        };
        let mut a = peer("aabb00000001", "fe80::1", 1);
        let mut b = peer("aabb00000002", "fe80::2", 2);
        let key_a = format!("{}:{}", a.ip, a.port);
        let key_b = format!("{}:{}", b.ip, b.port);
        let probe_a = start_test_probe(&state, &key_a, None);
        let probe_b = start_test_probe(&state, &key_b, None);
        assert!(lock(&state).suppresses(&key_a, Some("device-a"), now));
        assert!(probe_a.mark_ok(&mut lock(&state), &mut a));
        assert!(probe_b.mark_ok(&mut lock(&state), &mut b));
        assert_eq!((a.id.as_str(), a.cert_sha256), ("device-a", Some([1; 32])));
        assert_eq!((b.id.as_str(), b.cert_sha256), ("aabb00000002", Some([2; 32])));
        assert!(lock(&state).suppresses(&key_a, Some("device-a"), now));
        assert!(lock(&state).suppresses(&key_b, Some("AABB00000002"), now));
        assert!(!lock(&state).suppresses(&key_b, Some("device-b"), now));
        let advertised = start_test_probe(&state, &key_b, Some("device-b"));
        assert!(lock(&state).suppresses(&key_b, None, now));
        let mut fresh = peer("device-b", "fe80::2", 3);
        assert!(advertised.mark_ok(&mut lock(&state), &mut fresh));
        assert_eq!((fresh.id.as_str(), fresh.cert_sha256), ("device-b", Some([3; 32])));
        assert!(lock(&state).suppresses(&key_b, Some("rotated-id"), now));
        assert!(lock(&state).in_flight.is_empty());
    }

    #[tokio::test]
    async fn cancel_send_sets_flag_and_wakes_stalled_waiters() {
        let cancel = SendCancel::new(Arc::new(AtomicBool::new(false)));
        let waiter = tokio::spawn({ let c = cancel.clone(); async move { c.cancelled().await } });
        tokio::task::yield_now().await;
        cancel.cancel();
        tokio::time::timeout(Duration::from_secs(2), waiter).await.unwrap().unwrap();

        let cancel = SendCancel::new(Arc::new(AtomicBool::new(false)));
        let _bridge = cancel.spawn_flag_bridge();
        let notified = cancel.notify.notified();
        tokio::pin!(notified);
        notified.as_mut().enable();
        cancel.flag.store(true, Ordering::SeqCst);
        tokio::time::timeout(Duration::from_secs(2), notified).await.unwrap();

        assert_eq!(map_client_error(airdrop_stack::Error::Cancelled), SendError::Cancelled);
        assert_eq!(map_client_error(airdrop_stack::Error::PeerIdentityChanged), SendError::PeerIdentityChanged);
    }

    #[tokio::test]
    async fn failed_ba_start_only_sends_decline_and_unsent_accept_releases_hardware() {
        let now = Instant::now();
        for fail_start in [true, false] {
            let (ba_calls, calls) = mpsc::channel();
            let (attempts, frames) = mpsc::channel();
            let results = if fail_start { vec![Err(PhyError::Unsupported)] } else { vec![Ok(()), Err(PhyError::Busy)] };
            let mut engine = engine(TestPhy {
                dual_band: true, ba_calls: Some(ba_calls), tunes: mpsc::channel().0, attempts, results: results.into_iter(),
            });
            let request = AddbaRequest {
                destination: LOCAL, source: PEER, bssid: awdl_core::AWDL_BSSID, dialog_token: 7,
                parameters: (8 << 6) | 2, timeout_tu: 0, starting_sequence_control: 4095 << 4,
            };
            engine.handle_addba(&request, now).unwrap();
            assert_eq!(calls.try_recv().unwrap(), BaCall::Start(PEER, 0, 4095, 8, false));
            let reply = frames.try_recv().unwrap();
            assert_eq!(&reply[24..27], &[3, 1, 7]);
            assert_eq!(u16::from_le_bytes([reply[27], reply[28]]), if fail_start { 37 } else { 0 });
            assert!(frames.try_recv().is_err());
            assert_eq!(calls.try_recv().ok(), (!fail_start).then_some(BaCall::Stop(PEER, 0)));
            assert_eq!(engine.stats.addba_declined, u64::from(fail_start));
            assert_eq!(engine.stats.addba_accepted, 0);
            assert_eq!(engine.reorder.active_sessions(), 0);
        }
    }

    #[tokio::test]
    async fn hw_ba_radio_accepts_addba_reorders_qos_and_advertises_vht80() {
        let (tunes, _channels) = mpsc::channel();
        let (attempts, frames) = mpsc::channel();
        let (ba_calls, calls) = mpsc::channel();
        let mut engine = engine(TestPhy {
            dual_band: true,
            ba_calls: Some(ba_calls),
            tunes,
            attempts,
            results: vec![].into_iter(),
        });

        // 1) Sync on Ch 149 -> engine tunes to Bw80 and advertises Tag 17 VHT80 + 1SS HT.
        let now = Instant::now();
        let action = ActionFrame {
            kind: ActionKind::Psf,
            destination: [0xff; 6],
            source: PEER,
            compatibility_version: 0x10,
            tx: ActionTx { mac_sequence: 0, phy_tx_us: 0, target_tx_us: 0 },
            tlvs: vec![
                Tlv::SyncParams(SyncParams::for_channel_with_timing(PEER, 0, 4, 16, 4, 149)),
                Tlv::ElectionParamsV2(ElectionParamsV2::always_slave(PEER, 600, 1)),
                Tlv::ChannelSequence(ChannelSequence::channel_149()),
            ],
        };
        engine.handle_rx(RxFrame {
            payload: action.encode().unwrap(), tsf_us: 1000, host_us: 0,
            rssi_dbm: -40, channel: 149, rx_rate: None,
        }, now).unwrap();
        assert_eq!((engine.active_channel, engine.active_width), (149, ChannelWidth::Bw80));
        engine.maybe_send_action(now).unwrap();
        let sent_action = ActionFrame::parse(&frames.try_recv().unwrap()).unwrap();
        assert!(sent_action.tlvs.iter().any(|t| matches!(t, Tlv::HtCapabilities(ht)
            if ht.rx_mcs_mask == [0xff] && ht.capability_info & 0x81 == 0)));
        assert!(sent_action.tlvs.iter().any(|t| matches!(t, Tlv::VhtCapabilities(vht)
            if vht.mcs_set == [0xfe, 0xff, 0x86, 1, 0xfe, 0xff, 0x86, 1] && vht.capability_info & 0x90 == 0)));

        // 2) Incoming ADDBA Request -> engine sends ADDBA Response (status = 0, win = 32, amsdu = 1).
        let mut addba_req = Vec::new();
        addba_req.extend([0xd0, 0x00, 0x00, 0x00]);
        addba_req.extend(LOCAL);
        addba_req.extend(PEER);
        addba_req.extend(awdl_core::AWDL_BSSID);
        addba_req.extend(0u16.to_le_bytes());
        let params: u16 = 0x0001 | (1 << 1) | (64 << 6); // amsdu=1, immediate, tid=0, win=64
        addba_req.extend([3, 0, 7]);
        addba_req.extend(params.to_le_bytes());
        addba_req.extend(0u16.to_le_bytes());
        addba_req.extend((10u16 << 4).to_le_bytes()); // SSN = 10
        engine.handle_rx(RxFrame {
            payload: addba_req, tsf_us: 2000, host_us: 0, rssi_dbm: -40, channel: 149, rx_rate: None,
        }, now).unwrap();
        assert_eq!(engine.stats.addba_accepted, 1);
        assert_eq!(engine.stats.addba_declined, 0);
        assert_eq!(calls.try_recv().unwrap(), BaCall::Start(PEER, 0, 10, BA_WINDOW_SIZE, true));
        let resp = frames.try_recv().unwrap();
        assert_eq!(u16::from_le_bytes([resp[27], resp[28]]), 0); // Status = Success
        let resp_params = u16::from_le_bytes([resp[29], resp[30]]);
        assert_eq!((resp_params >> 6) & 0x03ff, BA_WINDOW_SIZE);
        assert_eq!(resp_params & 1, 1);

        // 3) Out-of-order QoS Data frames (SN=11 then SN=10): SN=11 held until SN=10 arrives!
        let make_qos = |sn: u16| {
            let mut eth = vec![0u8; 54];
            eth[..6].copy_from_slice(&LOCAL);
            eth[6..12].copy_from_slice(&PEER);
            eth[12..15].copy_from_slice(&[0x86, 0xdd, 0x60]);
            let mut raw = awdl_core::encapsulate_ethernet(&eth, sn, sn).unwrap();
            raw[0] = 0x88; // QoS Data
            raw.splice(24..24, [0x00, 0x00]); // QoS control (TID 0)
            raw
        };
        engine.handle_rx(RxFrame {
            payload: make_qos(11), tsf_us: 3000, host_us: 0, rssi_dbm: -40, channel: 149, rx_rate: Some(53),
        }, now).unwrap();
        assert_eq!(engine.stats.data_rx, 0, "SN=11 must wait for missing SN=10");
        engine.handle_rx(RxFrame {
            payload: make_qos(10), tsf_us: 3100, host_us: 0, rssi_dbm: -40, channel: 149, rx_rate: Some(53),
        }, now).unwrap();
        assert_eq!(engine.stats.data_rx, 2, "SN=10 releases both SN=10 and SN=11");

        // Only the sender of the aggregated data can close our RX reorder session.
        engine.handle_rx(RxFrame {
            payload: make_qos(13), tsf_us: 3200, host_us: 0, rssi_dbm: -40, channel: 149, rx_rate: Some(53),
        }, now).unwrap();
        assert_eq!(engine.stats.data_rx, 2);
        for initiator in [false, true] {
            let mut delba = vec![0xd0, 0, 0, 0];
            delba.extend(LOCAL);
            delba.extend(PEER);
            delba.extend(awdl_core::AWDL_BSSID);
            delba.extend([0, 0, 3, 2]);
            delba.extend((u16::from(initiator) << 11).to_le_bytes());
            delba.extend(0u16.to_le_bytes());
            engine.handle_rx(RxFrame {
                payload: delba, tsf_us: 3300, host_us: 0, rssi_dbm: -40, channel: 149, rx_rate: None,
            }, now).unwrap();
            assert_eq!(calls.try_recv().ok(), initiator.then_some(BaCall::Stop(PEER, 0)));
            assert_eq!(engine.reorder.active_sessions(), usize::from(!initiator));
            assert_eq!(engine.stats.data_rx, 2 + u64::from(initiator));
        }

        // 4) Non-BE TID (tid=1) ADDBA Request is declined so secondary streams use normal HW ACK.
        let mut addba_tid1 = Vec::new();
        addba_tid1.extend([0xd0, 0x00, 0x00, 0x00]);
        addba_tid1.extend(LOCAL);
        addba_tid1.extend(PEER);
        addba_tid1.extend(awdl_core::AWDL_BSSID);
        addba_tid1.extend(0u16.to_le_bytes());
        let params_tid1: u16 = 0x0001 | (1 << 1) | (1 << 2) | (64 << 6); // tid=1
        addba_tid1.extend([3, 0, 8]);
        addba_tid1.extend(params_tid1.to_le_bytes());
        addba_tid1.extend(0u16.to_le_bytes());
        addba_tid1.extend(0u16.to_le_bytes());
        engine.handle_rx(RxFrame {
            payload: addba_tid1, tsf_us: 4000, host_us: 0, rssi_dbm: -40, channel: 149, rx_rate: None,
        }, now).unwrap();
        assert_eq!(engine.stats.addba_accepted, 1);
        assert_eq!(engine.stats.addba_declined, 1);
    }
}
