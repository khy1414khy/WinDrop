//! `/Discover`, `/Ask`, `/Upload` 엔드포인트 메모리 내 테스트 (`tokio::io::duplex`).

mod common;

use std::net::IpAddr;
use std::sync::Arc;
use std::time::Duration;

use airdrop_stack::cpio::CpioWriter;
use airdrop_stack::{AirDropReceiver, AskDecision, ReceiverConfig, ReceiverEvent};
use common::*;
use plist::{Dictionary, Value};
use tokio::io::DuplexStream;

const BUF: usize = 4 * 1024 * 1024;

fn connect(receiver: &Arc<AirDropReceiver>) -> (DuplexStream, tokio::task::JoinHandle<airdrop_stack::Result<()>>) {
    let (client, server) = tokio::io::duplex(BUF);
    let receiver = receiver.clone();
    let task = tokio::spawn(async move { receiver.serve_connection(server).await });
    (client, task)
}

/// 피어 주소를 알려주는 연결 (Upload 권한이 피어 단위로 묶인다).
fn connect_from(
    receiver: &Arc<AirDropReceiver>,
    peer: &str,
) -> (DuplexStream, tokio::task::JoinHandle<airdrop_stack::Result<()>>) {
    let (client, server) = tokio::io::duplex(BUF);
    let receiver = receiver.clone();
    let peer: IpAddr = peer.parse().unwrap();
    let task = tokio::spawn(async move { receiver.serve_connection_from(server, Some(peer)).await });
    (client, task)
}

/// `files`(최상위 이름, 디렉터리 여부)를 선언한 Ask를 승인받아 Upload 권한을 얻는다.
async fn accepted_ask(client: &mut DuplexStream, files: &[(&str, bool)]) {
    let (status, body) = roundtrip(client, &request("POST", "/Ask", &ask_body_files(files))).await;
    assert_eq!(status, 200);
    assert_eq!(plist_dict(&body).get("ReceiverComputerName").and_then(Value::as_string), Some("AG-PC"));
}

#[tokio::test]
async fn discover_returns_receiver_plist() {
    let dir = tempfile::tempdir().unwrap();
    let (receiver, _ask_rx, _events) = AirDropReceiver::new(config(dir.path()));
    let (mut client, _task) = connect(&receiver);

    let mut d = Dictionary::new();
    d.insert("SenderRecordData".into(), Value::Data(vec![1, 2, 3]));
    let (status, body) = roundtrip(&mut client, &request("POST", "/Discover", &plist_bytes(d))).await;
    assert_eq!(status, 200);
    let dict = plist_dict(&body);
    assert_eq!(dict.get("ReceiverComputerName").and_then(Value::as_string), Some("AG-PC"));
    assert_eq!(dict.get("ReceiverModelName").and_then(Value::as_string), Some("Mac"));
    assert!(dict.get("ReceiverMediaCapabilities").and_then(Value::as_data).is_some());

    // 깨진 plist여도 "모든 사람" 모드에서는 동일하게 응답 (keep-alive 재사용)
    let (status, _) = roundtrip(&mut client, &request("POST", "/Discover", b"not a plist")).await;
    assert_eq!(status, 200);

    let (status, _) = roundtrip(&mut client, &request("GET", "/nope", b"")).await;
    assert_eq!(status, 404);
}

#[tokio::test(start_paused = true)]
async fn receiver_releases_connection_when_response_cannot_be_delivered() {
    use tokio::io::AsyncWriteExt;

    let dir = tempfile::tempdir().unwrap();
    let (receiver, _asks, _events) = AirDropReceiver::new(config(dir.path()));
    let (mut client, stream) = tokio::io::duplex(64);
    let task = tokio::spawn(async move { receiver.serve_connection(stream).await });
    client.write_all(&request("POST", "/Discover", &plist_bytes(Dictionary::new()))).await.unwrap();
    let result = tokio::time::timeout(Duration::from_secs(20), task).await.unwrap().unwrap();
    assert!(matches!(result, Err(airdrop_stack::Error::Io(e)) if e.kind() == std::io::ErrorKind::TimedOut));
}

