//! AirDrop 송신기(클라이언트) — `/Discover` → `/Ask` → `/Upload` 구현.
//!
//! Windows PC(WinDrop)에서 주변 iPhone/Mac의 `_airdrop._tcp.local` 서비스로
//! 파일을 전송할 때 사용한다.

use std::collections::VecDeque;
use std::io::{self, Read, Seek, Write};
use std::net::Ipv6Addr;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use flate2::Compression;
use flate2::write::ZlibEncoder;
use rand_core::RngCore;
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::sync::Notify;

use crate::http::HttpConn;

const MAX_RESPONSE_BODY: usize = 256 * 1024;
const SPEED_WINDOW: Duration = Duration::from_secs(6);
/// `/Ask` 요청 쓰기와 응답(상대의 수락·거절) 대기 각각의 제한 시간.
const ASK_RESPONSE_TIMEOUT: Duration = Duration::from_secs(65);
/// `/Upload`의 헤더·청크 쓰기, 종료 청크, 최종 응답 읽기 각각의 제한 시간.
const UPLOAD_IO_TIMEOUT: Duration = Duration::from_secs(30);

/// `cancel`이 설정될 때까지 대기한다.
///
/// `Notified`를 먼저 `enable()`로 등록한 뒤 플래그를 확인하므로, 확인과 대기 사이에
/// `cancel.store(true)` → `notify.notify_waiters()`가 끼어들어도 깨움을 놓치지 않는다.
async fn wait_cancelled(cancel: &AtomicBool, notify: &Notify) {
    loop {
        let notified = notify.notified();
        tokio::pin!(notified);
        notified.as_mut().enable();
        if cancel.load(Ordering::Acquire) {
            return;
        }
        notified.await;
    }
}

/// 네트워크 I/O `fut`을 취소 신호·제한 시간과 경합시킨다.
/// 취소되면 즉시 [`crate::Error::Cancelled`], 시간이 초과되면 `TimedOut` I/O 오류를 돌려준다.
async fn guarded<T>(
    cancel: &AtomicBool,
    notify: &Notify,
    limit: Duration,
    what: &str,
    fut: impl Future<Output = io::Result<T>>,
) -> crate::Result<T> {
    tokio::select! {
        biased;
        () = wait_cancelled(cancel, notify) => Err(crate::Error::Cancelled),
        res = tokio::time::timeout(limit, fut) => match res {
            Ok(io_res) => Ok(io_res?),
            Err(_) => Err(io::Error::new(io::ErrorKind::TimedOut, format!("{what} timed out")).into()),
        },
    }
}

/// 탐색 때 고정한 TLS 리프 인증서 지문(`expected`)과 현재 연결의 지문(`actual`)을 대조한다.
/// 고정 지문이 없거나, 상대가 인증서를 내지 않았거나, 값이 다르면 전송을 거부한다.
fn verify_peer_cert(expected: Option<[u8; 32]>, actual: Option<[u8; 32]>) -> crate::Result<()> {
    let Some(expected) = expected else {
        return Err(crate::Error::PeerIdentityChanged);
    };
    if actual != Some(expected) {
        return Err(crate::Error::PeerIdentityChanged);
    }
    Ok(())
}

/// 대문자 UUID v4 문자열을 생성한다 (`/Ask` ↔ `/Upload` `TransferID` 매칭용).
fn new_transfer_uuid() -> String {
    let mut b = [0u8; 16];
    rand_core::OsRng.fill_bytes(&mut b);
    b[6] = (b[6] & 0x0f) | 0x40; // version 4
    b[8] = (b[8] & 0x3f) | 0x80; // variant RFC 4122
    format!(
        "{:02X}{:02X}{:02X}{:02X}-{:02X}{:02X}-{:02X}{:02X}-{:02X}{:02X}-{:02X}{:02X}{:02X}{:02X}{:02X}{:02X}",
        b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7], b[8], b[9], b[10], b[11], b[12], b[13], b[14], b[15]
    )
}

/// `/Discover`로 확인된 수신 기기 정보.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PeerInfo {
    /// mDNS 서비스 인스턴스 ID (예: 12자리 16진수).
    pub id: String,
    pub ip: Ipv6Addr,
    pub port: u16,
    /// 상대 기기 이름 (예: `user-iphone`, `민수의 iPhone`).
    pub computer_name: Option<String>,
    /// 상대 기기 모델 (예: `iPhone15,2`).
    pub model_name: Option<String>,
    /// "모든 사람" 모드로 이름을 공개해 즉시 전송 가능한지 여부.
    pub discoverable: bool,
    /// TLS로 연결한 경우 상대 end-entity 인증서(DER)의 SHA-256 지문. 평문·미확인 시 `None`.
    pub cert_sha256: Option<[u8; 32]>,
}

impl PeerInfo {
    /// UI에 표시할 기기 이름.
    pub fn display_name(&self) -> String {
        if let Some(name) = self.computer_name.as_deref().filter(|s| !s.trim().is_empty()) {
            return name.to_owned();
        }
        if let Some(model) = self.model_name.as_deref().filter(|s| !s.trim().is_empty()) {
            return model.to_owned();
        }
        // 바이트 슬라이스는 멀티바이트 문자 경계에서 패닉하므로 문자 단위로 자른다.
        let short: String = self.id.chars().take(6).collect();
        format!("iPhone ({short})")
    }
}

/// 송신 측 신원 정보.
#[derive(Debug, Clone)]
pub struct SenderIdentity {
    pub sender_id: String,
    pub computer_name: String,
    pub model_name: String,
}

/// 파일 송신 진행률.
#[derive(Debug, Clone, Copy)]
pub struct SendProgress {
    pub sent_bytes: u64,
    pub total_bytes: u64,
    pub kbps: f64,
}

/// 전송할 파일 메타데이터 (prepare → ask → upload 단계에서 공유).
#[derive(Debug, Clone)]
pub struct PreparedFiles {
    entries: Vec<FileEntry>,
    pub total_bytes: u64,
    pub icon_jpeg: Option<Vec<u8>>,
    /// `/Ask` plist의 `TransferID.id`와 `/Upload` HTTP 헤더 `TransferID`에 공통으로 넣는 대문자 UUID v4.
    pub transfer_id: String,
}

impl PreparedFiles {
    pub fn count(&self) -> usize {
        self.entries.len()
    }
}

/// 전송할 파일 메타데이터.
#[derive(Debug, Clone)]
struct FileEntry {
    path: PathBuf,
    name: String,
    bom_path: String,
    uti: &'static str,
    size: u64,
    mtime: u64,
}

fn host_header(ip: Ipv6Addr, port: u16) -> String {
    format!("[{ip}]:{port}")
}

