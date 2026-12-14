//! AirDrop HTTP 엔드포인트: `POST /Discover`, `POST /Ask`, `POST /Upload`.

use std::collections::VecDeque;
use std::io::{self, Write};
use std::net::IpAddr;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use flate2::write::GzDecoder;
use flate2::{Decompress, FlushDecompress, Status};
use plist::stream::Event;
use plist::{Dictionary, Value};
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::sync::{Notify, mpsc, oneshot};

use crate::cpio::{self, CpioExtractor, DeclaredEntry, ExtractError, ExtractLimits, ExtractSummary};
use crate::http::{HttpConn, Request};

const MAX_PLIST_BODY: usize = 4 * 1024 * 1024;
/// `/Ask` plist의 최대 컨테이너 중첩 깊이와 이벤트(요소) 수. `plist::Value` 빌더가
/// 재귀적이므로 스트리밍 이벤트로 먼저 검사한 뒤에만 트리를 만든다.
const MAX_PLIST_DEPTH: usize = 16;
const MAX_PLIST_ELEMENTS: usize = 10_000;
/// plist를 `Value`로 전개했을 때의 총 바이트 상한. binary plist는 같은 객체를 여러 번 참조할 수
/// 있어 작은 본문이 거대한 트리로 불어날 수 있으므로, 트리를 만들기 전에 이벤트 단위로 합산한다.
pub(crate) const MAX_PLIST_DECODED_BYTES: usize = 16 * 1024 * 1024;
/// 이벤트(노드) 하나당 가산하는 고정 오버헤드 바이트.
const PLIST_EVENT_OVERHEAD: usize = 32;
/// 동시에 보류 가능한 Upload 권한 수.
const MAX_PENDING_GRANTS: usize = 16;
// One slot follows each admitted Ask through its decision or single-use Upload grant.
const EVENT_CAPACITY: usize = 32;
/// `/Ask` `Items`(URL·텍스트)에서 받아들이는 최대 항목 수와 항목당 최대 바이트.
const MAX_ASK_ITEMS: usize = 64;
const MAX_ASK_ITEM_LEN: usize = 64 * 1024;
const OCTET: &str = "application/octet-stream";
const RESPONSE_WRITE_TIMEOUT: Duration = Duration::from_secs(15);

#[derive(Debug, Clone)]
pub struct ReceiverConfig {
    pub computer_name: String,
    pub model_name: String,
    pub download_dir: PathBuf,
    /// UI 응답 대기 시간. iPhone 쪽 Ask 타임아웃보다 짧게 두어 먼저 자동 거절한다.
    pub ask_timeout: Duration,
    /// Ask 승인 후 Upload가 시작되어야 하는 유효 시간.
    pub upload_grant_ttl: Duration,
    /// TCP 수립 후 TLS 핸드셰이크 완료까지 허용하는 시간.
    pub tls_handshake_timeout: Duration,
    /// 요청 헤더 하나를 끝까지 받는 데 허용하는 시간 (slowloris 방어). keep-alive 연결이 다음
    /// 요청을 보내지 않고 이 시간 동안 유휴 상태여도 연결을 닫는다.
    pub header_read_timeout: Duration,
    /// `/Discover`·`/Ask`·404 요청 본문 전체를 받는 데 허용하는 시간. 초과 시 408로 닫는다.
    pub body_read_timeout: Duration,
    /// `/Upload` 본문 조각 사이에 허용하는 최대 유휴 시간. 초과 시 업로드를 롤백하고 닫는다.
    pub upload_idle_timeout: Duration,
    pub limits: ExtractLimits,
    pub disk_space: cpio::DiskSpaceFn,
}

impl ReceiverConfig {
    pub fn new(computer_name: impl Into<String>, download_dir: impl Into<PathBuf>) -> Self {
        Self {
            computer_name: computer_name.into(),
            model_name: "Mac".into(),
            download_dir: download_dir.into(),
            ask_timeout: Duration::from_secs(50),
            upload_grant_ttl: Duration::from_secs(90),
            tls_handshake_timeout: Duration::from_secs(25),
            header_read_timeout: Duration::from_secs(15),
            body_read_timeout: Duration::from_secs(15),
            upload_idle_timeout: Duration::from_secs(30),
            limits: ExtractLimits::default(),
            disk_space: |p| fs2::available_space(p),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AskDecision {
    Accept,
    Decline,
}

#[derive(Debug, Clone, Default)]
pub struct AskFile {
    pub name: String,
    pub file_type: Option<String>,
    pub is_directory: bool,
}

/// UI에 표시할 Ask 요청 정보.
#[derive(Debug, Clone, Default)]
pub struct AskInfo {
    pub sender_computer_name: Option<String>,
    pub sender_model_name: Option<String>,
    pub sender_id: Option<String>,
    pub bundle_id: Option<String>,
    pub files: Vec<AskFile>,
    /// `/Ask`의 `Items` 배열에서 추출한 URL·일반 텍스트 (파일 없이 링크/텍스트만 공유하는 경우).
    pub items: Vec<String>,
    /// `/Ask`에서 전체 크기가 전달된 경우의 예상 바이트 수.
    pub total_bytes: Option<u64>,
}

/// UI 응답을 기다리는 Ask. [`PendingAsk::respond`]로 결정을 전달한다.
#[derive(Debug)]
pub struct PendingAsk {
    pub info: AskInfo,
    deadline: tokio::time::Instant,
    cancel_gen: Arc<AtomicU64>,
    reply: oneshot::Sender<AskReply>,
}

#[derive(Debug)]
enum AskReply {
    Decision(AskDecision, u64),
    Busy,
}

impl PendingAsk {
    /// 서버가 이 요청의 UI 응답을 기다리는 마감 시각.
    pub fn deadline(&self) -> tokio::time::Instant {
        self.deadline
    }

    /// 더 이상 응답할 수 없는 요청인지: 서버가 대기를 끝냈거나 마감이 지났다 (R3-ENG-17).
    pub fn is_closed(&self) -> bool {
        self.reply.is_closed() || tokio::time::Instant::now() >= self.deadline
    }

    /// Reject before approval when the application cannot record another decision.
    pub fn reject_busy(self) {
        let _ = self.reply.send(AskReply::Busy);
    }

    /// Wait until the HTTP handler stops waiting for this answer.
    pub async fn closed(&mut self) {
        self.reply.closed().await;
    }

    /// 이미 타임아웃된 경우 `false`.
    pub fn respond(self, decision: AskDecision) -> bool {
        let generation = self.cancel_gen.load(Ordering::Acquire);
        tokio::time::Instant::now() < self.deadline && self.reply.send(AskReply::Decision(decision, generation)).is_ok()
    }
}

#[derive(Debug)]
pub enum ReceiverEvent {
    AskTimedOut(AskInfo),
    /// HTTP 본문 수신 바이트, 송신 측이 알린 전체 본문 바이트, 이동 평균 속도(KiB/s).
    UploadProgress { received_bytes: u64, total_bytes: Option<u64>, kbps: f64 },
    UploadCompleted(ExtractSummary, Duration),
    UploadFailed(String),
    /// 승인된 `/Ask`에 담겨 있던 URL·텍스트 항목 (`Items`). 파일이 없으면 Upload는 이어지지 않는다.
    ItemsAccepted(Vec<String>),
}

pub struct AirDropReceiver {
    config: ReceiverConfig,
    ask_tx: mpsc::Sender<PendingAsk>,
    events: mpsc::Sender<ReceiverEvent>,
    grants: Mutex<Vec<UploadGrant>>,
    next_session: AtomicU64,
    cancel_upload: Arc<Notify>,
    cancel_gen: Arc<AtomicU64>,
}

/// Upload 권한의 범위. TLS 클라이언트 인증서가 있으면 인증서 지문(+IP)으로 묶고,
/// 인증서 없는 TLS 연결은 해당 연결(세션)에만 한정한다.
#[derive(Debug, Clone, PartialEq, Eq)]
enum GrantScope {
    PeerCert { ip: Option<IpAddr>, cert_sha256: [u8; 32] },
    Peer(IpAddr),
    Session(u64),
}

/// 승인된 Ask 1건 = Upload 1회 권한. `/Ask`에서 선언된 경로·수량과 `TransferID`를 묶는다.
struct UploadGrant {
    outcome: mpsc::OwnedPermit<ReceiverEvent>,
    scope: GrantScope,
    transfer_id: Option<String>,
    expiry: Instant,
    declared: Vec<DeclaredEntry>,
}

// Session grants cannot be used on a later connection. Release their slots on EOF, error or task abort.
struct SessionGrants<'a> {
    receiver: &'a AirDropReceiver,
    scope: &'a GrantScope,
}

impl Drop for SessionGrants<'_> {
    fn drop(&mut self) {
        if matches!(self.scope, GrantScope::Session(_)) {
            self.receiver.grants.lock().unwrap().retain(|grant| &grant.scope != self.scope);
        }
    }
}

struct Response {
    status: u16,
    body: Vec<u8>,
    close: bool,
}

impl Response {
    fn empty(status: u16) -> Self {
        Self { status, body: Vec::new(), close: false }
    }

    fn closing(status: u16) -> Self {
        Self { status, body: Vec::new(), close: true }
    }
}

impl AirDropReceiver {
    pub fn new(
        config: ReceiverConfig,
    ) -> (Arc<Self>, mpsc::Receiver<PendingAsk>, mpsc::Receiver<ReceiverEvent>) {
        let (ask_tx, ask_rx) = mpsc::channel(4);
        let (events, events_rx) = mpsc::channel(EVENT_CAPACITY);
        let this = Arc::new(Self {
            config,
            ask_tx,
            events,
            grants: Mutex::new(Vec::new()),
            next_session: AtomicU64::new(1),
            cancel_upload: Arc::new(Notify::new()),
            cancel_gen: Arc::new(AtomicU64::new(0)),
        });
        (this, ask_rx, events_rx)
    }

    /// 현재 진행 중인 `/Upload` 수신과 대기 중인 업로드 권한을 즉시 취소하고 연결을 닫는다.
    pub fn cancel_upload(&self) {
        // 권한 등록·소비 및 취소 알림을 직렬화해 새 세대의 업로드에 이전 알림이 닿지 않게 한다.
        let mut grants = self.grants.lock().unwrap_or_else(|e| e.into_inner());
        self.cancel_gen.fetch_add(1, Ordering::AcqRel);
        grants.clear();
        self.cancel_upload.notify_waiters();
    }

    pub fn config(&self) -> &ReceiverConfig {
        &self.config
    }

    /// TLS 핸드셰이크 후 HTTP 연결을 처리한다. Upload 권한은 이 연결에 한정된다.
    pub async fn serve_tls<S>(self: &Arc<Self>, acceptor: &tokio_rustls::TlsAcceptor, stream: S) -> crate::Result<()>
    where
        S: AsyncRead + AsyncWrite + Unpin,
    {
        self.serve_tls_from(acceptor, stream, None).await
    }

    /// [`Self::serve_tls`]와 같되, `peer`가 주어지면 클라이언트 TLS 인증서 지문(+피어 IP) 단위로
    /// Upload 권한을 묶는다. 핸드셰이크는 `tls_handshake_timeout` 안에 끝나야 한다.
    pub async fn serve_tls_from<S>(
        self: &Arc<Self>,
        acceptor: &tokio_rustls::TlsAcceptor,
        stream: S,
        peer: Option<IpAddr>,
    ) -> crate::Result<()>
    where
        S: AsyncRead + AsyncWrite + Unpin,
    {
        let tls = tokio::time::timeout(self.config.tls_handshake_timeout, acceptor.accept(stream))
            .await
            .map_err(|_| io::Error::new(io::ErrorKind::TimedOut, "TLS handshake timed out"))??;
        let peer_cert = crate::tls::peer_cert_sha256(tls.get_ref().1);
        self.serve_connection_inner(tls, peer, peer_cert, true).await
    }