#[tokio::test]
async fn ask_accept_then_gzip_upload_extracts_files() {
    let dir = tempfile::tempdir().unwrap();
    let (receiver, ask_rx, mut events) = AirDropReceiver::new(config(dir.path()));
    let ui = spawn_ui(ask_rx, AskDecision::Accept);
    let (mut client, task) = connect(&receiver);

    accepted_ask(&mut client, &[("Photos", true), ("note.txt", false)]).await;

    let big: Vec<u8> = (0..300_000u32).map(|i| (i % 251) as u8).collect();
    let archive = CpioWriter::new()
        .dir(".")
        .dir("./Photos")
        .file("./Photos/IMG_0001.JPG", &big)
        .file("./note.txt", b"hello airdrop")
        .finish();
    let (status, _) = roundtrip(&mut client, &chunked_request("POST", "/Upload", &gzip(&archive), 7000)).await;
    assert_eq!(status, 200);

    assert_eq!(std::fs::read(dir.path().join("Photos").join("IMG_0001.JPG")).unwrap(), big);
    assert_eq!(std::fs::read(dir.path().join("note.txt")).unwrap(), b"hello airdrop");
    match events.recv().await.unwrap() {
        ReceiverEvent::UploadCompleted(s, elapsed) => {
            assert!(!elapsed.is_zero());
            assert_eq!(s.files.len(), 2);
            assert_eq!(s.total_bytes, big.len() as u64 + 13);
        }
        e => panic!("예상치 못한 이벤트: {e:?}"),
    }

    // Upload 권한은 1회용
    let (status, _) = roundtrip(&mut client, &request("POST", "/Upload", &archive)).await;
    assert_eq!(status, 403);
    drop(client);
    task.await.unwrap().unwrap();
    drop(receiver);
    assert_eq!(ui.await.unwrap(), vec!["Photos".to_owned(), "note.txt".to_owned()]);
}

#[tokio::test]
async fn chunked_gzip_multifile_stress() {
    use std::io::Write;

    let dir = tempfile::tempdir().unwrap();
    let (receiver, asks, _events) = AirDropReceiver::new(config(dir.path()));
    let _ui = spawn_ui(asks, AskDecision::Accept);
    let (mut client, server) = tokio::io::duplex(8192);
    let task = tokio::spawn(async move { receiver.serve_connection(server).await });
    accepted_ask(&mut client, &[("batch", true)]).await;

    let data: Vec<u8> = (0u32..).flat_map(u32::to_le_bytes).take(2 * 1024 * 1024 + 13).collect();
    let files = [
        ("batch/empty", &data[..0]),
        ("batch/first.bin", &data[..65_535]),
        ("batch/large.bin", data.as_slice()),
        ("batch/last.bin", &data[65_539..]),
    ];
    let mut archive = CpioWriter::new();
    archive.dir("batch");
    for (name, bytes) in files {
        archive.file(name, bytes);
    }
    // 저장 블록을 사용해 반복 데이터도 HTTP 본문에서 수 MiB를 차지하게 한다.
    let mut gzip = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::none());
    gzip.write_all(&archive.finish()).unwrap();
    let wire = chunked_request("POST", "/Upload", &gzip.finish().unwrap(), 4093);
    assert_eq!(roundtrip(&mut client, &wire).await.0, 200);
    for (name, expected) in files {
        let saved = std::fs::read(dir.path().join(name)).unwrap();
        assert_eq!(saved.len(), expected.len(), "{name}");
        assert!(saved == expected, "{name}");
    }
    drop(client);
    task.await.unwrap().unwrap();
}

