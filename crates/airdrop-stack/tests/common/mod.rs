//! 통합 테스트 공통 헬퍼 (메모리 내 HTTP 클라이언트, plist/gzip 생성기).
#![allow(dead_code)]

use std::io::{self, Write};
use std::path::Path;
use std::time::Duration;

use airdrop_stack::{AskDecision, PendingAsk, ReceiverConfig};
use plist::{Dictionary, Value};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::sync::mpsc;

pub fn plenty(_: &Path) -> io::Result<u64> {
    Ok(u64::MAX / 2)
}

pub fn config(dir: &Path) -> ReceiverConfig {
    let mut c = ReceiverConfig::new("AG-PC", dir);
    c.disk_space = plenty;
    c.limits.disk_reserve_bytes = 0;
    c.ask_timeout = Duration::from_secs(5);
    c
}

pub fn plist_bytes(d: Dictionary) -> Vec<u8> {
    let mut out = Vec::new();
    plist::to_writer_binary(&mut out, &Value::Dictionary(d)).unwrap();
    out
}

pub fn ask_body(file: &str) -> Vec<u8> {
    ask_body_files(&[(file, false)])
}

/// `(FileName, FileIsDirectory)` 목록을 선언하는 Ask 본문.
pub fn ask_body_files(files: &[(&str, bool)]) -> Vec<u8> {
    let files = files
        .iter()
        .map(|(name, is_dir)| {
            let mut f = Dictionary::new();
            f.insert("FileName".into(), Value::String((*name).into()));
            f.insert("FileType".into(), Value::String(if *is_dir { "public.folder" } else { "public.jpeg" }.into()));
            f.insert("FileIsDirectory".into(), Value::Boolean(*is_dir));
            Value::Dictionary(f)
        })
        .collect();
    let mut d = Dictionary::new();
    d.insert("SenderComputerName".into(), Value::String("iPhone".into()));
    d.insert("SenderModelName".into(), Value::String("iPhone15,2".into()));
    d.insert("SenderID".into(), Value::String("abcdef123456".into()));
    d.insert("BundleID".into(), Value::String("com.apple.mobileslideshow".into()));
    d.insert("Files".into(), Value::Array(files));
    plist_bytes(d)
}

pub fn gzip(data: &[u8]) -> Vec<u8> {
    let mut enc = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
    enc.write_all(data).unwrap();
    enc.finish().unwrap()
}

/// `Content-Length` 본문 요청.
pub fn request(method: &str, path: &str, body: &[u8]) -> Vec<u8> {
    let mut r = format!(
        "{method} {path} HTTP/1.1\r\nHost: ag-pc.local:8770\r\nContent-Type: application/octet-stream\r\nContent-Length: {}\r\n\r\n",
        body.len()
    )
    .into_bytes();
    r.extend_from_slice(body);
    r
}

/// `Transfer-Encoding: chunked` 본문 요청 (iOS Upload 형식).
pub fn chunked_request(method: &str, path: &str, body: &[u8], chunk: usize) -> Vec<u8> {
    let mut r = format!(
        "{method} {path} HTTP/1.1\r\nHost: ag-pc.local:8770\r\nContent-Type: application/x-cpio\r\nTransfer-Encoding: chunked\r\n\r\n"
    )
    .into_bytes();
    for c in body.chunks(chunk) {
        r.extend_from_slice(format!("{:x}\r\n", c.len()).as_bytes());
        r.extend_from_slice(c);
        r.extend_from_slice(b"\r\n");
    }
    r.extend_from_slice(b"0\r\n\r\n");
    r
}

/// 완성된 응답이면 `(status, body)`를 반환한다.
pub fn parse_response(buf: &[u8]) -> Option<(u16, Vec<u8>)> {
    let end = buf.windows(4).position(|w| w == b"\r\n\r\n")?;
    let head = std::str::from_utf8(&buf[..end]).unwrap();
    let status: u16 = head.split(' ').nth(1).unwrap().parse().unwrap();
    let len: usize = head
        .split("\r\n")
        .filter_map(|l| l.split_once(':'))
        .find(|(k, _)| k.eq_ignore_ascii_case("content-length"))
        .map(|(_, v)| v.trim().parse().unwrap())
        .unwrap_or(0);
    let body = buf.get(end + 4..end + 4 + len)?;
    Some((status, body.to_vec()))
}

/// 요청을 보내고 응답 하나를 읽는다.
pub async fn roundtrip<S: AsyncRead + AsyncWrite + Unpin>(s: &mut S, req: &[u8]) -> (u16, Vec<u8>) {
    s.write_all(req).await.unwrap();
    s.flush().await.unwrap();
    read_response(s).await
}

/// 이미 보낸 요청에 대한 응답 하나를 읽는다.
pub async fn read_response<S: AsyncRead + Unpin>(s: &mut S) -> (u16, Vec<u8>) {
    let mut buf = Vec::new();
    let mut tmp = [0u8; 4096];
    loop {
        if let Some(r) = parse_response(&buf) {
            return r;
        }
        let n = s.read(&mut tmp).await.unwrap();
        assert!(n > 0, "응답 완료 전 연결 종료: {:?}", String::from_utf8_lossy(&buf));
        buf.extend_from_slice(&tmp[..n]);
    }
}

pub fn plist_dict(body: &[u8]) -> Dictionary {
    plist::from_bytes::<Value>(body).unwrap().into_dictionary().unwrap()
}

/// UI 역할: 들어오는 모든 Ask에 `decision`으로 응답한다.
pub fn spawn_ui(mut ask_rx: mpsc::Receiver<PendingAsk>, decision: AskDecision) -> tokio::task::JoinHandle<Vec<String>> {
    tokio::spawn(async move {
        let mut seen = Vec::new();
        while let Some(ask) = ask_rx.recv().await {
            seen.extend(ask.info.files.iter().map(|f| f.name.clone()));
            ask.respond(decision);
        }
        seen
    })
}