/// 확장자에서 Apple UTI 문자열을 추론한다.
pub fn uti_for_path(path: &Path) -> &'static str {
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase())
        .unwrap_or_default();
    match ext.as_str() {
        "jpg" | "jpeg" => "public.jpeg",
        "png" => "public.png",
        "heic" => "public.heic",
        "heif" => "public.heif",
        "gif" => "com.compuserve.gif",
        "webp" => "org.webmproject.webp",
        "bmp" => "com.microsoft.bmp",
        "tif" | "tiff" => "public.tiff",
        "svg" => "public.svg-image",
        "mp4" | "m4v" => "public.mpeg-4",
        "mov" => "com.apple.quicktime-movie",
        "avi" => "public.avi",
        "mp3" => "public.mp3",
        "m4a" => "public.mpeg-4-audio",
        "wav" => "com.microsoft.waveform-audio",
        "pdf" => "com.adobe.pdf",
        "txt" | "log" | "md" => "public.plain-text",
        "json" => "public.json",
        "xml" => "public.xml",
        "html" | "htm" => "public.html",
        "zip" => "public.zip-archive",
        "doc" | "docx" => "org.openxmlformats.wordprocessingml.document",
        "xls" | "xlsx" => "org.openxmlformats.spreadsheetml.sheet",
        "ppt" | "pptx" => "org.openxmlformats.presentationml.presentation",
        _ => "public.data",
    }
}

fn encode_plist(dict: plist::Dictionary) -> crate::Result<Vec<u8>> {
    let mut buf = Vec::new();
    plist::to_writer_binary(&mut buf, &plist::Value::Dictionary(dict))?;
    Ok(buf)
}

fn parse_plist_dict(bytes: &[u8]) -> Option<plist::Dictionary> {
    crate::server::parse_plist_limited(bytes)?.into_dictionary()
}

/// `POST /Discover`를 호출해 상대 기기 이름과 모델명을 확인한다.
pub async fn discover<S: AsyncRead + AsyncWrite + Unpin>(
    stream: S,
    peer_id: String,
    ip: Ipv6Addr,
    port: u16,
) -> crate::Result<PeerInfo> {
    let mut conn = HttpConn::new(stream);
    let body = encode_plist(plist::Dictionary::new())?;
    let host = host_header(ip, port);
    conn.write_request("POST", "/Discover", &host, Some("application/octet-stream"), &body, &[])
        .await?;
    let resp = conn.read_response().await?;
    if resp.status != 200 {
        return Err(crate::Error::Http(format!("/Discover failed with HTTP {}", resp.status)));
    }
    let resp_body = conn.read_response_body(&resp, MAX_RESPONSE_BODY).await?;
    let dict = parse_plist_dict(&resp_body)
        .ok_or_else(|| crate::Error::Http("Invalid /Discover response plist".into()))?;
    let computer_name = dict
        .get("ReceiverComputerName")
        .and_then(|v| v.as_string())
        .filter(|s| !s.trim().is_empty())
        .map(ToOwned::to_owned);
    let model_name = dict
        .get("ReceiverModelName")
        .and_then(|v| v.as_string())
        .filter(|s| !s.trim().is_empty())
        .map(ToOwned::to_owned);
    let discoverable = computer_name.is_some() || model_name.is_some();
    Ok(PeerInfo { id: peer_id, ip, port, computer_name, model_name, discoverable, cert_sha256: None })
}

/// TLS 스트림으로 [`discover`]를 수행하고 상대 인증서 지문(`cert_sha256`)을 채운다.
pub async fn discover_tls<S: AsyncRead + AsyncWrite + Unpin>(
    stream: tokio_rustls::client::TlsStream<S>,
    peer_id: String,
    ip: Ipv6Addr,
    port: u16,
) -> crate::Result<PeerInfo> {
    let cert_sha256 = crate::tls::peer_cert_sha256(stream.get_ref().1).ok_or(crate::Error::PeerIdentityChanged)?;
    let mut peer = discover(stream, peer_id, ip, port).await?;
    peer.cert_sha256 = Some(cert_sha256);
    Ok(peer)
}

/// 전송할 파일 목록을 검증하고 메타데이터를 준비한다.
/// `icon_jp2`에는 iOS AirDrop `/Ask` 미리보기용 JPEG 2000(`.jp2`) 썸네일 바이트를 넘긴다.
pub fn prepare_files(paths: &[PathBuf], icon_jp2: Option<Vec<u8>>) -> io::Result<PreparedFiles> {
    let (entries, total_bytes) = prepare_entries(paths)?;
    Ok(PreparedFiles { entries, total_bytes, icon_jpeg: icon_jp2, transfer_id: new_transfer_uuid() })
}

fn prepare_entries(paths: &[PathBuf]) -> io::Result<(Vec<FileEntry>, u64)> {
    let mut entries = Vec::with_capacity(paths.len());
    let mut total = 0u64;
    let mut used_names: std::collections::HashSet<String> = std::collections::HashSet::new();
    for path in paths {
        let meta = std::fs::metadata(path)?;
        if !meta.is_file() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("Only regular files are supported: {}", path.display()),
            ));
        }
        let raw_name = path
            .file_name()
            .and_then(|n| n.to_str())
            .filter(|s| !s.is_empty())
            .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "Invalid file name"))?;
        let mut name = raw_name.to_owned();
        if !used_names.insert(name.to_ascii_lowercase()) {
            let stem = path.file_stem().and_then(|s| s.to_str()).unwrap_or("file");
            let ext = path.extension().and_then(|e| e.to_str());
            let mut n = 2usize;
            loop {
                let candidate = match ext {
                    Some(e) => format!("{stem}_{n}.{e}"),
                    None => format!("{stem}_{n}"),
                };
                if used_names.insert(candidate.to_ascii_lowercase()) {
                    name = candidate;
                    break;
                }
                n += 1;
            }
        }
        let mtime = meta
            .modified()
            .ok()
            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
            .map(|d| d.as_secs())
            .unwrap_or_else(|| {
                SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
            });
        let size = meta.len();
        total = total.saturating_add(size);
        entries.push(FileEntry {
            path: path.clone(),
            bom_path: format!("./{name}"),
            uti: uti_for_path(path),
            name,
            size,
            mtime,
        });
    }
    if entries.is_empty() {
        return Err(io::Error::new(io::ErrorKind::InvalidInput, "No files to send"));
    }
    Ok((entries, total))
}

fn build_ask_plist(sender: &SenderIdentity, prepared: &PreparedFiles) -> crate::Result<Vec<u8>> {
    let mut files = Vec::with_capacity(prepared.entries.len());
    for e in &prepared.entries {
        let mut f = plist::Dictionary::new();
        f.insert("FileName".into(), plist::Value::String(e.name.clone()));
        f.insert("FileType".into(), plist::Value::String(e.uti.into()));
        f.insert("FileBomPath".into(), plist::Value::String(e.bom_path.clone()));
        f.insert("FileIsDirectory".into(), plist::Value::Boolean(false));
        f.insert("ConvertMediaFormats".into(), plist::Value::Boolean(false));
        files.push(plist::Value::Dictionary(f));
    }
    let mut dict = plist::Dictionary::new();
    dict.insert("SenderID".into(), plist::Value::String(sender.sender_id.clone()));
    dict.insert("SenderComputerName".into(), plist::Value::String(sender.computer_name.clone()));
    dict.insert("SenderModelName".into(), plist::Value::String(sender.model_name.clone()));
    dict.insert("BundleID".into(), plist::Value::String("com.apple.finder".into()));
    dict.insert("ConvertMediaFormats".into(), plist::Value::Boolean(false));
    dict.insert("Files".into(), plist::Value::Array(files));
    // iOS 17+/26 sharingd는 /Ask의 TransferID.id와 /Upload 헤더의 TransferID가 일치해야 업로드를 수락한다.
    let mut tid = plist::Dictionary::new();
    tid.insert("id".into(), plist::Value::String(prepared.transfer_id.clone()));
    dict.insert("TransferID".into(), plist::Value::Dictionary(tid));
    let mut ttype = plist::Dictionary::new();
    ttype.insert("files".into(), plist::Value::Dictionary(plist::Dictionary::new()));
    dict.insert("TransferType".into(), plist::Value::Dictionary(ttype));
    if let Some(icon) = &prepared.icon_jpeg {
        dict.insert("FileIcon".into(), plist::Value::Data(icon.clone()));
    }
    encode_plist(dict)
}