#[tokio::test]
async fn raw_cpio_upload_with_content_length() {
    let dir = tempfile::tempdir().unwrap();
    let (receiver, ask_rx, _events) = AirDropReceiver::new(config(dir.path()));
    let _ui = spawn_ui(ask_rx, AskDecision::Accept);
    let (mut client, _task) = connect(&receiver);

    accepted_ask(&mut client, &[("a.txt", false)]).await;
    let archive = CpioWriter::new().file("a.txt", b"plain").finish();
    let (status, _) = roundtrip(&mut client, &request("POST", "/Upload", &archive)).await;
    assert_eq!(status, 200);
    assert_eq!(std::fs::read(dir.path().join("a.txt")).unwrap(), b"plain");
}

#[tokio::test]
async fn upload_without_ask_is_forbidden() {
    let dir = tempfile::tempdir().unwrap();
    let (receiver, _ask_rx, _events) = AirDropReceiver::new(config(dir.path()));
    let (mut client, _task) = connect(&receiver);

    let archive = CpioWriter::new().file("a.txt", b"x").finish();
    let (status, _) = roundtrip(&mut client, &request("POST", "/Upload", &archive)).await;
    assert_eq!(status, 403);
    assert!(!dir.path().join("a.txt").exists());
}

#[tokio::test]
async fn declined_ask_is_forbidden_and_blocks_upload() {
    let dir = tempfile::tempdir().unwrap();
    let (receiver, ask_rx, _events) = AirDropReceiver::new(config(dir.path()));
    let _ui = spawn_ui(ask_rx, AskDecision::Decline);
    let (mut client, _task) = connect(&receiver);

    let (status, _) = roundtrip(&mut client, &request("POST", "/Ask", &ask_body("x.jpg"))).await;
    assert_eq!(status, 403);
    let (status, _) = roundtrip(&mut client, &request("POST", "/Upload", &CpioWriter::new().finish())).await;
    assert_eq!(status, 403);
}

#[tokio::test]
async fn ask_with_invalid_plist_is_bad_request() {
    let dir = tempfile::tempdir().unwrap();
    let (receiver, _ask_rx, _events) = AirDropReceiver::new(config(dir.path()));
    let (mut client, _task) = connect(&receiver);
    let (status, _) = roundtrip(&mut client, &request("POST", "/Ask", b"garbage")).await;
    assert_eq!(status, 400);
}

#[tokio::test]
async fn ask_times_out_and_auto_declines() {
    let dir = tempfile::tempdir().unwrap();
    let mut cfg = config(dir.path());
    cfg.ask_timeout = Duration::from_millis(200);
    let (receiver, mut ask_rx, mut events) = AirDropReceiver::new(cfg);
    let (mut client, _task) = connect(&receiver);

    let (status, _) = roundtrip(&mut client, &request("POST", "/Ask", &ask_body("late.jpg"))).await;
    assert_eq!(status, 403);
    assert!(matches!(events.recv().await.unwrap(), ReceiverEvent::AskTimedOut(info) if info.files[0].name == "late.jpg"));
    // 늦은 UI 응답은 무시된다
    let pending = ask_rx.recv().await.unwrap();
    assert!(pending.deadline() <= tokio::time::Instant::now());
    assert!(!pending.respond(AskDecision::Accept));
    let (status, _) = roundtrip(&mut client, &request("POST", "/Upload", &CpioWriter::new().finish())).await;
    assert_eq!(status, 403);
}

#[tokio::test]
async fn expired_upload_grant_is_rejected() {
    let dir = tempfile::tempdir().unwrap();
    let mut cfg = config(dir.path());
    cfg.upload_grant_ttl = Duration::from_millis(50);
    let (receiver, ask_rx, _events) = AirDropReceiver::new(cfg);
    let _ui = spawn_ui(ask_rx, AskDecision::Accept);
    let (mut client, _task) = connect(&receiver);

    accepted_ask(&mut client, &[("a", false)]).await;
    tokio::time::sleep(Duration::from_millis(120)).await;
    let (status, _) = roundtrip(&mut client, &request("POST", "/Upload", &CpioWriter::new().file("a", b"x").finish())).await;
    assert_eq!(status, 403);
    assert!(!dir.path().join("a").exists());
}