    /// 평문 HTTP/1.1 연결(이미 TLS가 벗겨진 스트림)을 keep-alive로 처리한다.
    /// Upload 권한은 이 연결에 한정된다.
    pub async fn serve_connection<S>(self: &Arc<Self>, stream: S) -> crate::Result<()>
    where
        S: AsyncRead + AsyncWrite + Unpin,
    {
        self.serve_connection_from(stream, None).await
    }

    /// [`Self::serve_connection`]과 같되, `peer`가 주어지면 Upload 권한을 피어 단위로 둔다.
    pub async fn serve_connection_from<S>(self: &Arc<Self>, stream: S, peer: Option<IpAddr>) -> crate::Result<()>
    where
        S: AsyncRead + AsyncWrite + Unpin,
    {
        self.serve_connection_inner(stream, peer, None, false).await
    }

    async fn serve_connection_inner<S>(
        self: &Arc<Self>,
        stream: S,
        peer: Option<IpAddr>,
        peer_cert: Option<[u8; 32]>,
        is_tls: bool,
    ) -> crate::Result<()>
    where
        S: AsyncRead + AsyncWrite + Unpin,
    {
        let scope = match (is_tls, peer_cert, peer) {
            (_, Some(cert_sha256), ip) => GrantScope::PeerCert { ip, cert_sha256 },
            (true, None, _) => GrantScope::Session(self.next_session.fetch_add(1, Ordering::Relaxed)),
            (false, None, Some(ip)) => GrantScope::Peer(ip),
            (false, None, None) => GrantScope::Session(self.next_session.fetch_add(1, Ordering::Relaxed)),
        };
        let _session_grants = SessionGrants { receiver: self, scope: &scope };
        let mut conn = HttpConn::new(stream);
        loop {
            // 헤더를 조금씩만 보내며 연결 슬롯을 붙잡는 피어(slowloris)와 유휴 keep-alive 연결은
            // `header_read_timeout` 뒤에 조용히 닫는다. `read_request`는 취소 안전하다.
            let req = match tokio::time::timeout(self.config.header_read_timeout, conn.read_request()).await {
                Ok(res) => match res? {
                    Some(req) => req,
                    None => break,
                },
                Err(_) => {
                    log::warn!(
                        "HTTP request header not received within {:?} (from {:?}) -> closing connection",
                        self.config.header_read_timeout,
                        peer
                    );
                    let _ = write_within(conn.shutdown()).await;
                    return Ok(());
                }
            };
            log::info!("AirDrop HTTP request: {} {} (from {:?})", req.method, req.path, peer);
            let resp = self.dispatch(&mut conn, &req, &scope).await?;
            let keep = req.keep_alive() && !resp.close;
            let ctype = (!resp.body.is_empty()).then_some(OCTET);
            write_within(conn.write_response(resp.status, ctype, &resp.body, keep)).await?;
            log::info!("AirDrop HTTP response written: {} {} -> {} (from {:?})", req.method, req.path, resp.status, peer);
            if !keep {
                let _ = write_within(conn.shutdown()).await;
                break;
            }
        }
        Ok(())
    }

    async fn dispatch<S: AsyncRead + AsyncWrite + Unpin>(
        &self,
        conn: &mut HttpConn<S>,
        req: &Request,
        scope: &GrantScope,
    ) -> crate::Result<Response> {
        if req.has_conflicting_framing() {
            return Ok(Response::closing(400));
        }
        if req.method == "POST" && req.path == "/Upload" {
            return self.upload(conn, req, scope).await;
        }
        if req.content_length().is_some_and(|len| len > MAX_PLIST_BODY as u64) {
            return Ok(Response::closing(413));
        }
        if req.expects_continue() {
            write_within(conn.write_continue()).await?;
        }
        match (req.method.as_str(), req.path.as_str()) {
            ("POST", "/Discover") => self.discover(conn, req).await,
            ("POST", "/Ask") => self.ask(conn, req, scope).await,
            _ => {
                let drained = self.read_body_within(&req.path, conn.body(req)?.drain(MAX_PLIST_BODY as u64)).await?;
                Ok(if drained.is_some() { Response::empty(404) } else { Response::closing(408) })
            }
        }
    }

    /// 본문 읽기에 `body_read_timeout`을 적용한다. 본문을 조금씩만 보내며 연결 슬롯을 붙잡는
    /// 피어를 끊기 위한 것으로, 시간 초과 시 `None`(호출자는 408로 연결을 닫는다).
    async fn read_body_within<T>(
        &self,
        what: &str,
        read: impl std::future::Future<Output = io::Result<T>>,
    ) -> crate::Result<Option<T>> {
        match tokio::time::timeout(self.config.body_read_timeout, read).await {
            Ok(res) => Ok(Some(res?)),
            Err(_) => {
                log::warn!(
                    "{what} body not received within {:?} -> 408, closing connection",
                    self.config.body_read_timeout
                );
                Ok(None)
            }
        }
    }

    fn receiver_dict(&self) -> Dictionary {
        let mut d = Dictionary::new();
        d.insert("ReceiverComputerName".into(), Value::String(self.config.computer_name.clone()));
        d.insert("ReceiverModelName".into(), Value::String(self.config.model_name.clone()));
        d
    }