/// ODC(`070707`) cpio 엔트리 헤더를 생성한다.
fn odc_header(ino: u32, mode: u32, mtime: u64, name: &str, filesize: u64) -> Vec<u8> {
    let namesize = name.len() + 1;
    let mut out = Vec::with_capacity(76 + namesize);
    write!(out,
        "070707{:06o}{:06o}{:06o}{:06o}{:06o}{:06o}{:06o}{:011o}{:06o}{:011o}",
        0u32,
        ino & 0o777_777,
        mode & 0o777_777,
        0u32,
        0u32,
        1u32,
        0u32,
        mtime & 0o77_777_777_777,
        namesize & 0o777_777,
        filesize & 0o77_777_777_777,
    ).expect("writing to Vec cannot fail");
    out.extend_from_slice(name.as_bytes());
    out.push(0);
    out
}

/// 1단계: `POST /Ask`를 보내고 상대방의 수락(`200 OK`)을 기다린다.
/// 반환된 [`HttpConn`]을 유지한 채 별도 연결로 `/Upload`를 열 수 있도록 연결을 돌려준다.
pub async fn ask<S: AsyncRead + AsyncWrite + Unpin>(
    stream: S,
    peer: &PeerInfo,
    sender: &SenderIdentity,
    prepared: &PreparedFiles,
    cancel: &AtomicBool,
) -> crate::Result<HttpConn<S>> {
    // 이 API는 Notify가 없으므로 플래그는 요청 전·응답 후에 확인하고, 멈춘 응답은 제한 시간으로 끊는다.
    ask_with_notify(stream, peer, sender, prepared, cancel, &Notify::new()).await
}

/// [`ask`]와 같되, `/Ask` 요청 쓰기와 응답 읽기를 취소 알림(`notify`)·[`ASK_RESPONSE_TIMEOUT`]과 경합시킨다.
async fn ask_with_notify<S: AsyncRead + AsyncWrite + Unpin>(
    stream: S,
    peer: &PeerInfo,
    sender: &SenderIdentity,
    prepared: &PreparedFiles,
    cancel: &AtomicBool,
    notify: &Notify,
) -> crate::Result<HttpConn<S>> {
    let ask_body = build_ask_plist(sender, prepared)?;
    let host = host_header(peer.ip, peer.port);
    let mut conn = HttpConn::new(stream);
    let first_desc = prepared
        .entries
        .first()
        .map(|e| format!("{} ({})", e.name, e.uti))
        .unwrap_or_default();
    log::info!(
        "Sending /Ask to {} ({} file(s), first={}, {}B plist, icon={})",
        peer.ip,
        prepared.count(),
        first_desc,
        ask_body.len(),
        prepared.icon_jpeg.as_ref().map_or(0, Vec::len)
    );
    guarded(
        cancel,
        notify,
        ASK_RESPONSE_TIMEOUT,
        "/Ask request",
        conn.write_request("POST", "/Ask", &host, Some("application/octet-stream"), &ask_body, &[]),
    )
    .await?;
    let (ask_resp, ask_resp_body) = guarded(cancel, notify, ASK_RESPONSE_TIMEOUT, "/Ask response", async {
        let resp = conn.read_response().await?;
        let body = if resp.status == 200 { conn.read_response_body(&resp, MAX_RESPONSE_BODY).await? } else { Vec::new() };
        Ok((resp, body))
    }).await?;
    log::info!("/Ask response from {}: HTTP {}", peer.ip, ask_resp.status);
    if cancel.load(Ordering::Acquire) {
        return Err(crate::Error::Cancelled);
    }
    if ask_resp.status != 200 {
        return Err(crate::Error::Http(match ask_resp.status {
            401 | 403 => "Transfer declined by peer".into(),
            code => format!("Peer rejected request (HTTP {code})"),
        }));
    }
    // 일부 수신기는 상태 코드만으로 승인한다. 본문이 있으면 수신기 사전이어야 한다.
    if !ask_resp_body.is_empty() && parse_plist_dict(&ask_resp_body).is_none() {
        return Err(crate::Error::Http("Invalid /Ask response plist".into()));
    }
    Ok(conn)
}

/// `/Upload` 본문(`application/x-dvzip`)을 미리 압축해 둔 임시 스풀 파일.
/// `/Ask` 전에 만들어 두면 수락 직후 지연 없이 업로드할 수 있다. drop 시 스풀 파일을 지운다.
#[derive(Debug)]
pub struct DvzipSpool {
    file: std::fs::File,
    path: PathBuf,
    compressed_len: u64,
}

impl DvzipSpool {
    /// 스풀에 기록된 dvzip 바이트 수 (`/Upload`의 `TotalBytes`).
    pub fn compressed_len(&self) -> u64 {
        self.compressed_len
    }