/// 경로 탈출/절대 경로/심볼릭 링크 엔트리는 400으로 거부되고 아무 것도 남지 않는다.
#[tokio::test]
async fn upload_rejects_path_traversal_and_rolls_back() {
    let cases: Vec<(&str, Vec<u8>)> = vec![
        ("parent", CpioWriter::new().file("ok.txt", b"fine").file("../escape.txt", b"pwned").finish()),
        ("nested", CpioWriter::new().dir("./a").file("./a/../../escape.txt", b"pwned").finish()),
        ("backslash", CpioWriter::new().file("..\\escape.txt", b"pwned").finish()),
        ("absolute", CpioWriter::new().file("/escape.txt", b"pwned").finish()),
        ("drive", CpioWriter::new().file("C:/escape.txt", b"pwned").finish()),
        ("symlink", CpioWriter::new().symlink("./link", "../../").file("./link/escape.txt", b"pwned").finish()),
    ];
    for (label, archive) in cases {
        let root = tempfile::tempdir().unwrap();
        let download = root.path().join("dl");
        std::fs::create_dir(&download).unwrap();
        let (receiver, ask_rx, mut events) = AirDropReceiver::new(ReceiverConfig { ..config(&download) });
        let _ui = spawn_ui(ask_rx, AskDecision::Accept);
        let (mut client, _task) = connect(&receiver);

        accepted_ask(&mut client, &[("ok.txt", false), ("a", true), ("link", false), ("escape.txt", false)]).await;
        let (status, _) = roundtrip(&mut client, &chunked_request("POST", "/Upload", &gzip(&archive), 512)).await;
        assert_eq!(status, 400, "{label}");
        assert!(matches!(events.recv().await.unwrap(), ReceiverEvent::UploadFailed(_)), "{label}");
        assert!(!root.path().join("escape.txt").exists(), "{label}: 다운로드 폴더 밖에 파일 생성됨");
        assert!(!download.join("ok.txt").exists(), "{label}: 실패 시 롤백되어야 함");
        assert!(!std::path::Path::new("/escape.txt").exists(), "{label}");
        assert_eq!(std::fs::read_dir(&download).unwrap().count(), 0, "{label}: 스테이징 디렉터리가 남음");
    }
}