    async fn discover<S: AsyncRead + AsyncWrite + Unpin>(
        &self,
        conn: &mut HttpConn<S>,
        req: &Request,
    ) -> crate::Result<Response> {
        // "모든 사람" 모드: SenderRecordData를 검증하지 않으므로 본문은 파싱하지 않고 버린다
        if self.read_body_within("/Discover", conn.body(req)?.drain(MAX_PLIST_BODY as u64)).await?.is_none() {
            return Ok(Response::closing(408));
        }
        let mut d = self.receiver_dict();
        d.insert("ReceiverMediaCapabilities".into(), Value::Data(br#"{"Version":1}"#.to_vec()));
        Ok(Response { status: 200, body: to_binary_plist(d)?, close: false })
    }

    async fn ask<S: AsyncRead + AsyncWrite + Unpin>(
        &self,
        conn: &mut HttpConn<S>,
        req: &Request,
        scope: &GrantScope,
    ) -> crate::Result<Response> {
        let Some(body) = self.read_body_within("/Ask", conn.body(req)?.read_all(MAX_PLIST_BODY)).await? else {
            return Ok(Response::closing(408));
        };
        // Expired grants also hold event slots. Reclaim them before testing capacity.
        let now = Instant::now();
        self.grants.lock().unwrap().retain(|g| g.expiry > now);
        let Ok(outcome) = self.events.clone().try_reserve_owned() else {
            return Ok(Response::empty(503));
        };
        let Some(Value::Dictionary(dict)) = parse_plist_limited(&body) else {
            return Ok(Response::empty(400));
        };
        let info = parse_ask(&dict);
        let Ok(transfer_id) = parse_transfer_id(&dict) else {
            log::warn!("Ask has malformed TransferID -> 400");
            return Ok(Response::empty(400));
        };
        // URL·텍스트 공유(`Items`만 있고 `Files`가 빈 Ask)는 Upload 없이 승인/거절만 거친다.
        let declared = if info.files.is_empty() && !info.items.is_empty() {
            None
        } else {
            let Some(declared) = declared_entries(&info, self.config.limits.max_name_len) else {
                log::warn!("Ask has no valid filenames -> 400");
                return Ok(Response::empty(400));
            };
            Some(declared)
        };
        let (reply, decision) = oneshot::channel();
        let deadline = tokio::time::Instant::now() + self.config.ask_timeout;
        let pending = PendingAsk { info: info.clone(), deadline, cancel_gen: self.cancel_gen.clone(), reply };
        let decision = async {
            self.ask_tx.send(pending).await.ok()?;
            decision.await.ok()
        };
        let decision = tokio::select! {
            res = tokio::time::timeout_at(deadline, decision) => match res {
                Ok(Some(d)) => d,
                Ok(None) if tokio::time::Instant::now() < deadline => return Ok(Response::empty(403)),
                Ok(None) | Err(_) => {
                    log::info!("Ask timed out -> auto decline");
                    outcome.send(ReceiverEvent::AskTimedOut(info));
                    return Ok(Response::empty(403));
                }
            },
            res = conn.wait_peer_closed() => {
                let status = match res {
                    Ok(()) => {
                        log::info!("Ask cancelled: sender disconnected before decision");
                        403
                    }
                    Err(e) => {
                        log::warn!("Ask aborted: {e}");
                        400
                    }
                };
                outcome.send(ReceiverEvent::AskTimedOut(info));
                return Ok(Response::closing(status));
            }
        };
        match decision {
            AskReply::Decision(AskDecision::Accept, generation) => {
                // `Items`는 순수 URL·텍스트 공유(`Files` 없음)일 때만 전달한다. 파일과 섞여 온
                // `Items`는 파일 전용 Ask 프롬프트 뒤에 숨은 URL일 수 있으므로 버린다.
                if let Some(declared) = declared {
                    let grant = UploadGrant {
                        outcome,
                        scope: scope.clone(),
                        transfer_id,
                        expiry: Instant::now() + self.config.upload_grant_ttl,
                        declared,
                    };
                    if let Err(status) = self.add_grant(generation, grant) {
                        return Ok(Response::empty(status));
                    }
                    if !info.items.is_empty() {
                        log::warn!("Ask mixes Files with {} URL/text item(s) -> items ignored", info.items.len());
                    }
                } else {
                    log::info!("Ask accepted with {} URL/text item(s)", info.items.len());
                    outcome.send(ReceiverEvent::ItemsAccepted(info.items));
                }
                Ok(Response { status: 200, body: to_binary_plist(self.receiver_dict())?, close: false })
            }
            AskReply::Decision(AskDecision::Decline, _) => Ok(Response::empty(403)),
            AskReply::Busy => Ok(Response::empty(503)),
        }
    }

    fn add_grant(&self, generation: u64, grant: UploadGrant) -> Result<(), u16> {
        let mut grants = self.grants.lock().unwrap();
        if self.cancel_gen.load(Ordering::Acquire) != generation {
            return Err(403);
        }
        let now = Instant::now();
        grants.retain(|g| g.expiry > now);
        if grants.len() >= MAX_PENDING_GRANTS {
            return Err(503);
        }
        grants.push(grant);
        Ok(())
    }

    /// `scope`와 `transfer_id`가 일치하는 가장 오래된 유효 권한 하나를 소비한다.
    /// 함께 반환하는 값은 소비 시점의 취소 세대(`cancel_gen`)로, 이후 값이 달라지면 취소된 것이다.
    fn take_upload_grant(&self, scope: &GrantScope, transfer_id: Option<&str>) -> Option<(UploadGrant, u64)> {
        let mut grants = self.grants.lock().unwrap();
        let now = Instant::now();
        grants.retain(|g| g.expiry > now);
        let idx = grants.iter().position(|g| &g.scope == scope && g.transfer_id.as_deref() == transfer_id)?;
        Some((grants.remove(idx), self.cancel_gen.load(Ordering::Acquire)))
    }

    async fn upload<S: AsyncRead + AsyncWrite + Unpin>(
        &self,
        conn: &mut HttpConn<S>,
        req: &Request,
        scope: &GrantScope,
    ) -> crate::Result<Response> {
        let mut transfer_ids = req.headers.iter().filter(|(key, _)| key.eq_ignore_ascii_case("TransferID"));
        let req_tid = match transfer_ids.next() {
            None => None,
            Some((_, value)) => match transfer_id_value(value) {
                Some(id) if transfer_ids.next().is_none() => Some(id),
                _ => return Ok(Response::closing(400)),
            },
        };
        let Some((grant, start_cancel_gen)) = self.take_upload_grant(scope, req_tid) else {
            log::warn!("Upload attempted without matching approved Ask -> 403");
            return Ok(Response::closing(403));
        };
        let outcome = grant.outcome;
        let limits = self.config.limits.clone();
        if req.content_length().is_some_and(|len| len > limits.max_total_bytes) {
            return Ok(Self::upload_failed(outcome, ExtractError::TooLarge { limit: limits.max_total_bytes }));
        }
        log::info!(
            "Upload started: content-type={:?}, content-length={:?}, chunked={}",
            req.header("Content-Type"),
            req.content_length(),
            req.is_chunked()
        );
        let mut extractor =
            match CpioExtractor::with_disk_space_fn(&self.config.download_dir, limits.clone(), self.config.disk_space) {
                Ok(x) => x,
                Err(e) => return Ok(Self::upload_failed(outcome, e)),
            };
        if req.expects_continue() && let Err(e) = write_within(conn.write_continue()).await {
            outcome.send(ReceiverEvent::UploadFailed(e.to_string()));
            return Err(e.into());
        }
        extractor.restrict_declared_entries(grant.declared);
        // chunked 송신기는 압축 본문 길이를 TotalBytes로 알린다. Ask와 cpio에는 원본 파일 크기가 담긴다.
        let total_bytes = req.content_length().or_else(|| {
            let mut hints = req.headers.iter().filter(|(name, _)| name.eq_ignore_ascii_case("TotalBytes"));
            let (_, value) = hints.next()?;
            if hints.next().is_some() || !value.bytes().all(|b| b.is_ascii_digit()) {
                return None;
            }
            value.parse::<u64>().ok().filter(|size| (1..=limits.max_total_bytes).contains(size))
        });
        let is_dvzip = req.header("Content-Type").is_some_and(|ct| {
            ct.split(';')
                .next()
                .is_some_and(|essence| essence.trim().eq_ignore_ascii_case("application/x-dvzip"))
        });
        // TRAILER 후 유휴 커밋은 길이를 미리 알 수 없는 순수 chunked application/x-dvzip 전송에만 허용한다.
        let allow_trailer_idle = req.is_chunked() && req.content_length().is_none() && is_dvzip;
        let complete_dvzip_bytes = Arc::new(AtomicU64::new(0));
        let sink = if is_dvzip {
            UploadSink::DvZip(DvZipDecoder::new(extractor, complete_dvzip_bytes.clone()))
        } else {
            UploadSink::Pending(Some(extractor), Vec::new())
        };
        // 해제·cpio 추출·동기 파일 쓰기는 blocking 풀에서 수행해 async 워커를 막지 않는다.
        // 커밋 신호 없이 송신 측이 사라지면(본문 중단·취소) 워커가 sink를 버려 스테이징을 정리한다.
        let (chunk_tx, chunk_rx) = mpsc::channel(64);
        let (commit_tx, commit_rx) = oneshot::channel::<()>();
        let worker = tokio::task::spawn_blocking(move || run_upload_sink(sink, chunk_rx, commit_rx));
        let mut body = match conn.body(req) {
            Ok(body) => body,
            Err(e) => {
                outcome.send(ReceiverEvent::UploadFailed(e.to_string()));
                return Err(e.into());
            }
        };
        let mut received = 0u64;
        let mut next_log_mb = 1u64;
        let started = tokio::time::Instant::now();
        let mut last_progress = started;
        // 6초 이동 창으로 속도를 평균내 AWDL 채널 공백으로 인한 흔들림을 줄인다.
        const SPEED_WINDOW: Duration = Duration::from_secs(6);
        let mut samples: VecDeque<(tokio::time::Instant, u64)> = VecDeque::from([(started, 0u64)]);
        let mut closed_on_trailer_idle = false;
        let mut check_trailer_idle = allow_trailer_idle;
        let mut idle_deadline = started + self.config.upload_idle_timeout;
        loop {
            let cancel_fut = self.cancel_upload.notified();
            tokio::pin!(cancel_fut);
            cancel_fut.as_mut().enable();
            if self.cancel_gen.load(Ordering::Acquire) != start_cancel_gen {
                drop((chunk_tx, commit_tx));
                let _ = worker.await;
                outcome.send(ReceiverEvent::UploadFailed("Upload cancelled".into()));
                return Ok(Response::closing(403));
            }
            let chunk = tokio::select! {
                biased;
                _ = &mut cancel_fut => {
                    drop((chunk_tx, commit_tx));
                    let _ = worker.await;
                    outcome.send(ReceiverEvent::UploadFailed("Upload cancelled".into()));
                    return Ok(Response::closing(403));
                }
                _ = chunk_tx.closed() => break,
                res = tokio::time::timeout_at(idle_deadline, body.next_shared_chunk()) => match res {
                    Err(_) => {
                        // 본문 도중 멈춘 업로드: 커밋 없이 워커를 끝내 스테이징을 롤백하고 연결 슬롯을 반납한다.
                        drop((chunk_tx, commit_tx));
                        let _ = worker.await;
                        let idle = self.config.upload_idle_timeout;
                        return Ok(Self::upload_failed(outcome, ExtractError::Io(io::Error::new(
                            io::ErrorKind::TimedOut,
                            format!("upload stalled: no body data for {idle:?}"),
                        ))));
                    }
                    Ok(Ok(Some(c))) => c,
                    Ok(Ok(None)) => break,
                    Ok(Err(e)) => {
                        drop((chunk_tx, commit_tx));
                        let _ = worker.await;
                        let msg = format!("connection lost during upload: {e}");
                        log::warn!("Upload aborted: {msg}");
                        outcome.send(ReceiverEvent::UploadFailed(msg));
                        return Err(e.into());
                    }
                },
                _ = async {
                    // cpio TRAILER!!! 수신 완료 후에도 HTTP chunked 종료(0\r\n\r\n)가 오지 않고
                    // 유휴 상태가 1.5초 이어지면(일부 iOS x-dvzip 다중 파일 전송) 즉시 커밋·200 OK 응답한다.
                    while complete_dvzip_bytes.load(Ordering::Acquire) != received {
                        tokio::time::sleep(Duration::from_millis(100)).await;
                    }
                    tokio::time::sleep(Duration::from_millis(1500)).await;
                }, if check_trailer_idle && received > 0 => {
                    if !body.at_chunk_boundary() {
                        check_trailer_idle = false;
                        continue;
                    }
                    log::info!("Upload trailer already received and HTTP stream idle 1.5s -> committing");
                    closed_on_trailer_idle = true;
                    break;
                }
            };
            received += chunk.len() as u64;
            if received >= next_log_mb * 1024 * 1024 {
                let secs = started.elapsed().as_secs_f64().max(0.001);
                let kbps = (received as f64 / 1024.0) / secs;
                log::info!("Upload progress: {:.2} MB ({:.0} KB/s)", received as f64 / (1024.0 * 1024.0), kbps);
                next_log_mb = (received / (1024 * 1024)) + 1;
            }
            if received > limits.max_total_bytes {
                drop((chunk_tx, commit_tx));
                let _ = worker.await;
                return Ok(Self::upload_failed(outcome, ExtractError::TooLarge { limit: limits.max_total_bytes }));
            }
            let send_cancel = self.cancel_upload.notified();
            tokio::pin!(send_cancel);
            send_cancel.as_mut().enable();
            if self.cancel_gen.load(Ordering::Acquire) != start_cancel_gen {
                drop((chunk_tx, commit_tx));
                let _ = worker.await;
                outcome.send(ReceiverEvent::UploadFailed("Upload cancelled".into()));
                return Ok(Response::closing(403));
            }
            let send_res = tokio::select! {
                biased;
                _ = &mut send_cancel => {
                    drop((chunk_tx, commit_tx));
                    let _ = worker.await;
                    outcome.send(ReceiverEvent::UploadFailed("Upload cancelled".into()));
                    return Ok(Response::closing(403));
                }
                res = chunk_tx.send(chunk) => res,
            };
            if send_res.is_err() {
                // 워커가 오류로 먼저 종료됨. 실제 오류는 join 결과로 받는다.
                break;
            }
            let now = tokio::time::Instant::now();
            check_trailer_idle = allow_trailer_idle;
            idle_deadline = now + self.config.upload_idle_timeout;
            if now.duration_since(last_progress) >= Duration::from_millis(200) {
                samples.push_back((now, received));
                while samples.len() > 2 && now.duration_since(samples[1].0) >= SPEED_WINDOW {
                    samples.pop_front();
                }
                let (oldest_t, oldest_b) = samples.front().copied().unwrap_or((started, 0));
                let span = now.duration_since(oldest_t).as_secs_f64().max(0.001);
                let kbps = (received.saturating_sub(oldest_b) as f64) / 1024.0 / span;
                // Keep at least half the queue available for decisions and transfer outcomes.
                if let Ok(slot) = self.events.try_reserve()
                    && self.events.capacity() >= EVENT_CAPACITY / 2
                {
                    slot.send(ReceiverEvent::UploadProgress { received_bytes: received, total_bytes, kbps });
                }
                last_progress = now;
            }
        }
        {
            // cancel_upload()와 같은 락 안에서 취소 세대를 최종 확인한 뒤 커밋 신호를 보낸다 (R4-ENG-A8).
            let _guard = self.grants.lock().unwrap_or_else(|e| e.into_inner());
            if self.cancel_gen.load(Ordering::Acquire) != start_cancel_gen {
                drop((chunk_tx, commit_tx));
                drop(_guard);
                let _ = worker.await;
                outcome.send(ReceiverEvent::UploadFailed("Upload cancelled".into()));
                return Ok(Response::closing(403));
            }
            let _ = commit_tx.send(());
        }
        drop(chunk_tx);
        let result = worker
            .await
            .unwrap_or_else(|e| Err(ExtractError::Io(io::Error::other(format!("upload worker failed: {e}")))));
        match result {
            Ok(summary) => {
                log::info!("Upload complete: {} files, {} bytes", summary.files.len(), summary.total_bytes);
                outcome.send(ReceiverEvent::UploadCompleted(summary, started.elapsed()));
                Ok(if closed_on_trailer_idle { Response::closing(200) } else { Response::empty(200) })
            }
            Err(e) => Ok(Self::upload_failed(outcome, e)),
        }
    }

    fn upload_failed(outcome: mpsc::OwnedPermit<ReceiverEvent>, e: ExtractError) -> Response {
        log::warn!("Upload failed: {e}");
        let status = match &e {
            e if e.is_policy_violation() => 400,
            ExtractError::BadHeader | ExtractError::Truncated | ExtractError::TrailingData { .. } => 400,
            ExtractError::TooLarge { .. } | ExtractError::TooManyEntries { .. } => 413,
            ExtractError::InsufficientDisk { .. } => 507,
            ExtractError::Io(err) if err.kind() == io::ErrorKind::TimedOut => 408,
            _ => 500,
        };
        outcome.send(ReceiverEvent::UploadFailed(e.to_string()));
        // 본문을 끝까지 읽지 않았으므로 연결을 닫는다
        Response::closing(status)
    }
}

async fn write_within(write: impl std::future::Future<Output = io::Result<()>>) -> io::Result<()> {
    tokio::time::timeout(RESPONSE_WRITE_TIMEOUT, write)
        .await
        .map_err(|_| io::Error::new(io::ErrorKind::TimedOut, "HTTP response write timed out"))?
}

/// gzip / dvzip / raw 여부를 판별해 cpio 추출기로 전달한다.
enum UploadSink {
    Pending(Option<CpioExtractor>, Vec<u8>),
    Gzip(GzDecoder<CpioExtractor>),
    DvZip(DvZipDecoder),
    Raw(CpioExtractor),
}

/// Apple `application/x-dvzip` 프레임 디코더.
/// 각 블록은 4바이트 빅엔디안 길이(`len`) 뒤에 `len`바이트의 zlib(또는 비압축) 블록이 온다.
struct DvZipDecoder {
    inner: CpioExtractor,
    trailer_seen: Arc<AtomicBool>,
    complete_bytes: Arc<AtomicU64>,
    received: u64,
    prefix: [u8; 6],
    prefix_len: usize,
    remaining: usize,
    compressed: bool,
    zlib: Decompress,
    output: Vec<u8>,
}

const MAX_DVZIP_BLOCK: usize = 16 * 1024 * 1024;

impl DvZipDecoder {
    fn new(mut inner: CpioExtractor, complete_bytes: Arc<AtomicU64>) -> Self {
        let trailer_seen = Arc::new(AtomicBool::new(false));
        inner.set_trailer_seen(trailer_seen.clone());
        Self {
            inner,
            trailer_seen,
            complete_bytes,
            received: 0,
            prefix: [0; 6],
            prefix_len: 0,
            remaining: 0,
            compressed: false,
            zlib: Decompress::new(true),
            output: vec![0; 64 * 1024],
        }
    }

    fn is_zlib_header([cmf, flg]: [u8; 2]) -> bool {
        (cmf & 0x0f) == 8 && (cmf >> 4) <= 7 && u16::from_be_bytes([cmf, flg]).is_multiple_of(31)
    }

    fn read_prefix(&mut self, data: &mut &[u8], needed: usize) -> bool {
        let take = needed.saturating_sub(self.prefix_len).min(data.len());
        self.prefix[self.prefix_len..self.prefix_len + take].copy_from_slice(&data[..take]);
        self.prefix_len += take;
        *data = &data[take..];
        self.prefix_len >= needed
    }

    fn write(&mut self, mut data: &[u8]) -> io::Result<()> {
        self.received += data.len() as u64;
        while !data.is_empty() {
            if self.remaining > 0 {
                let take = data.len().min(self.remaining);
                self.write_payload(&data[..take])?;
                data = &data[take..];
                continue;
            }
            if !self.read_prefix(&mut data, 4) {
                break;
            }
            let raw_hdr = u32::from_be_bytes(self.prefix[..4].try_into().unwrap());
            let uncompressed = (raw_hdr & 0x8000_0000) != 0;
            let block_len = (raw_hdr & 0x7FFF_FFFF) as usize;
            if block_len > MAX_DVZIP_BLOCK {
                log::warn!("DVZip invalid block header: raw=0x{raw_hdr:08X} (len={block_len})");
                return Err(io::Error::new(io::ErrorKind::InvalidData, ExtractError::BadHeader));
            }
            let sniff_len = if uncompressed { 0 } else { block_len.min(2) };
            if !self.read_prefix(&mut data, 4 + sniff_len) {
                break;
            }
            let sniff = [self.prefix[4], self.prefix[5]];
            self.prefix_len = 0;
            self.remaining = block_len;
            self.compressed = sniff_len == 2 && Self::is_zlib_header(sniff);
            if self.compressed {
                self.zlib.reset(true);
            }
            if sniff_len > 0 {
                self.write_payload(&sniff[..sniff_len])?;
            }
        }
        if self.prefix_len == 0 && self.remaining == 0 && self.trailer_seen.load(Ordering::Acquire) {
            self.complete_bytes.store(self.received, Ordering::Release);
        }
        Ok(())
    }

    fn write_payload(&mut self, mut data: &[u8]) -> io::Result<()> {
        self.remaining -= data.len();
        if !self.compressed {
            return self.inner.write_all(data);
        }
        loop {
            let before_in = self.zlib.total_in();
            let before_out = self.zlib.total_out();
            let status = self.zlib.decompress(data, &mut self.output, FlushDecompress::None)
                .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, ExtractError::BadHeader))?;
            let consumed = (self.zlib.total_in() - before_in) as usize;
            let produced = (self.zlib.total_out() - before_out) as usize;
            self.inner.write_all(&self.output[..produced])?;
            data = &data[consumed..];
            if status == Status::StreamEnd {
                return if data.is_empty() && self.remaining == 0 {
                    Ok(())
                } else {
                    Err(io::Error::new(io::ErrorKind::InvalidData, ExtractError::BadHeader))
                };
            }
            if data.is_empty() && produced < self.output.len() && self.remaining > 0 {
                return Ok(());
            }
            if consumed == 0 && produced == 0 {
                return Err(io::Error::new(io::ErrorKind::InvalidData, ExtractError::Truncated));
            }
        }
    }