    pub fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for DvzipSpool {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

/// 예상 스풀 크기. 압축 팽창분과 아카이브 헤더 여유 공간을 포함한다.
pub fn spool_space_required(total_bytes: u64) -> u64 {
    total_bytes.saturating_add(total_bytes / 256).saturating_add(1024 * 1024)
}

/// 임시 폴더에서 다른 프로세스의 오래된 dvzip 스풀을 정리한다.
pub fn sweep_stale_spools(max_age: Duration) -> usize {
    sweep_spools_in(&std::env::temp_dir(), max_age)
}

fn sweep_spools_in(dir: &Path, max_age: Duration) -> usize {
    let Ok(entries) = std::fs::read_dir(dir) else { return 0 };
    let mut removed = 0;
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some((pid, suffix)) = name.to_str()
            .and_then(|s| s.strip_prefix("windrop-dvzip-"))
            .and_then(|s| s.strip_suffix(".tmp"))
            .and_then(|s| s.split_once('-')) else { continue };
        if suffix.is_empty() || !pid.bytes().all(|b| b.is_ascii_digit())
            || !pid.parse::<u32>().is_ok_and(|p| p != std::process::id()) {
            continue;
        }
        let Ok(meta) = entry.metadata() else { continue };
        if meta.is_file() && meta.modified().ok().and_then(|t| t.elapsed().ok()).is_some_and(|age| age > max_age)
            && std::fs::remove_file(entry.path()).is_ok() {
            removed += 1;
        }
    }
    removed
}

/// 파일들을 ODC cpio → dvzip으로 패킹해 임시 스풀 파일에 기록한다 (동기·블로킹).
fn pack_dvzip_spool(prepared: &PreparedFiles, cancel: Option<&AtomicBool>) -> io::Result<DvzipSpool> {
    static NEVER_CANCELLED: AtomicBool = AtomicBool::new(false);
    let cancel_bg = cancel.unwrap_or(&NEVER_CANCELLED);
    let entries_bg = &prepared.entries;
    let transfer_id_bg = &prepared.transfer_id;

    // 128 KiB 블록 단위로 즉시 zlib 압축해 임시 스풀 파일에 기록 (대용량 전송 시 2배 RAM 점유 방지).
    {
        const MAX_ODC_SIZE: u64 = 0o77_777_777_777;
        const DVZIP_BLOCK: usize = 128 * 1024;
        let stamp = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        // 전송별 고유 이름(TransferID 포함): 동시 전송끼리 충돌하지 않고, 실패·취소 시 drop으로 지워진다.
        let spool_path = std::env::temp_dir()
            .join(format!("windrop-dvzip-{}-{transfer_id_bg}-{stamp}.tmp", std::process::id()));
        // `create_new`: temp 디렉터리에 미리 심어 둔 파일·링크를 따라가지 않는다.
        let out_file =
            std::fs::OpenOptions::new().read(true).write(true).create_new(true).open(&spool_path)?;
        // 한 바이트도 쓰기 전에 (실패할 수 있는 핸들 복제 없이) 곧바로 감싼다:
        // 이후 쓰기·flush·되감기·취소 어느 지점에서 반환해도 drop이 스풀 파일을 지운다.
        let mut spool = DvzipSpool { file: out_file, path: spool_path, compressed_len: 0 };
        let mut total_written = 0u64;
        let mut block_len = 0;
        // 길이 필드와 압축 데이터를 한 번에 쓰고 다음 블록에서 압축기와 버퍼를 재사용한다.
        let mut frame = Vec::with_capacity(DVZIP_BLOCK + DVZIP_BLOCK / 256 + 4);
        frame.resize(4, 0);
        let mut encoder = ZlibEncoder::new(frame, Compression::fast());

        let flush_block = |encoder: &mut ZlibEncoder<Vec<u8>>, out: &mut std::fs::File, written: &mut u64| -> io::Result<()> {
            encoder.try_finish()?;
            let mut frame = std::mem::take(encoder.get_mut());
            let payload_len = (frame.len() - 4) as u32;
            frame[..4].copy_from_slice(&payload_len.to_be_bytes());
            out.write_all(&frame)?;
            *written += frame.len() as u64;
            frame.truncate(4);
            encoder.reset(frame)?;
            Ok(())
        };

        let mut push_cpio = |mut data: &[u8], out: &mut std::fs::File, written: &mut u64| -> io::Result<()> {
            while !data.is_empty() {
                let space = DVZIP_BLOCK - block_len;
                let take = data.len().min(space);
                encoder.write_all(&data[..take])?;
                block_len += take;
                data = &data[take..];
                if block_len == DVZIP_BLOCK {
                    flush_block(&mut encoder, out, written)?;
                    block_len = 0;
                }
            }
            Ok(())
        };

        let dir_mtime = entries_bg.first().map(|e| e.mtime).unwrap_or(0);
        push_cpio(&odc_header(1, 0o040755, dir_mtime, ".", 0), &mut spool.file, &mut total_written)?;
        let mut buf = vec![0u8; DVZIP_BLOCK];
        for (idx, entry) in entries_bg.iter().enumerate() {
            if cancel_bg.load(Ordering::Acquire) {
                return Err(io::Error::new(io::ErrorKind::Interrupted, "Transfer cancelled"));
            }
            if entry.size > MAX_ODC_SIZE {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    format!("File exceeds 8 GiB AirDrop cpio limit: {}", entry.name),
                ));
            }
            let hdr = odc_header((idx + 2) as u32, 0o100644, entry.mtime, &entry.bom_path, entry.size);
            push_cpio(&hdr, &mut spool.file, &mut total_written)?;
            let mut file = std::fs::File::open(&entry.path)?;
            let mut remaining = entry.size;
            while remaining > 0 {
                if cancel_bg.load(Ordering::Acquire) {
                    return Err(io::Error::new(io::ErrorKind::Interrupted, "Transfer cancelled"));
                }
                let want = remaining.min(buf.len() as u64) as usize;
                // 실제 EINTR은 재시도한다: 이 함수가 내는 `Interrupted`는 취소만 뜻한다.
                let n = match file.read(&mut buf[..want]) {
                    Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
                    other => other?,
                };
                if n == 0 {
                    return Err(io::Error::new(
                        io::ErrorKind::UnexpectedEof,
                        format!("File shrank while packing: {}", entry.name),
                    ));
                }
                push_cpio(&buf[..n], &mut spool.file, &mut total_written)?;
                remaining -= n as u64;
            }
        }
        push_cpio(&odc_header(0, 0, 0, "TRAILER!!!", 0), &mut spool.file, &mut total_written)?;
        if block_len != 0 {
            flush_block(&mut encoder, &mut spool.file, &mut total_written)?;
        }
        spool.file.flush()?;
        // 업로드가 스풀을 처음부터 읽도록 되감는다.
        spool.file.rewind()?;
        spool.compressed_len = total_written;
        Ok(spool)
    }
}

/// `/Upload`용 dvzip 스풀을 미리 만든다 (동기·블로킹: async 문맥에서는 `spawn_blocking`으로 호출).
/// `/Ask` 전에 호출해 두면 상대가 수락한 뒤 패킹 때문에 `/Upload` 시작이 늦어지지 않는다.
pub fn build_dvzip_spool(prepared: &PreparedFiles) -> crate::Result<DvzipSpool> {
    Ok(pack_dvzip_spool(prepared, None)?)
}

/// [`build_dvzip_spool`]과 같되, 패킹 도중 `cancel`이 설정되면 `Interrupted` 오류로 중단한다.
pub fn build_dvzip_spool_with_cancel(prepared: &PreparedFiles, cancel: &AtomicBool) -> crate::Result<DvzipSpool> {
    Ok(pack_dvzip_spool(prepared, Some(cancel))?)
}

/// 2단계: `ask()`가 반환한 동일 `keep-alive` 연결로 `TransferID` + `TotalBytes` + zlib 압축 `application/x-dvzip`를 전송한다.
/// 스풀을 여기서 만들므로 수락 후 패킹 시간만큼 `/Upload`가 늦게 시작된다. 지연을 없애려면
/// `/Ask` 전에 [`build_dvzip_spool`]로 스풀을 만들고 [`upload_dvzip_spool`]을 호출한다.
pub async fn upload_dvzip<S, FProgress>(
    conn: HttpConn<S>,
    peer: &PeerInfo,
    prepared: &PreparedFiles,
    cancel: Arc<AtomicBool>,
    on_progress: FProgress,
) -> crate::Result<usize>
where
    S: AsyncRead + AsyncWrite + Unpin,
    FProgress: FnMut(SendProgress),
{
    let spool = build_spool_blocking(prepared, &cancel).await?;
    upload_dvzip_spool(conn, peer, prepared, spool, cancel, on_progress).await
}