/// 본문 도중 연결이 끊기면 커밋 없이 스테이징이 정리되고 아무 파일도 남지 않는다.
#[tokio::test]
async fn aborted_upload_body_cleans_up_staging() {
    use tokio::io::AsyncWriteExt;

    let dir = tempfile::tempdir().unwrap();
    let (receiver, ask_rx, _events) = AirDropReceiver::new(config(dir.path()));
    let _ui = spawn_ui(ask_rx, AskDecision::Accept);
    let (mut client, task) = connect(&receiver);

    accepted_ask(&mut client, &[("big.bin", false)]).await;
    let big: Vec<u8> = (0..300_000u32).map(|i| (i % 251) as u8).collect();
    let req = request("POST", "/Upload", &CpioWriter::new().file("big.bin", &big).finish());
    client.write_all(&req[..req.len() / 2]).await.unwrap();
    client.flush().await.unwrap();
    drop(client);
    assert!(task.await.unwrap().is_err());

    // 정리는 blocking 워커에서 비동기로 일어나므로 잠시 기다린다
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while std::fs::read_dir(dir.path()).unwrap().count() != 0 {
        assert!(std::time::Instant::now() < deadline, "스테이징 디렉터리가 남음");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

#[tokio::test]
async fn upload_size_caps() {
    // 1) Content-Length 선언만으로 상한 초과 → 본문을 읽기 전에 413
    let dir = tempfile::tempdir().unwrap();
    let mut cfg = config(dir.path());
    cfg.limits.max_total_bytes = 1000;
    let (receiver, ask_rx, _events) = AirDropReceiver::new(cfg.clone());
    let _ui = spawn_ui(ask_rx, AskDecision::Accept);
    let (mut client, _task) = connect(&receiver);
    accepted_ask(&mut client, &[("big.bin", false)]).await;
    let archive = CpioWriter::new().file("big.bin", &[7u8; 5000]).finish();
    let (status, _) = roundtrip(&mut client, &request("POST", "/Upload", &archive)).await;
    assert_eq!(status, 413);
    assert!(!dir.path().join("big.bin").exists());

    // 2) gzip bomb: 압축본은 작지만 해제 후 상한 초과 → 413 + 롤백
    let (receiver, ask_rx, mut events) = AirDropReceiver::new(cfg.clone());
    let _ui = spawn_ui(ask_rx, AskDecision::Accept);
    let (mut client, _task) = connect(&receiver);
    accepted_ask(&mut client, &[("small.txt", false), ("bomb.bin", false)]).await;
    let bomb = gzip(&CpioWriter::new().file("small.txt", b"ok").file("bomb.bin", &vec![0u8; 400_000]).finish());
    assert!(bomb.len() < 1000, "압축본은 상한 미만이어야 함");
    let (status, _) = roundtrip(&mut client, &chunked_request("POST", "/Upload", &bomb, 256)).await;
    assert_eq!(status, 413);
    assert!(matches!(events.recv().await.unwrap(), ReceiverEvent::UploadFailed(_)));
    assert!(!dir.path().join("bomb.bin").exists());
    assert!(!dir.path().join("small.txt").exists());

    // 3) 엔트리 수 상한
    let mut cfg = config(dir.path());
    cfg.limits.max_entries = 3;
    let (receiver, ask_rx, _events) = AirDropReceiver::new(cfg);
    let _ui = spawn_ui(ask_rx, AskDecision::Accept);
    let (mut client, _task) = connect(&receiver);
    let names: Vec<String> = (0..10).map(|i| format!("f{i}.txt")).collect();
    accepted_ask(&mut client, &names.iter().map(|n| (n.as_str(), false)).collect::<Vec<_>>()).await;
    let mut w = CpioWriter::new();
    for i in 0..10 {
        w.file(&format!("f{i}.txt"), b"x");
    }
    let (status, _) = roundtrip(&mut client, &request("POST", "/Upload", &w.finish())).await;
    assert_eq!(status, 413);
    assert!(!dir.path().join("f0.txt").exists());
}

#[tokio::test]
async fn insufficient_disk_space_is_507() {
    fn tiny(_: &std::path::Path) -> std::io::Result<u64> {
        Ok(100)
    }
    let dir = tempfile::tempdir().unwrap();
    let mut cfg = config(dir.path());
    cfg.disk_space = tiny;
    let (receiver, ask_rx, _events) = AirDropReceiver::new(cfg);
    let _ui = spawn_ui(ask_rx, AskDecision::Accept);
    let (mut client, _task) = connect(&receiver);
    accepted_ask(&mut client, &[("big.bin", false)]).await;
    let archive = CpioWriter::new().file("big.bin", &[1u8; 4096]).finish();
    let (status, _) = roundtrip(&mut client, &request("POST", "/Upload", &archive)).await;
    assert_eq!(status, 507);
    assert!(!dir.path().join("big.bin").exists());
}

/// 연결(세션) 단위 권한: 다른 연결은 승인된 Ask의 권한을 가로챌 수 없다.
#[tokio::test]
async fn upload_grant_is_scoped_to_session() {
    let dir = tempfile::tempdir().unwrap();
    let (receiver, ask_rx, _events) = AirDropReceiver::new(config(dir.path()));
    let _ui = spawn_ui(ask_rx, AskDecision::Accept);
    let (mut owner, _t1) = connect(&receiver);
    let (mut intruder, _t2) = connect(&receiver);

    accepted_ask(&mut owner, &[("a.txt", false)]).await;
    let archive = CpioWriter::new().file("a.txt", b"mine").finish();
    let (status, _) = roundtrip(&mut intruder, &request("POST", "/Upload", &archive)).await;
    assert_eq!(status, 403, "다른 세션에서 권한 사용 불가");
    let (status, _) = roundtrip(&mut owner, &request("POST", "/Upload", &archive)).await;
    assert_eq!(status, 200, "가로채기 시도가 권한을 소비하면 안 됨");
    assert_eq!(std::fs::read(dir.path().join("a.txt")).unwrap(), b"mine");
}

/// 피어 단위 권한: 같은 IPv6 피어의 다른 연결은 사용 가능, 다른 피어는 불가. Ask 1건 = Upload 1회.
#[tokio::test]
async fn upload_grant_is_scoped_to_peer_and_consumed_per_upload() {
    let dir = tempfile::tempdir().unwrap();
    let (receiver, ask_rx, _events) = AirDropReceiver::new(config(dir.path()));
    let _ui = spawn_ui(ask_rx, AskDecision::Accept);
    let (mut ask_conn, _t1) = connect_from(&receiver, "fe80::1");
    let (mut upload_conn, _t2) = connect_from(&receiver, "fe80::1");
    let (mut other_peer, _t3) = connect_from(&receiver, "fe80::2");

    accepted_ask(&mut ask_conn, &[("a.txt", false)]).await;
    accepted_ask(&mut ask_conn, &[("b.txt", false)]).await;

    let upload = |name: &str, data: &[u8]| request("POST", "/Upload", &CpioWriter::new().file(name, data).finish());
    let (status, _) = roundtrip(&mut other_peer, &upload("a.txt", b"x")).await;
    assert_eq!(status, 403);

    let (status, _) = roundtrip(&mut upload_conn, &upload("a.txt", b"1")).await;
    assert_eq!(status, 200);
    // 두 번째 권한은 b.txt만 허용 (a.txt 권한은 이미 소비됨)
    let (status, _) = roundtrip(&mut upload_conn, &upload("b.txt", b"2")).await;
    assert_eq!(status, 200);
    let (status, _) = roundtrip(&mut upload_conn, &upload("c.txt", b"3")).await;
    assert_eq!(status, 403, "권한은 Upload마다 하나씩 소비된다");
    assert_eq!(std::fs::read(dir.path().join("a.txt")).unwrap(), b"1");
    assert_eq!(std::fs::read(dir.path().join("b.txt")).unwrap(), b"2");
    assert!(!dir.path().join("c.txt").exists());
}

/// Ask에서 선언하지 않은 최상위 이름은 400으로 거부되고 아무 것도 남지 않는다.
#[tokio::test]
async fn upload_of_undeclared_names_is_rejected() {
    let dir = tempfile::tempdir().unwrap();
    let (receiver, ask_rx, mut events) = AirDropReceiver::new(config(dir.path()));
    let _ui = spawn_ui(ask_rx, AskDecision::Accept);
    let (mut client, _task) = connect(&receiver);

    accepted_ask(&mut client, &[("IMG_0001.JPG", false)]).await;
    let archive = CpioWriter::new().file("IMG_0001.JPG", b"ok").file("payload.exe", b"evil").finish();
    let (status, _) = roundtrip(&mut client, &request("POST", "/Upload", &archive)).await;
    assert_eq!(status, 400);
    assert!(matches!(events.recv().await.unwrap(), ReceiverEvent::UploadFailed(_)));
    assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);

    // 위험한 이름을 선언한 Ask 자체도 거부
    let (mut client, _task) = connect(&receiver);
    let (status, _) = roundtrip(&mut client, &request("POST", "/Ask", &ask_body("../x"))).await;
    assert_eq!(status, 400);
}

#[tokio::test]
async fn directory_grants_bind_original_names_before_windows_sanitization() {
    let dir = tempfile::tempdir().unwrap();
    let (receiver, asks, _events) = AirDropReceiver::new(config(dir.path()));
    let _ui = spawn_ui(asks, AskDecision::Accept);
    let archive = CpioWriter::new().file("A?/first", b"1").file("A*/second", b"2").finish();
    let (mut client, _task) = connect(&receiver);
    accepted_ask(&mut client, &[("A?", true)]).await;
    assert_eq!(roundtrip(&mut client, &request("POST", "/Upload", &archive)).await.0, 400);
    assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);

    let (mut client, _task) = connect(&receiver);
    accepted_ask(&mut client, &[("A?", true), ("A*", true)]).await;
    assert_eq!(roundtrip(&mut client, &request("POST", "/Upload", &archive)).await.0, 200);
    assert_eq!(std::fs::read(dir.path().join("A_/first")).unwrap(), b"1");
    assert_eq!(std::fs::read(dir.path().join("A_ (2)/second")).unwrap(), b"2");
}