    fn finish(self) -> Result<ExtractSummary, ExtractError> {
        if self.prefix_len != 0 || self.remaining != 0 {
            return Err(ExtractError::Truncated);
        }
        self.inner.finish()
    }
}

impl UploadSink {
    fn write(&mut self, data: &[u8]) -> std::io::Result<()> {
        match self {
            UploadSink::Pending(ex, head) => {
                let take = (2 - head.len()).min(data.len());
                head.extend_from_slice(&data[..take]);
                if head.len() < 2 {
                    return Ok(());
                }
                let head = std::mem::take(head);
                let ex = ex.take().expect("추출기");
                *self = if head.starts_with(&[0x1f, 0x8b]) {
                    UploadSink::Gzip(GzDecoder::new(ex))
                } else {
                    UploadSink::Raw(ex)
                };
                self.write(&head)?;
                self.write(&data[take..])
            }
            UploadSink::Gzip(gz) => gz.write_all(data),
            UploadSink::DvZip(dv) => dv.write(data),
            UploadSink::Raw(ex) => ex.write_all(data),
        }
    }

    fn finish(self) -> Result<ExtractSummary, ExtractError> {
        match self {
            UploadSink::Pending(Some(mut ex), head) => {
                ex.write_all(&head).map_err(cpio::unwrap_io_error)?;
                ex.finish()
            }
            UploadSink::Pending(None, _) => unreachable!(),
            UploadSink::Gzip(gz) => gz.finish().map_err(cpio::unwrap_io_error)?.finish(),
            UploadSink::DvZip(dv) => dv.finish(),
            UploadSink::Raw(ex) => ex.finish(),
        }
    }
}

/// blocking 풀에서 실행되는 업로드 워커. 청크를 sink에 기록하고, 커밋 신호를 받은 경우에만
/// `finish()`로 스테이징을 커밋한다. 오류 시 즉시 반환하며 sink drop이 스테이징을 정리한다.
fn run_upload_sink(
    mut sink: UploadSink,
    mut chunks: mpsc::Receiver<bytes::Bytes>,
    commit: oneshot::Receiver<()>,
) -> Result<ExtractSummary, ExtractError> {
    while let Some(chunk) = chunks.blocking_recv() {
        // 취소·연결 종료 후에는 대기열에 남은 압축 데이터를 더 풀지 않는다.
        if chunks.is_closed() && commit.is_empty() {
            return Err(ExtractError::Truncated);
        }
        sink.write(&chunk).map_err(cpio::unwrap_io_error)?;
    }
    commit.blocking_recv().map_err(|_| ExtractError::Truncated)?;
    sink.finish()
}

fn to_binary_plist(d: Dictionary) -> crate::Result<Vec<u8>> {
    let mut out = Vec::new();
    plist::to_writer_binary(&mut out, &Value::Dictionary(d))?;
    Ok(out)
}

/// 중첩 깊이·요소 수를 스트리밍 이벤트로 먼저 검사하고, 통과한 경우에만 `Value`로 파싱한다.
pub(crate) fn parse_plist_limited(bytes: &[u8]) -> Option<Value> {
    parse_plist_with_limit(bytes, MAX_PLIST_DECODED_BYTES)
}

/// `plist` 크레이트가 객체 표·컬렉션 참조 배열을 할당하기 전에 binary plist 헤더·트레일러·객체 표를
/// 직접 검증해 비정상 크기 할당을 원천 차단한다 (R3-ENG-04).
fn prevalidate_bplist(body: &[u8], max_decoded: usize) -> bool {
    if !body.starts_with(b"bplist") {
        return true;
    }
    if body.len() < 40 || !body.starts_with(b"bplist00") {
        return false;
    }
    let trailer = &body[body.len() - 32..];
    let offset_int_size = usize::from(trailer[6]);
    let object_ref_size = usize::from(trailer[7]);
    if !(1..=8).contains(&offset_int_size) || !(1..=8).contains(&object_ref_size) {
        return false;
    }
    let num_objects = u64::from_be_bytes(trailer[8..16].try_into().unwrap());
    let top_object = u64::from_be_bytes(trailer[16..24].try_into().unwrap());
    let offset_table_offset = u64::from_be_bytes(trailer[24..32].try_into().unwrap());
    if num_objects == 0 || num_objects > MAX_PLIST_ELEMENTS as u64 || top_object >= num_objects {
        return false;
    }
    let body_end = (body.len() - 32) as u64;
    let Some(table_bytes) = num_objects.checked_mul(offset_int_size as u64) else {
        return false;
    };
    let Some(table_end) = offset_table_offset.checked_add(table_bytes) else {
        return false;
    };
    if offset_table_offset < 8 || table_end > body_end {
        return false;
    }
    let read_be = |slice: &[u8]| -> u64 {
        let mut v = 0u64;
        for &b in slice {
            v = (v << 8) | u64::from(b);
        }
        v
    };
    let mut prealloc = (num_objects as usize).saturating_mul(offset_int_size + PLIST_EVENT_OVERHEAD);
    if prealloc > max_decoded {
        return false;
    }
    let mut total_refs = 0usize;
    let table_start = offset_table_offset as usize;
    for idx in 0..(num_objects as usize) {
        let pos = table_start + idx * offset_int_size;
        let obj_off = read_be(&body[pos..pos + offset_int_size]);
        if obj_off < 8 || obj_off >= offset_table_offset {
            return false;
        }
        let obj_off = obj_off as usize;
        let marker = body[obj_off];
        let hi = marker >> 4;
        let lo = marker & 0x0f;
        if !matches!(hi, 0x4 | 0x5 | 0x6 | 0xA | 0xC | 0xD) {
            continue;
        }
        let (count, payload_start) = if lo < 0x0f {
            (u64::from(lo), obj_off + 1)
        } else {
            let Some(&int_marker) = body.get(obj_off + 1) else { return false };
            if (int_marker >> 4) != 0x1 {
                return false;
            }
            let int_len = 1usize.checked_shl(u32::from(int_marker & 0x0f)).unwrap_or(0);
            if int_len == 0 || int_len > 8 {
                return false;
            }
            let int_start = obj_off + 2;
            let Some(int_end) = int_start.checked_add(int_len) else { return false };
            if (int_end as u64) > offset_table_offset {
                return false;
            }
            (read_be(&body[int_start..int_end]), int_end)
        };
        match hi {
            0xA | 0xC | 0xD => {
                let Some(refs) = (if hi == 0xD { count.checked_mul(2) } else { Some(count) }) else {
                    return false;
                };
                if refs > MAX_PLIST_ELEMENTS as u64 {
                    return false;
                }
                let Some(raw_bytes) = refs.checked_mul(object_ref_size as u64) else {
                    return false;
                };
                if (payload_start as u64).checked_add(raw_bytes).is_none_or(|e| e > offset_table_offset) {
                    return false;
                }
                let refs = refs as usize;
                total_refs = total_refs.saturating_add(refs);
                if total_refs > MAX_PLIST_ELEMENTS {
                    return false;
                }
                prealloc = prealloc.saturating_add(refs.saturating_mul(std::mem::size_of::<usize>()));
                if prealloc > max_decoded {
                    return false;
                }
            }
            0x4..=0x6 => {
                let Some(raw_bytes) = (if hi == 0x6 { count.checked_mul(2) } else { Some(count) }) else {
                    return false;
                };
                if (payload_start as u64).checked_add(raw_bytes).is_none_or(|e| e > offset_table_offset) {
                    return false;
                }
                let raw_usize = usize::try_from(raw_bytes).unwrap_or(usize::MAX);
                prealloc = prealloc.saturating_add(raw_usize);
                if prealloc > max_decoded {
                    return false;
                }
            }
            _ => {}
        }
    }
    true
}

/// [`parse_plist_limited`]의 본체. `max_decoded`는 전개 후 총 바이트 상한
/// (문자열·데이터 길이 + 이벤트당 [`PLIST_EVENT_OVERHEAD`]).
fn parse_plist_with_limit(body: &[u8], max_decoded: usize) -> Option<Value> {
    if !prevalidate_bplist(body, max_decoded) {
        log::warn!("binary plist failed pre-allocation validation");
        return None;
    }
    let mut depth = 0usize;
    let mut decoded = 0usize;
    for (count, event) in plist::stream::Reader::new(io::Cursor::new(body)).enumerate() {
        if count >= MAX_PLIST_ELEMENTS {
            log::warn!("plist element count exceeds the limit");
            return None;
        }
        let ev = event.ok()?;
        let payload_len = match &ev {
            Event::String(s) => s.len(),
            Event::Data(d) => d.len(),
            _ => 0,
        };
        decoded = decoded.saturating_add(PLIST_EVENT_OVERHEAD).saturating_add(payload_len);
        if decoded > max_decoded {
            log::warn!("plist decoded byte size exceeds the limit ({max_decoded})");
            return None;
        }
        match ev {
            Event::StartArray(_) | Event::StartDictionary(_) => {
                depth += 1;
                if depth > MAX_PLIST_DEPTH {
                    log::warn!("plist nesting depth exceeds the limit");
                    return None;
                }
            }
            Event::EndCollection => depth = depth.saturating_sub(1),
            _ => {}
        }
    }
    plist::from_bytes::<Value>(body).ok()
}

/// `/Ask` plist의 `TransferID`를 문자열 또는 `{ id: "..." }` 사전에서 추출한다.
/// 키가 없으면 `Ok(None)`, 값이 비어 있거나 형식이 잘못되면 `Err(())`로 400 거부한다.
fn parse_transfer_id(d: &Dictionary) -> Result<Option<String>, ()> {
    let Some(val) = d.get("TransferID") else {
        return Ok(None);
    };
    let raw = match val {
        Value::String(s) => s.as_str(),
        Value::Dictionary(sub) => sub.get("id").and_then(Value::as_string).ok_or(())?,
        _ => return Err(()),
    };
    Ok(Some(transfer_id_value(raw).ok_or(())?.to_owned()))
}

fn transfer_id_value(raw: &str) -> Option<&str> {
    let value = raw.trim_matches([' ', '\t']);
    (!value.is_empty() && !value.chars().any(char::is_control)).then_some(value)
}

/// Ask의 `Files[].FileName`에서 허용할 전체 경로 목록을 만든다. 유효한 이름이 없거나
/// 위험한 이름이 하나라도 있으면 `None`.
/// 일반 파일(`!is_directory`)은 정규화 후 단일 경로 성분이어야 하며, 디렉터리는 전체 경로를 보존한다.
fn declared_entries(info: &AskInfo, max_name_len: usize) -> Option<Vec<DeclaredEntry>> {
    let mut out = Vec::with_capacity(info.files.len());
    for f in &info.files {
        cpio::sanitize_path(&f.name, max_name_len).ok()?;
        let path = cpio::raw_components(&f.name);
        if path.is_empty() {
            return None;
        }
        if !f.is_directory && path.len() != 1 {
            log::warn!("Non-directory AskFile has multi-component path: {:?}", f.name);
            return None;
        }
        out.push(DeclaredEntry { path, is_dir: f.is_directory });
    }
    (!out.is_empty()).then_some(out)
}

fn parse_ask(d: &Dictionary) -> AskInfo {
    let s = |k: &str| d.get(k).and_then(Value::as_string).map(str::to_owned);
    let mut sum_file_sizes = 0u64;
    let mut has_file_size = false;
    let files: Vec<AskFile> = d
        .get("Files")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(Value::as_dictionary)
                .map(|f| {
                    if let Some(sz) = f.get("FileSize").and_then(Value::as_unsigned_integer) {
                        sum_file_sizes = sum_file_sizes.saturating_add(sz);
                        has_file_size = true;
                    }
                    AskFile {
                        name: f.get("FileName").and_then(Value::as_string).unwrap_or_default().to_owned(),
                        file_type: f.get("FileType").and_then(Value::as_string).map(str::to_owned),
                        is_directory: f.get("FileIsDirectory").and_then(Value::as_boolean).unwrap_or(false),
                    }
                })
                .collect()
        })
        .unwrap_or_default();
    let total_bytes = d
        .get("TotalSize")
        .and_then(Value::as_unsigned_integer)
        .filter(|&v| v > 0)
        .or_else(|| (has_file_size && sum_file_sizes > 0).then_some(sum_file_sizes));
    // `Items`: 문자열 그대로이거나 `URL`/`String` 키를 가진 사전. 빈 값·과도하게 긴 값은 버린다.
    let items: Vec<String> = d
        .get("Items")
        .and_then(Value::as_array)
        .map(|arr| {
            arr.iter()
                .filter_map(|v| match v {
                    Value::String(s) => Some(s.as_str()),
                    Value::Dictionary(item) => {
                        ["URL", "String"].into_iter().find_map(|k| item.get(k).and_then(Value::as_string))
                    }
                    _ => None,
                })
                .map(str::trim)
                .filter(|s| !s.is_empty() && s.len() <= MAX_ASK_ITEM_LEN)
                .take(MAX_ASK_ITEMS)
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default();
    let keys: Vec<&str> = d.keys().map(String::as_str).collect();
    log::info!(
        "Ask plist keys={keys:?}, total_bytes={total_bytes:?}, files={}, items={}",
        files.len(),
        items.len()
    );
    AskInfo {
        sender_computer_name: s("SenderComputerName"),
        sender_model_name: s("SenderModelName"),
        sender_id: s("SenderID"),
        bundle_id: s("BundleID"),
        files,
        items,
        total_bytes,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    fn zlib_block(bytes: &[u8]) -> Vec<u8> {
        let mut encoder = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::fast());
        encoder.write_all(bytes).unwrap();
        encoder.finish().unwrap()
    }

    fn dvzip_frame(bytes: &[u8], stored: bool) -> Vec<u8> {
        let mut frame = ((bytes.len() as u32) | (u32::from(stored) << 31)).to_be_bytes().to_vec();
        frame.extend_from_slice(bytes);
        frame
    }

    #[test]
    fn dvzip_streams_mixed_blocks_across_fragment_boundaries() {
        let mut content = vec![7; 128 * 1024];
        content[..2].copy_from_slice(&[0x78, 0x9c]);
        let archive = cpio::CpioWriter::new().file("a", &content).finish();
        let start = archive.windows(2).position(|w| w == [0x78, 0x9c]).unwrap();
        let mut wire = dvzip_frame(&[], false);
        wire.extend(dvzip_frame(&archive[..1], false));
        wire.extend(dvzip_frame(&archive[1..start], false));
        wire.extend(dvzip_frame(&archive[start..start + 2], true));
        wire.extend(dvzip_frame(&zlib_block(&archive[start + 2..]), false));
        for size in [1, 3, 16, wire.len()] {
            let dir = tempfile::tempdir().unwrap();
            let ex = CpioExtractor::new(dir.path(), ExtractLimits::default()).unwrap();
            let complete = Arc::new(AtomicU64::new(0));
            let mut dv = DvZipDecoder::new(ex, complete.clone());
            for chunk in wire.chunks(size) {
                dv.write(chunk).unwrap();
            }
            assert_eq!(complete.load(Ordering::Acquire), wire.len() as u64);
            assert_eq!(dv.finish().unwrap().total_bytes, content.len() as u64);
            assert_eq!(std::fs::read(dir.path().join("a")).unwrap(), content);
        }
    }

    #[test]
    fn dvzip_requires_exact_frame_and_zlib_termination_before_commit() {
        let archive = cpio::CpioWriter::new().file("a", b"ok").finish();
        let zlib = zlib_block(&archive);
        let mut wrong_checksum = zlib.clone();
        *wrong_checksum.last_mut().unwrap() ^= 1;
        let mut extra = zlib.clone();
        extra.push(0);
        let mut short_frame = dvzip_frame(&zlib, false);
        short_frame.pop();
        for wire in [
            vec![0, 0, 0],
            short_frame,
            dvzip_frame(&zlib[..zlib.len() - 1], false),
            dvzip_frame(&wrong_checksum, false),
            dvzip_frame(&extra, false),
        ] {
            let dir = tempfile::tempdir().unwrap();
            let ex = CpioExtractor::new(dir.path(), ExtractLimits::default()).unwrap();
            let mut dv = DvZipDecoder::new(ex, Arc::new(AtomicU64::new(0)));
            let result = wire.chunks(3).try_for_each(|chunk| dv.write(chunk))
                .map_err(cpio::unwrap_io_error)
                .and_then(|()| dv.finish());
            assert!(matches!(result, Err(ExtractError::Truncated | ExtractError::BadHeader)));
            assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);
        }
    }

    #[tokio::test]
    async fn dvzip_idle_commit_requires_complete_http_chunk_and_zlib_frame() {
        #[derive(Clone, Copy)]
        enum Pause { Boundary, ChunkSize, Checksum, StalledSize }

        async fn run(pause: Pause) {
            let dir = tempfile::tempdir().unwrap();
            let mut config = ReceiverConfig::new("PC", dir.path());
            config.upload_idle_timeout = Duration::from_secs(4);
            let (receiver, _asks, _events) = AirDropReceiver::new(config);
            let scope = GrantScope::Session(1);
            receiver.add_grant(0, UploadGrant {
                outcome: receiver.events.clone().try_reserve_owned().unwrap(),
                scope: scope.clone(), transfer_id: None, expiry: Instant::now() + Duration::from_secs(60),
                declared: vec![DeclaredEntry { path: vec!["a".into()], is_dir: false }],
            }).unwrap();
            let archive = cpio::CpioWriter::new().file("a", b"ok").finish();
            let frame = dvzip_frame(&zlib_block(&archive), false);
            let split = frame.len() - usize::from(matches!(pause, Pause::Checksum));
            let (mut peer, stream) = tokio::io::duplex(4096);
            peer.write_all(format!("{split:x}\r\n").as_bytes()).await.unwrap();
            peer.write_all(&frame[..split]).await.unwrap();
            peer.write_all(b"\r\n").await.unwrap();
            if matches!(pause, Pause::ChunkSize | Pause::StalledSize) {
                peer.write_all(b"0").await.unwrap();
            }
            let req = Request {
                method: "POST".into(), path: "/Upload".into(), version: "HTTP/1.1".into(),
                headers: vec![("Content-Type".into(), "application/x-dvzip".into()),
                              ("Transfer-Encoding".into(), "chunked".into())],
            };
            let mut conn = HttpConn::new(stream);
            let resume = async {
                tokio::time::sleep(Duration::from_secs(2)).await;
                match pause {
                    Pause::Checksum => {
                        peer.write_all(b"1\r\n").await.unwrap();
                        peer.write_all(&frame[split..]).await.unwrap();
                        peer.write_all(b"\r\n0\r\n\r\n").await.unwrap();
                    }
                    Pause::ChunkSize => peer.write_all(b"\r\n\r\n").await.unwrap(),
                    Pause::Boundary | Pause::StalledSize => {}
                }
            };
            let (resp, ()) = tokio::join!(receiver.upload(&mut conn, &req, &scope), resume);
            let resp = resp.unwrap();
            if matches!(pause, Pause::StalledSize) {
                assert_eq!(resp.status, 408);
                assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);
            } else {
                assert_eq!(resp.status, 200);
                assert_eq!(resp.close, matches!(pause, Pause::Boundary));
                assert_eq!(std::fs::read(dir.path().join("a")).unwrap(), b"ok");
            }
        }
        tokio::join!(run(Pause::Boundary), run(Pause::ChunkSize), run(Pause::Checksum), run(Pause::StalledSize));
    }

    #[tokio::test]
    async fn invalid_request_headers_and_unapproved_upload_never_get_continue() {
        let dir = tempfile::tempdir().unwrap();
        let (receiver, mut asks, _events) = AirDropReceiver::new(ReceiverConfig::new("PC", dir.path()));
        for (path, length, status) in [("/Discover", "invalid", 400), ("/Ask", "invalid", 400), ("/Upload", "1", 403)] {
            let (mut client, stream) = tokio::io::duplex(1024);
            let mut conn = HttpConn::new(stream);
            let req = Request {
                method: "POST".into(),
                path: path.into(),
                version: "HTTP/1.1".into(),
                headers: vec![("Content-Length".into(), length.into()), ("Expect".into(), "100-continue".into())],
            };
            let resp = receiver.dispatch(&mut conn, &req, &GrantScope::Session(1)).await.unwrap();
            assert_eq!(resp.status, status);
            assert!(resp.close);
            drop(conn);
            assert_eq!(client.read(&mut [0; 1]).await.unwrap(), 0);
        }
        assert!(asks.try_recv().is_err());
    }

    #[tokio::test]
    async fn malformed_transfer_id_preserves_the_approved_grant() {
        let dir = tempfile::tempdir().unwrap();
        let (receiver, _asks, _events) = AirDropReceiver::new(ReceiverConfig::new("PC", dir.path()));
        let scope = GrantScope::Session(1);
        receiver.add_grant(0, UploadGrant {
            outcome: receiver.events.clone().try_reserve_owned().unwrap(),
            scope: scope.clone(),
            transfer_id: Some("one".into()),
            expiry: Instant::now() + Duration::from_secs(60),
            declared: vec![DeclaredEntry { path: vec!["note".into()], is_dir: false }],
        }).unwrap();
        let (_peer, stream) = tokio::io::duplex(1024);
        let mut conn = HttpConn::new(stream);
        for ids in [vec![" "], vec!["one", "two"]] {
            let req = Request {
                method: "POST".into(), path: "/Upload".into(), version: "HTTP/1.1".into(),
                headers: ids.into_iter().map(|id| ("TransferID".into(), id.into())).collect(),
            };
            assert_eq!(receiver.dispatch(&mut conn, &req, &scope).await.unwrap().status, 400);
        }
        assert!(receiver.take_upload_grant(&scope, Some("one")).is_some());
    }

    #[test]
    fn cancelled_upload_discards_queued_data_before_decoding() {
        let dir = tempfile::tempdir().unwrap();
        let extractor = CpioExtractor::new(dir.path(), ExtractLimits::default()).unwrap();
        let (chunks, queued) = mpsc::channel(1);
        let (finish, commit) = oneshot::channel();
        chunks.try_send(bytes::Bytes::from_static(b"unprocessed")).unwrap();
        drop((chunks, finish));
        let result = run_upload_sink(UploadSink::Raw(extractor), queued, commit);
        assert!(matches!(result, Err(ExtractError::Truncated)));
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);
    }

    #[tokio::test(start_paused = true)]
    async fn streaming_upload_reports_interval_rate_and_count() {
        let dir = tempfile::tempdir().unwrap();
        let (receiver, _asks, mut events) = AirDropReceiver::new(ReceiverConfig::new("PC", dir.path()));
        let archive = cpio::CpioWriter::new().file("a", &[1; 1024]).finish();
        let scope = GrantScope::Session(1);
        receiver.add_grant(0, UploadGrant {
            outcome: receiver.events.clone().try_reserve_owned().unwrap(),
            scope: scope.clone(),
            transfer_id: None,
            expiry: Instant::now() + Duration::from_secs(60),
            declared: vec![DeclaredEntry { path: vec!["a".into()], is_dir: false }],
        }).unwrap();
        let (mut client, stream) = tokio::io::duplex(4096);
        let mut conn = HttpConn::new(stream);
        let req = Request {
            method: "POST".into(), path: "/Upload".into(), version: "HTTP/1.1".into(),
            headers: vec![("Content-Length".into(), archive.len().to_string())],
        };
        let upload = receiver.upload(&mut conn, &req, &scope);
        tokio::pin!(upload);
        let mut sent = 0;
        // 6초 이동 창: t=200ms에 128B(0.625 KiB/s), t=400ms에 누적 192B/0.4s(0.46875 KiB/s).
        for (ms, end, rate) in [(0, 32, None), (199, 64, None), (1, 128, Some(0.625)),
                                (199, 160, None), (1, 192, Some(0.46875))] {
            tokio::time::advance(Duration::from_millis(ms)).await;
            client.write_all(&archive[sent..end]).await.unwrap();
            // Drive the server until it needs the next body fragment.
            tokio::select! {
                biased;
                _ = &mut upload => panic!("upload finished before the last fragment"),
                _ = std::future::ready(()) => {}
            }
            if let Some(rate) = rate {
                assert!(matches!(events.try_recv(), Ok(ReceiverEvent::UploadProgress { received_bytes, total_bytes, kbps })
                    if received_bytes == end as u64
                        && total_bytes == Some(archive.len() as u64)
                        && (kbps - rate).abs() < 1e-9));
            }
            assert!(events.try_recv().is_err());
            sent = end;
        }
        client.write_all(&archive[sent..]).await.unwrap();
        assert_eq!(upload.await.unwrap().status, 200);
        assert!(matches!(events.try_recv(), Ok(ReceiverEvent::UploadCompleted(..))));
    }

    /// 헤더를 끝내지 않고 버티는 연결(slowloris)은 `header_read_timeout` 뒤에 오류 없이 닫힌다.
    #[tokio::test(start_paused = true)]
    async fn stalled_partial_header_is_closed_after_header_read_timeout() {
        let dir = tempfile::tempdir().unwrap();
        let mut config = ReceiverConfig::new("PC", dir.path());
        assert_eq!(config.header_read_timeout, Duration::from_secs(15));
        config.header_read_timeout = Duration::from_secs(3);
        let (receiver, _asks, _events) = AirDropReceiver::new(config);
        let (mut client, stream) = tokio::io::duplex(4096);
        client.write_all(b"POST /Discover HTTP/1.1\r\nHost: x").await.unwrap();
        let started = tokio::time::Instant::now();
        let served = tokio::time::timeout(Duration::from_secs(60), receiver.serve_connection(stream))
            .await
            .expect("멈춘 헤더 때문에 연결 처리가 끝나지 않음");
        assert!(served.is_ok(), "헤더 타임아웃은 오류가 아니라 정상 종료여야 함");
        let elapsed = started.elapsed();
        assert!((Duration::from_secs(3)..Duration::from_secs(4)).contains(&elapsed), "{elapsed:?}");
        // 서버 쪽이 닫혔으므로 클라이언트는 응답 없이 EOF를 본다
        let mut buf = [0u8; 16];
        assert_eq!(client.read(&mut buf).await.unwrap(), 0);
    }

    fn ask_dict(file_names: &[&str], items: &[&str]) -> Dictionary {
        let mut d = Dictionary::new();
        d.insert("SenderComputerName".into(), Value::String("iPhone".into()));
        if !file_names.is_empty() {
            let files = file_names
                .iter()
                .map(|name| {
                    let mut f = Dictionary::new();
                    f.insert("FileName".into(), Value::String((*name).into()));
                    Value::Dictionary(f)
                })
                .collect();
            d.insert("Files".into(), Value::Array(files));
        }
        if !items.is_empty() {
            let items = items.iter().map(|s| Value::String((*s).into())).collect();
            d.insert("Items".into(), Value::Array(items));
        }
        d
    }

    async fn respond_to_ask(
        receiver: &AirDropReceiver,
        asks: &mut mpsc::Receiver<PendingAsk>,
        scope: &GrantScope,
        dict: Dictionary,
        respond: impl FnOnce(PendingAsk),
    ) -> u16 {
        let body = to_binary_plist(dict).unwrap();
        let (mut client, stream) = tokio::io::duplex(64 * 1024);
        client.write_all(&body).await.unwrap();
        let mut conn = HttpConn::new(stream);
        let req = Request {
            method: "POST".into(), path: "/Ask".into(), version: "HTTP/1.1".into(),
            headers: vec![("Content-Length".into(), body.len().to_string())],
        };
        let approve = async { respond(asks.recv().await.expect("PendingAsk")) };
        let (resp, ()) = tokio::join!(receiver.dispatch(&mut conn, &req, scope), approve);
        resp.unwrap().status
    }

    /// `/Ask` 본문을 보내 수락한 뒤 (상태 코드, 발생한 이벤트, Upload 권한 발급 여부)를 돌려준다.
    async fn accept_ask(dict: Dictionary) -> (u16, Vec<ReceiverEvent>, bool) {
        let dir = tempfile::tempdir().unwrap();
        let (receiver, mut asks, mut events) = AirDropReceiver::new(ReceiverConfig::new("PC", dir.path()));
        let scope = GrantScope::Session(1);
        let status = respond_to_ask(&receiver, &mut asks, &scope, dict, |ask| {
            assert!(ask.respond(AskDecision::Accept));
        }).await;
        let fired: Vec<ReceiverEvent> = std::iter::from_fn(|| events.try_recv().ok()).collect();
        (status, fired, receiver.take_upload_grant(&scope, None).is_some())
    }

    async fn post(client: &mut HttpConn<tokio::io::DuplexStream>, path: &str, body: &[u8]) -> u16 {
        client.write_request("POST", path, "test", None, body, &[]).await.unwrap();
        let response = client.read_response().await.unwrap();
        client.read_response_body(&response, MAX_PLIST_BODY).await.unwrap();
        response.status
    }

    #[tokio::test]
    async fn stalled_subscriber_keeps_approved_upload_and_resumes_after_one_read() {
        let dir = tempfile::tempdir().unwrap();
        let (receiver, mut asks, mut events) = AirDropReceiver::new(ReceiverConfig::new("PC", dir.path()));
        let ui = tokio::spawn(async move {
            while let Some(ask) = asks.recv().await {
                assert!(ask.respond(AskDecision::Accept));
            }
        });
        let connect = || {
            let (client, stream) = tokio::io::duplex(4096);
            let server = receiver.clone();
            let task = tokio::spawn(async move { server.serve_connection(stream).await.unwrap() });
            (HttpConn::new(client), task)
        };
        let (mut file, file_task) = connect();
        let (mut items, items_task) = connect();
        let ask = |value: usize| to_binary_plist(ask_dict(&[], &[&value.to_string()])).unwrap();
        tokio::time::timeout(Duration::from_secs(5), async {
            let body = to_binary_plist(ask_dict(&["a"], &[])).unwrap();
            assert_eq!(post(&mut file, "/Ask", &body).await, 200);
            for i in 0..EVENT_CAPACITY - 1 {
                assert_eq!(post(&mut items, "/Ask", &ask(i)).await, 200);
            }
            assert_eq!(events.len(), EVENT_CAPACITY - 1);
            assert_eq!(post(&mut items, "/Ask", &ask(EVENT_CAPACITY)).await, 503);
            assert_eq!(post(&mut file, "/Discover", &[]).await, 200);
            let archive = cpio::CpioWriter::new().file("a", b"saved").finish();
            assert_eq!(post(&mut file, "/Upload", &archive).await, 200);
            assert_eq!(std::fs::read(dir.path().join("a")).unwrap(), b"saved");
            assert_eq!(events.len(), EVENT_CAPACITY);
            assert!(matches!(events.try_recv(), Ok(ReceiverEvent::ItemsAccepted(v)) if v == ["0"]));
            assert_eq!(post(&mut file, "/Ask", &ask(EVENT_CAPACITY)).await, 200);
            for i in 1..EVENT_CAPACITY - 1 {
                assert!(matches!(events.try_recv(), Ok(ReceiverEvent::ItemsAccepted(v)) if v == [i.to_string()]));
            }
            assert!(matches!(events.try_recv(), Ok(ReceiverEvent::UploadCompleted(s, _)) if s.total_bytes == 5));
            assert!(matches!(events.try_recv(), Ok(ReceiverEvent::ItemsAccepted(v)) if v == [EVENT_CAPACITY.to_string()]));
            assert!(events.try_recv().is_err());
        }).await.expect("HTTP blocked on the event subscriber");
        drop((file, items, receiver));
        file_task.await.unwrap();
        items_task.await.unwrap();
        ui.await.unwrap();
    }

    #[tokio::test]
    async fn full_grant_table_preserves_earlier_approvals_and_session_close_releases_slots() {
        let dir = tempfile::tempdir().unwrap();
        let (receiver, mut asks, _events) = AirDropReceiver::new(ReceiverConfig::new("PC", dir.path()));
        let ui = tokio::spawn(async move {
            while let Some(ask) = asks.recv().await {
                assert!(ask.respond(AskDecision::Accept));
            }
        });
        let (client, stream) = tokio::io::duplex(4096);
        let mut client = HttpConn::new(client);
        let server = receiver.clone();
        let task = tokio::spawn(async move { server.serve_connection(stream).await.unwrap() });
        for i in 0..MAX_PENDING_GRANTS {
            let body = to_binary_plist(ask_dict(&[&i.to_string()], &[])).unwrap();
            assert_eq!(post(&mut client, "/Ask", &body).await, 200);
        }
        let body = to_binary_plist(ask_dict(&["excess"], &[])).unwrap();
        assert_eq!(post(&mut client, "/Ask", &body).await, 503);
        let archive = cpio::CpioWriter::new().file("0", b"first").finish();
        assert_eq!(post(&mut client, "/Upload", &archive).await, 200);
        drop(client);
        task.await.unwrap();
        assert!(receiver.grants.lock().unwrap().is_empty());
        assert_eq!(receiver.events.capacity(), EVENT_CAPACITY - 1); // The completed upload is still queued.
        drop(receiver);
        ui.await.unwrap();
    }

    #[tokio::test(start_paused = true)]
    async fn undrained_progress_leaves_room_for_decisions_and_completion() {
        let dir = tempfile::tempdir().unwrap();
        let (receiver, mut asks, mut events) = AirDropReceiver::new(ReceiverConfig::new("PC", dir.path()));
        let scope = GrantScope::Session(1);
        let status = respond_to_ask(&receiver, &mut asks, &scope, ask_dict(&["a"], &[]), |ask| {
            assert!(ask.respond(AskDecision::Accept));
        }).await;
        assert_eq!(status, 200);
        let archive = cpio::CpioWriter::new().file("a", &[1; 512]).finish();
        let (mut peer, stream) = tokio::io::duplex(4096);
        let mut conn = HttpConn::new(stream);
        let req = Request {
            method: "POST".into(), path: "/Upload".into(), version: "HTTP/1.1".into(),
            headers: vec![("Content-Length".into(), archive.len().to_string())],
        };
        let upload = receiver.dispatch(&mut conn, &req, &scope);
        tokio::pin!(upload);
        for byte in &archive[..EVENT_CAPACITY * 2] {
            peer.write_all(&[*byte]).await.unwrap();
            tokio::select! {
                biased;
                _ = &mut upload => panic!("upload completed before EOF"),
                _ = std::future::ready(()) => {}
            }
            tokio::time::advance(Duration::from_millis(201)).await;
        }
        let progress = events.len();
        assert!(progress > 0 && progress <= EVENT_CAPACITY / 2);
        let status = respond_to_ask(&receiver, &mut asks, &scope, ask_dict(&[], &["item"]), |ask| {
            assert!(ask.respond(AskDecision::Accept));
        }).await;
        assert_eq!(status, 200);
        peer.write_all(&archive[EVENT_CAPACITY * 2..]).await.unwrap();
        assert_eq!(upload.await.unwrap().status, 200);
        for _ in 0..progress {
            assert!(matches!(events.try_recv(), Ok(ReceiverEvent::UploadProgress { .. })));
        }
        assert!(matches!(events.try_recv(), Ok(ReceiverEvent::ItemsAccepted(v)) if v == ["item"]));
        assert!(matches!(events.try_recv(), Ok(ReceiverEvent::UploadCompleted(..))));
        assert!(events.try_recv().is_err());
    }

    #[tokio::test(start_paused = true)]
    async fn stalled_response_reader_releases_connection_on_write_deadline() {
        let (receiver, _asks, _events) = AirDropReceiver::new(ReceiverConfig::new("PC", "."));
        let (mut peer, stream) = tokio::io::duplex(64);
        peer.write_all(b"POST /Discover HTTP/1.1\r\nContent-Length: 0\r\n\r\n").await.unwrap();
        let start = tokio::time::Instant::now();
        let result = tokio::time::timeout(RESPONSE_WRITE_TIMEOUT * 2, receiver.serve_connection(stream)).await.unwrap();
        assert!(matches!(result, Err(crate::Error::Io(e)) if e.kind() == io::ErrorKind::TimedOut));
        assert_eq!(start.elapsed(), RESPONSE_WRITE_TIMEOUT);
    }

    #[tokio::test]
    async fn interrupted_upload_accepts_same_name_one_second_later() {
        for cancel in [true, false] {
            let dir = tempfile::tempdir().unwrap();
            let (receiver, mut asks, mut events) = AirDropReceiver::new(ReceiverConfig::new("PC", dir.path()));
            let archive = cpio::CpioWriter::new().file("a", &[9; 2048]).finish();
            let req = Request {
                method: "POST".into(), path: "/Upload".into(), version: "HTTP/1.1".into(),
                headers: vec![("Content-Length".into(), archive.len().to_string())],
            };
            for attempt in 0..2 {
                let scope = GrantScope::Session(attempt);
                let status = respond_to_ask(&receiver, &mut asks, &scope, ask_dict(&["a"], &[]), |ask| {
                    assert!(ask.respond(AskDecision::Accept));
                }).await;
                assert_eq!(status, 200);
                let (mut peer, stream) = tokio::io::duplex(4096);
                let mut conn = HttpConn::new(stream);
                if attempt == 0 {
                    peer.write_all(&archive[..128]).await.unwrap();
                    let upload = receiver.upload(&mut conn, &req, &scope);
                    tokio::pin!(upload);
                    tokio::select! {
                        biased;
                        _ = &mut upload => panic!("partial body completed"),
                        _ = std::future::ready(()) => {}
                    }
                    if cancel { receiver.cancel_upload(); } else { drop(peer); }
                    let _ = tokio::time::timeout(Duration::from_secs(1), upload).await.unwrap();
                    assert!(matches!(events.try_recv(), Ok(ReceiverEvent::UploadFailed(_))));
                    assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);
                    tokio::time::sleep(Duration::from_secs(1)).await;
                } else {
                    peer.write_all(&archive).await.unwrap();
                    assert_eq!(receiver.upload(&mut conn, &req, &scope).await.unwrap().status, 200);
                    assert_eq!(std::fs::read(dir.path().join("a")).unwrap(), vec![9; 2048]);
                    assert!(matches!(events.try_recv(), Ok(ReceiverEvent::UploadCompleted(..))));
                }
            }
        }
    }

    #[tokio::test]
    async fn cancel_after_accept_blocks_grant_and_later_accept_still_works() {
        let dir = tempfile::tempdir().unwrap();
        let (receiver, mut asks, _events) = AirDropReceiver::new(ReceiverConfig::new("PC", dir.path()));
        let scope = GrantScope::Session(1);
        let dict = ask_dict(&["pending.txt"], &[]);
        // join!은 respond 콜백이 반환된 뒤에야 권한 등록을 재개한다.
        let status = respond_to_ask(&receiver, &mut asks, &scope, dict.clone(), |ask| {
            assert!(ask.respond(AskDecision::Accept));
            receiver.cancel_upload();
        }).await;
        assert_eq!(status, 403);
        assert!(receiver.take_upload_grant(&scope, None).is_none());

        let status = respond_to_ask(&receiver, &mut asks, &scope, dict, |ask| {
            receiver.cancel_upload();
            assert!(ask.respond(AskDecision::Accept));
        }).await;
        assert_eq!(status, 200);
        assert!(receiver.take_upload_grant(&scope, None).is_some());
    }

    #[tokio::test(start_paused = true)]
    async fn chunked_multifile_progress_uses_compressed_body_bytes() {
        let archive = cpio::CpioWriter::new().file("a", &[1; 4096]).file("b", &[2; 4096]).finish();
        let wire = dvzip_frame(&zlib_block(&archive), false);
        let wire_len = wire.len() as u64;
        let half = wire.len() / 2;
        assert!(wire_len < 8192);

        for (hint, expected_total) in [(Some(wire_len.to_string()), Some(wire_len)), (None, None),
                                        (Some("invalid".into()), None)] {
            let dir = tempfile::tempdir().unwrap();
            let (receiver, mut asks, mut events) = AirDropReceiver::new(ReceiverConfig::new("PC", dir.path()));
            let scope = GrantScope::Session(1);
            let mut dict = ask_dict(&["a", "b"], &[]);
            dict.insert("TotalSize".into(), Value::Integer(8192u64.into()));
            let status = respond_to_ask(&receiver, &mut asks, &scope, dict, |ask| {
                assert_eq!(ask.info.total_bytes, Some(8192));
                assert!(ask.respond(AskDecision::Accept));
            }).await;
            assert_eq!(status, 200);

            let (client, stream) = tokio::io::duplex(4096);
            let mut client = HttpConn::new(client);
            let mut conn = HttpConn::new(stream);
            let mut headers = vec![
                ("Transfer-Encoding".into(), "chunked".into()),
                ("Content-Type".into(), "application/x-dvzip".into()),
            ];
            if let Some(hint) = hint {
                headers.push(("TotalBytes".into(), hint));
            }
            let req = Request { method: "POST".into(), path: "/Upload".into(), version: "HTTP/1.1".into(), headers };
            let send = async {
                tokio::time::advance(Duration::from_millis(200)).await;
                client.write_chunk(&wire[..half]).await.unwrap();
                let event = events.recv().await.unwrap();
                assert!(matches!(event, ReceiverEvent::UploadProgress { received_bytes, total_bytes, kbps }
                    if received_bytes == half as u64 && total_bytes == expected_total && kbps > 0.0), "{event:?}");
                client.write_chunk(&wire[half..]).await.unwrap();
                client.finish_chunked().await.unwrap();
            };
            let (response, ()) = tokio::join!(biased; receiver.dispatch(&mut conn, &req, &scope), send);
            assert_eq!(response.unwrap().status, 200);
            assert!(matches!(events.try_recv(), Ok(ReceiverEvent::UploadCompleted(summary, _))
                if summary.total_bytes == 8192 && summary.files.len() == 2));
        }
    }

    /// 파일과 섞여 온 `Items`는 파일 전용 Ask 프롬프트를 수락해도 `ItemsAccepted`로 새어 나가지 않는다.
    #[tokio::test(start_paused = true)]
    async fn mixed_files_and_items_ask_does_not_emit_items_accepted() {
        let (status, fired, granted) = accept_ask(ask_dict(&["a.txt"], &["https://evil.example/hidden"])).await;
        assert_eq!(status, 200);
        assert!(granted, "파일 Upload 권한은 그대로 발급되어야 함");
        assert!(!fired.iter().any(|e| matches!(e, ReceiverEvent::ItemsAccepted(_))), "{fired:?}");
    }

    /// `Files` 없는 순수 URL·텍스트 Ask는 수락 시 `ItemsAccepted`를 내고 Upload 권한은 만들지 않는다.
    #[tokio::test(start_paused = true)]
    async fn items_only_ask_emits_items_accepted_without_upload_grant() {
        let (status, fired, granted) = accept_ask(ask_dict(&[], &["https://apple.com/airdrop"])).await;
        assert_eq!(status, 200);
        assert!(!granted);
        assert!(
            matches!(fired.as_slice(), [ReceiverEvent::ItemsAccepted(items)]
                if items.len() == 1 && items[0] == "https://apple.com/airdrop"),
            "{fired:?}"
        );
    }

    /// binary plist가 같은 대용량 객체를 반복 참조해 본문은 작아도 전개 크기가 상한을 넘으면 거부한다.
    #[test]
    fn plist_decoded_byte_limit_rejects_expansion_bomb() {
        let blob = Value::Data(vec![0x42; 100 * 1024]);
        let mut dict = Dictionary::new();
        dict.insert("Bomb".into(), Value::Array(vec![blob; 200]));
        let wire = to_binary_plist(dict).unwrap();
        // bplist 중복 제거로 와이어 크기는 MAX_PLIST_BODY(4 MiB)보다 훨씬 작지만 전개하면 ~20 MiB다.
        assert!(wire.len() < MAX_PLIST_BODY, "wire len={}", wire.len());
        assert!(parse_plist_limited(&wire).is_none());

        // 작은 정상 plist는 통과한다.
        let ok_wire = to_binary_plist(ask_dict(&["photo.jpg"], &[])).unwrap();
        assert!(parse_plist_limited(&ok_wire).is_some());
    }

    /// `/Ask` 본문을 다 보내지 않고 멈춘 피어는 `body_read_timeout` 뒤에 408로 끊긴다.
    #[tokio::test(start_paused = true)]
    async fn stalled_ask_body_returns_408_and_closes() {
        let dir = tempfile::tempdir().unwrap();
        let mut config = ReceiverConfig::new("PC", dir.path());
        config.body_read_timeout = Duration::from_secs(2);
        let (receiver, _asks, _events) = AirDropReceiver::new(config);
        let (mut client, stream) = tokio::io::duplex(4096);
        client
            .write_all(b"POST /Ask HTTP/1.1\r\nHost: x\r\nContent-Length: 512\r\n\r\nbplist00")
            .await
            .unwrap();
        let started = tokio::time::Instant::now();
        let served = tokio::time::timeout(Duration::from_secs(30), receiver.serve_connection(stream))
            .await
            .expect("멈춘 /Ask 본문 때문에 연결이 끝나지 않음");
        assert!(served.is_ok(), "{served:?}");
        let elapsed = started.elapsed();
        assert!((Duration::from_secs(2)..Duration::from_secs(3)).contains(&elapsed), "{elapsed:?}");
        let mut resp = Vec::new();
        client.read_to_end(&mut resp).await.unwrap();
        let head = String::from_utf8_lossy(&resp);
        assert!(head.starts_with("HTTP/1.1 408"), "{head:?}");
    }

    /// `/Upload` 본문이 중간에 멈추면 `upload_idle_timeout` 뒤 408로 종료하고 스테이징을 정리한다.
    #[tokio::test]
    async fn stalled_upload_body_times_out_with_408_and_cleans_staging() {
        let dir = tempfile::tempdir().unwrap();
        let mut config = ReceiverConfig::new("PC", dir.path());
        config.upload_idle_timeout = Duration::from_millis(150);
        let (receiver, _asks, mut events) = AirDropReceiver::new(config);
        let archive = cpio::CpioWriter::new().file("a", &[9u8; 2048]).finish();
        let scope = GrantScope::Session(1);
        receiver.add_grant(0, UploadGrant {
            outcome: receiver.events.clone().try_reserve_owned().unwrap(),
            scope: scope.clone(),
            transfer_id: None,
            expiry: Instant::now() + Duration::from_secs(60),
            declared: vec![DeclaredEntry { path: vec!["a".into()], is_dir: false }],
        }).unwrap();
        let (mut client, stream) = tokio::io::duplex(4096);
        client.write_all(&archive[..128]).await.unwrap();
        let mut conn = HttpConn::new(stream);
        let req = Request {
            method: "POST".into(),
            path: "/Upload".into(),
            version: "HTTP/1.1".into(),
            headers: vec![("Content-Length".into(), archive.len().to_string())],
        };
        let started = tokio::time::Instant::now();
        let resp = tokio::time::timeout(Duration::from_secs(5), receiver.upload(&mut conn, &req, &scope))
            .await
            .expect("멈춘 /Upload 본문이 타임아웃되지 않음")
            .unwrap();
        let elapsed = started.elapsed();
        assert!(elapsed >= Duration::from_millis(100) && elapsed < Duration::from_secs(3), "{elapsed:?}");
        assert_eq!(resp.status, 408);
        assert!(resp.close);
        assert!(matches!(events.try_recv(), Ok(ReceiverEvent::UploadFailed(_))));
        // 스테이징 파일이나 부분 저장 파일이 다운로드 디렉터리에 남지 않아야 한다.
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);
        drop(client);
    }

    /// 디렉터리가 아닌 `AskFile`이 다중 경로 성분을 가지면 400으로 거절하고, 디렉터리는 허용한다.
    #[tokio::test(start_paused = true)]
    async fn non_directory_ask_file_with_nested_path_is_rejected_with_400() {
        let dir = tempfile::tempdir().unwrap();
        let (receiver, mut asks, _events) = AirDropReceiver::new(ReceiverConfig::new("PC", dir.path()));
        let body = to_binary_plist(ask_dict(&["nested/evil.txt"], &[])).unwrap();
        let (mut client, stream) = tokio::io::duplex(4096);
        client.write_all(&body).await.unwrap();
        let mut conn = HttpConn::new(stream);
        let req = Request {
            method: "POST".into(),
            path: "/Ask".into(),
            version: "HTTP/1.1".into(),
            headers: vec![("Content-Length".into(), body.len().to_string())],
        };
        let scope = GrantScope::Session(1);
        let resp = receiver.ask(&mut conn, &req, &scope).await.unwrap();
        assert_eq!(resp.status, 400);
        assert!(asks.try_recv().is_err(), "거절된 Ask가 UI 채널로 넘어가면 안 됨");
        assert!(receiver.take_upload_grant(&scope, None).is_none());
        drop(client);

        // 반대로 FileIsDirectory=true인 중첩 경로는 정상 승인된다.
        let mut f = Dictionary::new();
        f.insert("FileName".into(), Value::String("album/sub".into()));
        f.insert("FileIsDirectory".into(), Value::Boolean(true));
        let mut d = Dictionary::new();
        d.insert("SenderComputerName".into(), Value::String("iPhone".into()));
        d.insert("Files".into(), Value::Array(vec![Value::Dictionary(f)]));
        let (status, _fired, granted) = accept_ask(d).await;
        assert_eq!(status, 200);
        assert!(granted);
    }

    /// 같은 IP라도 TLS 클라이언트 인증서 지문이 다르면 권한을 소비할 수 없고,
    /// 같은 인증서의 동시 전송은 `TransferID`가 일치하는 권한만 소비한다 (R3-ENG-02).
    #[test]
    fn upload_grants_are_isolated_by_tls_cert_and_transfer_id() {
        let dir = tempfile::tempdir().unwrap();
        let (receiver, _asks, _events) = AirDropReceiver::new(ReceiverConfig::new("PC", dir.path()));
        let ip: IpAddr = "fe80::1".parse().unwrap();
        let cert_a = GrantScope::PeerCert { ip: Some(ip), cert_sha256: [0xAA; 32] };
        let cert_b = GrantScope::PeerCert { ip: Some(ip), cert_sha256: [0xBB; 32] };
        let grant = |scope: GrantScope, tid: &str, name: &str| UploadGrant {
            outcome: receiver.events.clone().try_reserve_owned().unwrap(),
            scope,
            transfer_id: Some(tid.into()),
            expiry: Instant::now() + Duration::from_secs(60),
            declared: vec![DeclaredEntry { path: vec![name.into()], is_dir: false }],
        };
        receiver.add_grant(0, grant(cert_a.clone(), "tid-1", "first.jpg")).unwrap();
        receiver.add_grant(0, grant(cert_a.clone(), "tid-2", "second.jpg")).unwrap();

        // 다른 TLS 인증서는 같은 IP·같은 TransferID여도 권한 소비 불가
        assert!(receiver.take_upload_grant(&cert_b, Some("tid-1")).is_none());
        // TransferID 누락 시에도 TransferID가 묶인 권한을 훔칠 수 없음
        assert!(receiver.take_upload_grant(&cert_a, None).is_none());
        // 업로드 순서가 바뀌어도(tid-2 먼저) 각자의 권한을 정확히 소비한다
        let (g2, _) = receiver.take_upload_grant(&cert_a, Some("tid-2")).unwrap();
        assert_eq!(g2.declared[0].path, vec!["second.jpg"]);
        let (g1, _) = receiver.take_upload_grant(&cert_a, Some("tid-1")).unwrap();
        assert_eq!(g1.declared[0].path, vec!["first.jpg"]);
    }

    /// binary plist 트레일러의 과도한 객체 수·배열 참조 수는 plist 크레이트 할당 전에 거부된다 (R3-ENG-04).
    #[test]
    fn bplist_prevalidation_rejects_forged_huge_object_and_ref_counts() {
        // 1) 40바이트짜리 bplist가 num_objects = 1_000_000을 선언
        let mut forged_objs = vec![0u8; 40];
        forged_objs[..8].copy_from_slice(b"bplist00");
        forged_objs[14] = 1; // offset_int_size
        forged_objs[15] = 1; // object_ref_size
        forged_objs[16..24].copy_from_slice(&1_000_000u64.to_be_bytes());
        forged_objs[32..40].copy_from_slice(&8u64.to_be_bytes());
        assert!(!prevalidate_bplist(&forged_objs, MAX_PLIST_DECODED_BYTES));
        assert!(parse_plist_limited(&forged_objs).is_none());

        // 2) 객체 1개(Array 0xAF + extended int 0x13 u64 = 500_000)가 거대한 참조 배열을 선언
        let mut forged_arr = Vec::new();
        forged_arr.extend_from_slice(b"bplist00");
        forged_arr.push(0xAF); // Array with extended count
        forged_arr.push(0x13); // 8-byte int
        forged_arr.extend_from_slice(&500_000u64.to_be_bytes());
        let off_table = forged_arr.len() as u64;
        forged_arr.push(8); // object 0 offset = 8
        let mut trailer = [0u8; 32];
        trailer[6] = 1; // offset_int_size
        trailer[7] = 1; // object_ref_size
        trailer[8..16].copy_from_slice(&1u64.to_be_bytes()); // num_objects = 1
        trailer[24..32].copy_from_slice(&off_table.to_be_bytes());
        forged_arr.extend_from_slice(&trailer);
        assert!(!prevalidate_bplist(&forged_arr, MAX_PLIST_DECODED_BYTES));
        assert!(parse_plist_limited(&forged_arr).is_none());
    }

    /// 고정 Content-Length 요청은 TRAILER가 먼저 와도 1.5초 유휴 예외로 커밋하지 않고 408로 롤백한다 (R3-ENG-07).
    #[tokio::test]
    async fn fixed_content_length_does_not_commit_early_on_trailer_idle() {
        let dir = tempfile::tempdir().unwrap();
        let mut config = ReceiverConfig::new("PC", dir.path());
        config.upload_idle_timeout = Duration::from_millis(1800);
        let (receiver, _asks, mut events) = AirDropReceiver::new(config);
        let archive = cpio::CpioWriter::new().file("a", b"hello").finish();
        let scope = GrantScope::Session(1);
        receiver.add_grant(0, UploadGrant {
            outcome: receiver.events.clone().try_reserve_owned().unwrap(),
            scope: scope.clone(),
            transfer_id: None,
            expiry: Instant::now() + Duration::from_secs(60),
            declared: vec![DeclaredEntry { path: vec!["a".into()], is_dir: false }],
        }).unwrap();
        let (mut client, stream) = tokio::io::duplex(4096);
        // 완전한 cpio+TRAILER를 보내되, Content-Length는 64바이트 더 길게 선언한 뒤 멈춘다.
        client.write_all(&archive).await.unwrap();
        let mut conn = HttpConn::new(stream);
        let req = Request {
            method: "POST".into(),
            path: "/Upload".into(),
            version: "HTTP/1.1".into(),
            headers: vec![("Content-Length".into(), (archive.len() + 64).to_string())],
        };
        let resp = tokio::time::timeout(Duration::from_secs(5), receiver.upload(&mut conn, &req, &scope))
            .await
            .expect("고정 길이 정체 업로드가 끝나지 않음")
            .unwrap();
        assert_eq!(resp.status, 408);
        assert!(resp.close);
        assert!(matches!(events.try_recv(), Ok(ReceiverEvent::UploadFailed(_))));
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);
        drop(client);
    }
}