/// async 문맥에서 [`build_dvzip_spool_with_cancel`]을 `spawn_blocking`으로 실행한다.
/// 패킹 중 취소(`Interrupted`)는 [`crate::Error::Cancelled`]로 바꿔 돌려주며, 이때 스풀 파일은 이미 지워져 있다.
async fn build_spool_blocking(prepared: &PreparedFiles, cancel: &Arc<AtomicBool>) -> crate::Result<DvzipSpool> {
    let prepared_bg = prepared.clone();
    let cancel_bg = Arc::clone(cancel);
    let built = tokio::task::spawn_blocking(move || build_dvzip_spool_with_cancel(&prepared_bg, &cancel_bg))
        .await
        .map_err(|e| crate::Error::Http(format!("Packer join error: {e}")))?;
    match built {
        Err(crate::Error::Io(e)) if e.kind() == io::ErrorKind::Interrupted => Err(crate::Error::Cancelled),
        other => other,
    }
}

/// 미리 만들어 둔 [`DvzipSpool`]을 `ask()`가 반환한 연결로 `/Upload`한다.
/// 스풀은 이 함수가 끝나면(성공·실패·취소 모두) 삭제된다.
pub async fn upload_dvzip_spool<S, F>(
    conn: HttpConn<S>,
    peer: &PeerInfo,
    prepared: &PreparedFiles,
    spool: DvzipSpool,
    cancel: Arc<AtomicBool>,
    on_progress: F,
) -> crate::Result<usize>
where
    S: AsyncRead + AsyncWrite + Unpin,
    F: FnMut(SendProgress),
{
    // 이 API는 Notify가 없으므로 플래그는 청크마다 확인하고, 멈춘 I/O는 제한 시간으로 끊는다.
    upload_spool_with_notify(conn, peer, prepared, spool, &cancel, &Notify::new(), on_progress).await
}

// 수신 로그와 같은 기준으로 전송한 dvzip 바이트 수와 시작 이후 평균 속도를 계산한다.
fn send_log_sample(sent: u64, total: u64, elapsed: Duration, last: &mut (u64, Duration)) -> Option<(f64, f64)> {
    const MIB: u64 = 1024 * 1024;
    if sent < total && sent - last.0 < MIB && elapsed - last.1 < Duration::from_secs(2) {
        return None;
    }
    *last = (sent, elapsed);
    Some((sent as f64 / MIB as f64, sent as f64 / 1024.0 / elapsed.as_secs_f64().max(0.001)))
}

/// [`upload_dvzip_spool`]과 같되, `/Upload`의 모든 네트워크 I/O를 취소 알림(`notify`)·[`UPLOAD_IO_TIMEOUT`]과 경합시킨다.
async fn upload_spool_with_notify<S, F>(
    mut conn: HttpConn<S>,
    peer: &PeerInfo,
    prepared: &PreparedFiles,
    spool: DvzipSpool,
    cancel: &AtomicBool,
    notify: &Notify,
    mut on_progress: F,
) -> crate::Result<usize>
where
    S: AsyncRead + AsyncWrite + Unpin,
    F: FnMut(SendProgress),
{
    let host = host_header(peer.ip, peer.port);
    let total_bytes = prepared.total_bytes;
    let file_count = prepared.count();
    let dvzip_len = spool.compressed_len;
    let total_dvzip = dvzip_len.max(1);
    let total_str = dvzip_len.to_string();
    log::info!(
        "Starting /Upload (dvzip+TransferID={}) to {} ({file_count} file(s), raw={total_bytes}B, dvzip={dvzip_len}B)",
        prepared.transfer_id,
        peer.ip
    );
    guarded(
        cancel,
        notify,
        UPLOAD_IO_TIMEOUT,
        "/Upload request head",
        conn.write_chunked_request_head(
            "POST",
            "/Upload",
            &host,
            "application/x-dvzip",
            &[("TotalBytes", &total_str), ("TransferID", &prepared.transfer_id)],
        ),
    )
    .await?;

    let started = Instant::now();
    let mut samples: VecDeque<(Instant, u64)> = VecDeque::new();
    samples.push_back((started, 0));
    let mut last_report = started;
    let mut last_log = (0, Duration::ZERO);
    let mut sent_dvzip = 0u64;

    let mut last_kbps = 0.0;
    // 스풀 핸들을 복제해 처음부터 읽는다 (복제본은 파일 위치를 공유하므로 명시적으로 되감는다).
    let mut spool_reader = spool.file.try_clone()?;
    io::Seek::seek(&mut spool_reader, io::SeekFrom::Start(0))?;
    let mut reader = tokio::fs::File::from_std(spool_reader);
    let mut frame = vec![0; crate::http::UPLOAD_FRAME];
    while sent_dvzip < dvzip_len {
        if cancel.load(Ordering::Acquire) {
            return Err(crate::Error::Cancelled);
        }
        let n = (dvzip_len - sent_dvzip).min(crate::http::UPLOAD_PAYLOAD as u64) as usize;
        guarded(cancel, notify, UPLOAD_IO_TIMEOUT, "/Upload chunk",
            conn.write_upload_chunk(&mut reader, &mut frame, n)).await?;
        sent_dvzip += n as u64;
        let now = Instant::now();
        if let Some((mb, kbps)) = send_log_sample(sent_dvzip, dvzip_len, now.duration_since(started), &mut last_log) {
            log::info!("Send progress: {:.2} MB ({:.0} KB/s)", mb, kbps);
        }
        if now.duration_since(last_report) >= Duration::from_millis(120) || sent_dvzip >= total_dvzip {
            let est_raw = ((sent_dvzip as u128 * total_bytes as u128) / total_dvzip as u128) as u64;
            samples.push_back((now, est_raw));
            while samples.len() > 2 && now.duration_since(samples[0].0) > SPEED_WINDOW {
                samples.pop_front();
            }
            let (t0, b0) = samples.front().copied().unwrap_or((started, 0));
            let dt = now.duration_since(t0).as_secs_f64();
            let kbps = if dt > 0.05 { est_raw.saturating_sub(b0) as f64 / 1024.0 / dt } else { 0.0 };
            last_kbps = kbps;
            on_progress(SendProgress { sent_bytes: est_raw.min(total_bytes), total_bytes, kbps });
            last_report = now;
        }
    }
    guarded(cancel, notify, UPLOAD_IO_TIMEOUT, "/Upload terminating chunk", conn.finish_chunked()).await?;
    on_progress(SendProgress { sent_bytes: total_bytes, total_bytes, kbps: last_kbps });
    log::info!("/Upload (dvzip) body + 0-chunk sent ({dvzip_len}B), waiting for HTTP 200...");
    let upload_resp = guarded(cancel, notify, UPLOAD_IO_TIMEOUT, "/Upload response", conn.read_response()).await?;
    log::info!("/Upload (dvzip) final response from {}: HTTP {}", peer.ip, upload_resp.status);
    if upload_resp.status != 200 {
        return Err(crate::Error::Http(format!("/Upload failed with HTTP {}", upload_resp.status)));
    }
    guarded(
        cancel,
        notify,
        UPLOAD_IO_TIMEOUT,
        "/Upload response body",
        conn.read_response_body_allow_empty_keepalive(&upload_resp, MAX_RESPONSE_BODY),
    )
    .await?;
    Ok(file_count)
}