#[tokio::test]
async fn ios_wrapper_keeps_declared_names_with_the_same_prefix() {
    let dir = tempfile::tempdir().unwrap();
    let (receiver, asks, _events) = AirDropReceiver::new(config(dir.path()));
    let _ui = spawn_ui(asks, AskDecision::Accept);
    let (mut client, _task) = connect(&receiver);
    accepted_ask(&mut client, &[("NSIRD_AirDrop_photos", true), ("NSIRD_AirDrop_notes", false)]).await;
    let archive = CpioWriter::new()
        .dir("NSIRD_AirDrop_photos")
        .dir("NSIRD_AirDrop_wrapper")
        .file("NSIRD_AirDrop_wrapper/NSIRD_AirDrop_photos/photo", b"x")
        .file("NSIRD_AirDrop_notes", b"y")
        .finish();
    assert_eq!(roundtrip(&mut client, &request("POST", "/Upload", &archive)).await.0, 200);
    assert_eq!(std::fs::read(dir.path().join("NSIRD_AirDrop_photos/photo")).unwrap(), b"x");
    assert_eq!(std::fs::read(dir.path().join("NSIRD_AirDrop_notes")).unwrap(), b"y");
}

/// 깊게 중첩되거나 요소가 과도한 plist는 트리를 만들기 전에 400으로 거부된다.
#[tokio::test]
async fn ask_rejects_deep_or_huge_plists() {
    let dir = tempfile::tempdir().unwrap();
    let (receiver, ask_rx, _events) = AirDropReceiver::new(config(dir.path()));
    let _ui = spawn_ui(ask_rx, AskDecision::Accept);
    let (mut client, _task) = connect(&receiver);

    let header = r#"<?xml version="1.0" encoding="UTF-8"?><plist version="1.0"><dict><key>Files</key>"#;
    let depth = 100_000;
    let deep = format!("{header}{}{}</dict></plist>", "<array>".repeat(depth), "</array>".repeat(depth));
    let (status, _) = roundtrip(&mut client, &request("POST", "/Ask", deep.as_bytes())).await;
    assert_eq!(status, 400);

    let huge = format!("{header}<array>{}</array></dict></plist>", "<true/>".repeat(50_000));
    let (status, _) = roundtrip(&mut client, &request("POST", "/Ask", huge.as_bytes())).await;
    assert_eq!(status, 400);

    // 정상 Ask는 여전히 동작
    accepted_ask(&mut client, &[("ok.jpg", false)]).await;
}

/// gzip bomb 변형: TRAILER 뒤에 대량의 0을 붙여 선언 파일 크기 검사를 우회하려는 시도.
#[tokio::test]
async fn gzip_trailing_data_bomb_is_rejected() {
    let dir = tempfile::tempdir().unwrap();
    let (receiver, ask_rx, mut events) = AirDropReceiver::new(config(dir.path()));
    let _ui = spawn_ui(ask_rx, AskDecision::Accept);
    let (mut client, _task) = connect(&receiver);
    accepted_ask(&mut client, &[("a.txt", false)]).await;

    let mut archive = CpioWriter::new().file("a.txt", b"x").finish();
    archive.extend_from_slice(&vec![0u8; 8 * 1024 * 1024]);
    let bomb = gzip(&archive);
    assert!(bomb.len() < 64 * 1024);
    let (status, _) = roundtrip(&mut client, &chunked_request("POST", "/Upload", &bomb, 4096)).await;
    assert_eq!(status, 400);
    assert!(matches!(events.recv().await.unwrap(), ReceiverEvent::UploadFailed(_)));
    assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);
}