/// 단일 연결(테스트용)에서 `/Ask` → `/Upload`(dvzip)를 연속 수행한다.
pub async fn send_files<S, FAccepted, FProgress>(
    stream: S,
    peer: &PeerInfo,
    sender: &SenderIdentity,
    paths: &[PathBuf],
    cancel: Arc<AtomicBool>,
    mut on_accepted: FAccepted,
    on_progress: FProgress,
) -> crate::Result<usize>
where
    S: AsyncRead + AsyncWrite + Unpin,
    FAccepted: FnMut(u64),
    FProgress: FnMut(SendProgress),
{
    let prepared = prepare_files(paths, None)?;
    // 스풀은 항상 `/Ask` 전에 만든다: 수락 직후 패킹 지연 없이 `/Upload`를 시작한다.
    let spool = build_spool_blocking(&prepared, &cancel).await?;
    let conn = ask(stream, peer, sender, &prepared, &cancel).await?;
    on_accepted(prepared.total_bytes);
    upload_dvzip_spool(conn, peer, &prepared, spool, cancel, on_progress).await
}

/// TLS 연결 전에 호출할 수 있는 비동기 dvzip 스풀 생성기.
/// 대용량 파일 압축 중 수신 측 유휴 헤더 타임아웃(15초)에 걸리지 않도록 연결 전 미리 압축한다.
pub async fn build_spool_async(prepared: &PreparedFiles, cancel: &Arc<AtomicBool>) -> crate::Result<DvzipSpool> {
    build_spool_blocking(prepared, cancel).await
}

/// 미리 만들어 둔 [`DvzipSpool`]과 인증서 지문 검증을 사용해 `/Ask` → `/Upload`를 수행한다.
///
/// 순서: ① TLS 리프 인증서 지문 검증 → ② `on_waiting_accept()` → ③ `/Ask` → ④ `/Upload`.
#[allow(clippy::too_many_arguments)]
pub async fn send_files_tls_with_spool<S: AsyncRead + AsyncWrite + Unpin>(
    stream: tokio_rustls::client::TlsStream<S>,
    peer: &PeerInfo,
    sender: &SenderIdentity,
    prepared: &PreparedFiles,
    spool: DvzipSpool,
    cancel: Arc<AtomicBool>,
    cancel_notify: Arc<Notify>,
    on_waiting_accept: impl FnOnce(),
    on_progress: impl FnMut(SendProgress),
) -> crate::Result<Duration> {
    verify_peer_cert(peer.cert_sha256, crate::tls::peer_cert_sha256(stream.get_ref().1))?;
    if cancel.load(Ordering::Acquire) {
        return Err(crate::Error::Cancelled);
    }
    on_waiting_accept();
    let conn = ask_with_notify(stream, peer, sender, prepared, &cancel, &cancel_notify).await?;
    let started = Instant::now();
    upload_spool_with_notify(conn, peer, prepared, spool, &cancel, &cancel_notify, on_progress).await?;
    Ok(started.elapsed())
}

/// 탐색 때 고정한 인증서 지문을 확인한 TLS 연결로 `/Ask` → `/Upload`(dvzip)를 수행한다.
///
/// 순서: ① TLS 리프 인증서 지문 검증 → ② dvzip 스풀 생성 → ③ `on_waiting_accept()` → ④ `/Ask` → ⑤ `/Upload`.
/// `cancel`을 세우고 `cancel_notify.notify_waiters()`를 호출하면 어느 단계에서든 즉시
/// [`crate::Error::Cancelled`]로 끝나며 스풀 파일은 삭제된다. 멈춘 I/O는
/// [`ASK_RESPONSE_TIMEOUT`]·[`UPLOAD_IO_TIMEOUT`] 뒤 `TimedOut` 오류가 된다.
#[allow(clippy::too_many_arguments)]
pub async fn send_files_tls<S: AsyncRead + AsyncWrite + Unpin>(
    stream: tokio_rustls::client::TlsStream<S>,
    peer: &PeerInfo,
    sender: &SenderIdentity,
    prepared: &PreparedFiles,
    cancel: Arc<AtomicBool>,
    cancel_notify: Arc<Notify>,
    on_waiting_accept: impl FnOnce(),
    on_progress: impl FnMut(SendProgress),
) -> crate::Result<()> {
    // 스풀 생성이나 `/Ask`로 파일 메타데이터를 내보내기 전에 상대 신원부터 확인한다.
    verify_peer_cert(peer.cert_sha256, crate::tls::peer_cert_sha256(stream.get_ref().1))?;
    send_prepared(stream, peer, sender, prepared, &cancel, &cancel_notify, on_waiting_accept, on_progress).await
}

/// [`send_files_tls`]의 전송 본체 (신원 검증 이후 단계). 스트림 종류와 무관하다.
#[allow(clippy::too_many_arguments)]
async fn send_prepared<S: AsyncRead + AsyncWrite + Unpin>(
    stream: S,
    peer: &PeerInfo,
    sender: &SenderIdentity,
    prepared: &PreparedFiles,
    cancel: &Arc<AtomicBool>,
    notify: &Notify,
    on_waiting_accept: impl FnOnce(),
    on_progress: impl FnMut(SendProgress),
) -> crate::Result<()> {
    // 여기서 만든 스풀은 이후 어느 경로로 반환하든 drop되어 임시 파일이 지워진다.
    let spool = build_spool_blocking(prepared, cancel).await?;
    if cancel.load(Ordering::Acquire) {
        return Err(crate::Error::Cancelled);
    }
    on_waiting_accept();
    let conn = ask_with_notify(stream, peer, sender, prepared, cancel, notify).await?;
    upload_spool_with_notify(conn, peer, prepared, spool, cancel, notify, on_progress).await?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::AsyncWriteExt;

    #[test]
    fn send_log_uses_dvzip_bytes_and_cumulative_speed_at_size_time_and_finish() {
        const MIB: u64 = 1024 * 1024;
        let mut last = (0, Duration::ZERO);
        let mut sample = |sent, ms| send_log_sample(sent, 2 * MIB, Duration::from_millis(ms), &mut last);
        assert_eq!(sample(MIB - 1, 499), None);
        assert_eq!(sample(MIB, 500), Some((1.0, 2048.0)));
        assert_eq!(sample(MIB + 1, 2499), None);
        assert_eq!(sample(MIB + MIB / 4, 2500), Some((1.25, 512.0)));
        assert_eq!(sample(2 * MIB - 1, 3999), None);
        assert_eq!(sample(2 * MIB, 4000), Some((2.0, 512.0)));
    }

    #[test]
    fn send_log_covers_short_uploads_with_a_finite_rate() {
        let mut last = (0, Duration::ZERO);
        let (_, kbps) = send_log_sample(1024, 1024, Duration::ZERO, &mut last).unwrap();
        assert_eq!(kbps, 1000.0);
    }

    fn peer() -> PeerInfo {
        PeerInfo {
            id: "aabbccddeeff".into(),
            ip: Ipv6Addr::LOCALHOST,
            port: 8770,
            computer_name: None,
            model_name: None,
            discoverable: true,
            cert_sha256: None,
        }
    }

    /// 이름·모델이 비어 있고 `id`가 한글·일본어·이모지여도 문자 경계 패닉 없이 앞 6글자를 쓴다.
    #[test]
    fn display_name_falls_back_to_char_safe_short_id() {
        for (id, want) in [
            ("민수의아이폰입니다", "iPhone (민수의아이폰)"),
            ("アイフォーンです", "iPhone (アイフォーン)"),
            ("📱📱📱📱📱📱📱", "iPhone (📱📱📱📱📱📱)"),
            ("ab", "iPhone (ab)"),
            ("", "iPhone ()"),
        ] {
            let p = PeerInfo { id: id.into(), computer_name: Some(String::new()), model_name: Some("  ".into()), ..peer() };
            assert_eq!(p.display_name(), want);
        }
    }

    #[test]
    fn sweep_removes_only_old_spools_from_other_pids() {
        let dir = tempfile::tempdir().unwrap();
        let pid = std::process::id();
        let other = pid.wrapping_add(1);
        let old = SystemTime::now() - Duration::from_secs(7200);
        for (name, stale) in [
            (format!("windrop-dvzip-{other}-old.tmp"), true),
            (format!("windrop-dvzip-{other}-fresh.tmp"), false),
            (format!("windrop-dvzip-{pid}-own.tmp"), true),
            ("windrop-dvzip-other-invalid.tmp".into(), true),
        ] {
            let file = std::fs::File::create(dir.path().join(name)).unwrap();
            if stale { file.set_modified(old).unwrap(); }
        }
        assert_eq!(sweep_spools_in(dir.path(), Duration::from_secs(3600)), 1);
        assert!(!dir.path().join(format!("windrop-dvzip-{other}-old.tmp")).exists());
        assert!(dir.path().join(format!("windrop-dvzip-{other}-fresh.tmp")).is_file());
        assert!(dir.path().join(format!("windrop-dvzip-{pid}-own.tmp")).is_file());
    }

    /// 스풀은 `/Ask`와 무관하게 미리 만들 수 있고, drop 시 임시 파일이 지워진다.
    #[test]
    fn dvzip_spool_is_prebuilt_and_removed_on_drop() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.bin");
        std::fs::write(&path, vec![3u8; 10_000]).unwrap();
        let prepared = prepare_files(&[path], None).unwrap();
        let spool = build_dvzip_spool(&prepared).unwrap();
        assert!(spool.compressed_len() > 0);
        assert_eq!(std::fs::metadata(spool.path()).unwrap().len(), spool.compressed_len());
        assert_eq!(spool_files(&prepared.transfer_id), 1);
        drop(spool);
        assert_eq!(spool_files(&prepared.transfer_id), 0, "임시 스풀 파일이 남음");
    }

    /// 이 전송(TransferID)의 임시 스풀 파일이 temp 디렉터리에 몇 개 남아 있는지 센다.
    fn spool_files(transfer_id: &str) -> usize {
        std::fs::read_dir(std::env::temp_dir())
            .unwrap()
            .filter_map(Result::ok)
            .filter(|e| e.file_name().to_string_lossy().contains(transfer_id))
            .count()
    }

    fn sender() -> SenderIdentity {
        SenderIdentity { sender_id: "112233445566".into(), computer_name: "Alex PC".into(), model_name: "WinDrop".into() }
    }

    #[tokio::test]
    async fn upload_body_fills_tls_records_under_backpressure() {
        use tokio::io::AsyncReadExt;
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("source");
        std::fs::write(&path, b"sample").unwrap();
        let prepared = prepare_files(&[path], None).unwrap();
        let mut spool = build_dvzip_spool(&prepared).unwrap();
        // Exercise four complete HTTP frames and a 13-byte tail, independent of compression.
        spool.compressed_len = 4 * (65536 - 8) + 13;
        spool.file.set_len(spool.compressed_len).unwrap();

        let id = crate::tls::generate_self_signed("test").unwrap();
        let acceptor = crate::tls::acceptor(&id).unwrap();
        let connector = crate::tls::connector(&id).unwrap();
        let (client, server) = tokio::io::duplex(2048);
        let (client, server) = tokio::join!(
            connector.connect("test".try_into().unwrap(), client),
            acceptor.accept(server),
        );
        let mut server = server.unwrap();
        assert_eq!(server.get_ref().1.protocol_version(), Some(rustls::ProtocolVersion::TLSv1_3));
        server.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\n\r\n").await.unwrap();
        server.flush().await.unwrap();
        let (mut wire, _) = server.into_inner();
        let capture = async {
            let mut bytes = Vec::new();
            wire.read_to_end(&mut bytes).await.unwrap();
            let mut records = Vec::new();
            let mut rest = bytes.as_slice();
            while !rest.is_empty() {
                assert_eq!(rest[0], 23);
                let len = u16::from_be_bytes([rest[3], rest[4]]) as usize;
                records.push(len - 17); // TLS 1.3 content type + 16-byte AEAD tag
                rest = &rest[5 + len..];
            }
            records
        };
        let endpoint = peer();
        let upload = upload_dvzip_spool(HttpConn::new(client.unwrap()), &endpoint, &prepared, spool,
            Arc::new(AtomicBool::new(false)), |_| {});
        let (sent, records) = tokio::join!(upload, capture);
        assert_eq!(sent.unwrap(), 1);
        assert_eq!(records.len(), 19, "{records:?}"); // request head, 16 full records, tail, terminator
        assert_eq!(&records[1..17], &[16384; 16]);
        assert_eq!(&records[17..], &[18, 5]); // d\r\n + 13 bytes + \r\n
    }

    #[tokio::test]
    async fn discover_requires_a_plist_dictionary_and_a_nonblank_name_to_be_discoverable() {
        let mut hidden = plist::Dictionary::new();
        hidden.insert("ReceiverComputerName".into(), plist::Value::String(" ".into()));
        for (body, valid) in [(b"invalid".to_vec(), false), (encode_plist(hidden).unwrap(), true)] {
            let (stream, peer_end) = tokio::io::duplex(4096);
            let mut responder = HttpConn::new(peer_end);
            responder.write_response(200, None, &body, true).await.unwrap();
            let result = discover(stream, "peer".into(), Ipv6Addr::LOCALHOST, 8770).await;
            if valid {
                assert!(!result.unwrap().discoverable);
            } else {
                assert!(matches!(result, Err(crate::Error::Http(_))));
            }
        }
    }

    #[tokio::test]
    async fn ask_accepts_an_empty_ack_and_rejects_a_malformed_plist() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("sample.txt");
        std::fs::write(&path, b"test").unwrap();
        let prepared = prepare_files(&[path], None).unwrap();
        for (body, valid) in [(b"".as_slice(), true), (b"invalid", false)] {
            let (stream, peer_end) = tokio::io::duplex(4096);
            let mut responder = HttpConn::new(peer_end);
            responder.write_response(200, None, body, true).await.unwrap();
            let result = ask(stream, &peer(), &sender(), &prepared, &AtomicBool::new(false)).await;
            assert_eq!(result.is_ok(), valid);
        }
    }

    #[tokio::test]
    async fn upload_fails_if_the_final_200_has_invalid_framing() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("sample.txt");
        std::fs::write(&path, b"test").unwrap();
        let prepared = prepare_files(&[path], None).unwrap();
        let spool = build_dvzip_spool(&prepared).unwrap();
        let (stream, mut peer_end) = tokio::io::duplex(4096);
        peer_end.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: unknown\r\n\r\n").await.unwrap();
        let result = upload_dvzip_spool(HttpConn::new(stream), &peer(), &prepared, spool, Arc::new(AtomicBool::new(false)), |_| {}).await;
        assert!(matches!(result, Err(crate::Error::Io(e)) if e.kind() == io::ErrorKind::InvalidData));
    }

    /// 고정 지문이 없거나, 상대 인증서가 없거나, 지문이 다르면 `PeerIdentityChanged`로 거부한다.
    #[test]
    fn verify_peer_cert_rejects_missing_and_mismatched_fingerprints() {
        let (a, b) = ([0xAAu8; 32], [0xBBu8; 32]);
        for (expected, actual) in [(None, Some(a)), (None, None), (Some(a), None), (Some(a), Some(b))] {
            let res = verify_peer_cert(expected, actual);
            assert!(matches!(res, Err(crate::Error::PeerIdentityChanged)), "{expected:?} vs {actual:?}: {res:?}");
        }
        assert!(matches!(verify_peer_cert(Some(a), Some(a)), Ok(())));
    }

    /// 상대가 `/Ask`에 응답하지 않는 동안 취소하면(플래그 + `notify_waiters`) 제한 시간을 기다리지 않고
    /// 즉시 `Cancelled`로 끝나며, `/Ask` 전에 만들어 둔 스풀 파일도 지워진다.
    #[tokio::test]
    async fn cancel_notify_immediately_aborts_stalled_ask_and_removes_spool() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.bin");
        std::fs::write(&path, vec![5u8; 10_000]).unwrap();
        let prepared = prepare_files(&[path], None).unwrap();
        let (stream, mut peer_end) = tokio::io::duplex(64 * 1024);
        let cancel = Arc::new(AtomicBool::new(false));
        let notify = Arc::new(Notify::new());
        let (waiting_tx, waiting_rx) = tokio::sync::oneshot::channel::<usize>();

        let (prepared_bg, cancel_bg, notify_bg) = (prepared.clone(), cancel.clone(), notify.clone());
        let task = tokio::spawn(async move {
            let transfer_id = prepared_bg.transfer_id.clone();
            let on_waiting = move || {
                let _ = waiting_tx.send(spool_files(&transfer_id));
            };
            send_prepared(stream, &peer(), &sender(), &prepared_bg, &cancel_bg, &notify_bg, on_waiting, |_| {}).await
        });

        // 스풀은 `/Ask`를 보내기 전(`on_waiting_accept` 시점)에 이미 만들어져 있다.
        assert_eq!(waiting_rx.await.unwrap(), 1, "스풀이 /Ask 전에 만들어지지 않음");
        // 상대는 `/Ask` 요청을 받기만 하고 응답하지 않는다.
        let mut received = Vec::new();
        while !received.windows(4).any(|w| w == b"\r\n\r\n") {
            let n = tokio::io::AsyncReadExt::read_buf(&mut peer_end, &mut received).await.unwrap();
            assert!(n > 0, "/Ask 요청 전에 연결이 닫힘");
        }
        assert!(received.starts_with(b"POST /Ask "));

        let cancelled_at = Instant::now();
        cancel.store(true, Ordering::Release);
        notify.notify_waiters();
        let res = tokio::time::timeout(Duration::from_secs(1), task).await.expect("취소 후 1초 안에 끝나지 않음").unwrap();
        assert!(matches!(res, Err(crate::Error::Cancelled)), "{res:?}");
        assert!(cancelled_at.elapsed() < Duration::from_secs(1));
        assert_eq!(spool_files(&prepared.transfer_id), 0, "임시 스풀 파일이 남음");
    }

    /// 취소 알림 없이 상대가 `/Ask`에 끝내 응답하지 않으면 `ASK_RESPONSE_TIMEOUT` 뒤 `TimedOut`으로 끝난다.
    #[tokio::test(start_paused = true)]
    async fn stalled_ask_times_out_after_ask_response_timeout() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("a.bin");
        std::fs::write(&path, b"data").unwrap();
        let prepared = prepare_files(&[path], None).unwrap();
        let (stream, _peer_end) = tokio::io::duplex(64 * 1024);
        let started = tokio::time::Instant::now();
        let Err(err) = ask(stream, &peer(), &sender(), &prepared, &AtomicBool::new(false)).await else {
            panic!("응답 없는 /Ask가 성공함");
        };
        assert!(matches!(&err, crate::Error::Io(e) if e.kind() == io::ErrorKind::TimedOut), "{err:?}");
        assert!(started.elapsed() >= ASK_RESPONSE_TIMEOUT);
    }

    /// 패킹 단계(네트워크 전송 이전)에서 실패해야 하는 업로드를 실행해 오류를 돌려준다.
    async fn upload_err(prepared: &PreparedFiles) -> crate::Error {
        let (stream, _peer_end) = tokio::io::duplex(1024);
        upload_dvzip(HttpConn::new(stream), &peer(), prepared, Arc::new(AtomicBool::new(false)), |_| {})
            .await
            .unwrap_err()
    }

    /// ODC cpio 크기 필드(8진수 11자리)에 담을 수 없는 8 GiB 이상 파일은 전송 전에 거부된다.
    #[tokio::test]
    async fn file_of_8_gib_or_more_is_rejected_and_spool_removed() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("big.bin");
        std::fs::write(&path, b"tiny").unwrap();
        let mut prepared = prepare_files(&[path], None).unwrap();
        prepared.entries[0].size = 8 * 1024 * 1024 * 1024; // 선언 크기만 8 GiB
        let err = upload_err(&prepared).await;
        assert!(matches!(&err, crate::Error::Io(e) if e.kind() == io::ErrorKind::InvalidInput), "{err:?}");
        assert_eq!(spool_files(&prepared.transfer_id), 0, "임시 스풀 파일이 남음");
    }

    /// 준비(`prepare_files`) 이후 파일이 줄어들면 잘린 아카이브를 보내지 않고 오류로 끝낸다.
    #[tokio::test]
    async fn file_shrunk_after_prepare_is_an_error_and_spool_removed() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("shrink.bin");
        std::fs::write(&path, vec![7u8; 4096]).unwrap();
        let prepared = prepare_files(std::slice::from_ref(&path), None).unwrap();
        std::fs::write(&path, b"short").unwrap();
        let err = upload_err(&prepared).await;
        assert!(matches!(&err, crate::Error::Io(e) if e.kind() == io::ErrorKind::UnexpectedEof), "{err:?}");
        assert_eq!(spool_files(&prepared.transfer_id), 0, "임시 스풀 파일이 남음");
    }
}
