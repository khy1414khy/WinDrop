use std::net::Ipv6Addr;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

use airdrop_stack::client::{self, SenderIdentity};
use airdrop_stack::mdns::{self, MdnsConfig, MdnsResponder};
use airdrop_stack::server::{AirDropReceiver, AskDecision, ReceiverConfig};
use airdrop_stack::tls;
use rustls::pki_types::ServerName;

#[test]
fn mdns_browse_and_parse_discovered_peer() {
    let query = mdns::browse_query();
    let msg = mdns::parse_message(&query).expect("valid query");
    assert!(!msg.is_response());
    assert_eq!(msg.questions.len(), 1);
    assert_eq!(msg.questions[0].name, mdns::SERVICE);
    assert_eq!(msg.questions[0].qtype, mdns::TYPE_PTR);

    let peer_ip: Ipv6Addr = "fe80::1234:5678:9abc:def0".parse().unwrap();
    let responder = MdnsResponder::new(MdnsConfig::new("aabbccddeeff", "iphone-test", peer_ip));
    let announce = responder.announcement();

    let peers = mdns::parse_discovered_peers(&announce, peer_ip, "112233445566");
    assert_eq!(peers.len(), 1);
    assert_eq!(peers[0].id, "aabbccddeeff");
    assert_eq!(peers[0].ip, peer_ip);
    assert_eq!(peers[0].port, 8770);
    assert_eq!(peers[0].flags, Some(1017));

    // 자기 자신의 인스턴스는 무시해야 한다.
    assert!(mdns::parse_discovered_peers(&announce, peer_ip, "aabbccddeeff").is_empty());
}

#[tokio::test]
async fn client_discover_ask_upload_roundtrip_over_tls() {
    let tmp = tempfile::tempdir().unwrap();
    let src_dir = tmp.path().join("src");
    let dst_dir = tmp.path().join("dst");
    std::fs::create_dir_all(&src_dir).unwrap();
    std::fs::create_dir_all(&dst_dir).unwrap();

    let f1 = src_dir.join("photo.jpg");
    let f2 = src_dir.join("note.txt");
    // 서로 다른 데이터로 128 KiB dvzip 블록을 두 번 넘어 압축기 재사용도 검증한다.
    let mut seed = 12345u32;
    let data1: Vec<u8> = std::iter::from_fn(|| {
        seed ^= seed << 13;
        seed ^= seed >> 17;
        seed ^= seed << 5;
        Some(seed.to_le_bytes())
    }).flatten().take(256 * 1024 + 123).collect();
    let data2 = b"hello from WinDrop reverse sender!".to_vec();
    std::fs::write(&f1, &data1).unwrap();
    std::fs::write(&f2, &data2).unwrap();

    let server_id = tls::generate_self_signed("iphone-sim").unwrap();
    let client_id = tls::generate_self_signed("windrop-sim").unwrap();
    let acceptor = tls::acceptor(&server_id).unwrap();
    let connector = tls::connector(&client_id).unwrap();

    let (receiver, mut asks, _events) = AirDropReceiver::new(ReceiverConfig::new("user-iphone", &dst_dir));
    tokio::spawn(async move {
        while let Some(ask) = asks.recv().await {
            ask.respond(AskDecision::Accept);
        }
    });

    let peer_ip: Ipv6Addr = "fe80::1".parse().unwrap();

    // 1. /Discover
    let (c_io, s_io) = tokio::io::duplex(256 * 1024);
    let rx_clone = receiver.clone();
    let acc_clone = acceptor.clone();
    let srv = tokio::spawn(async move { rx_clone.serve_tls(&acc_clone, s_io).await });
    let tls_client = connector
        .connect(ServerName::IpAddress(peer_ip.into()), c_io)
        .await
        .unwrap();
    let peer = client::discover_tls(tls_client, "aabbccddeeff".into(), peer_ip, 8770)
        .await
        .unwrap();
    let _ = srv.await;
    assert_eq!(peer.computer_name.as_deref(), Some("user-iphone"));
    assert!(peer.discoverable);
    assert_eq!(peer.cert_sha256.unwrap(), tls::sha256(&server_id.cert_chain[0]).unwrap());

    // 2. /Ask + /Upload
    let (c_io, s_io) = tokio::io::duplex(2048);
    let rx_clone = receiver.clone();
    let acc_clone = acceptor.clone();
    let srv = tokio::spawn(async move { rx_clone.serve_tls(&acc_clone, s_io).await });
    let tls_client = connector
        .connect(ServerName::IpAddress(peer_ip.into()), c_io)
        .await
        .unwrap();
    let sender = SenderIdentity {
        sender_id: "112233445566".into(),
        computer_name: "Alex PC".into(),
        model_name: "WinDrop".into(),
    };
    let prepared = client::prepare_files(&[f1, f2], None).unwrap();
    let spool = client::build_dvzip_spool(&prepared).unwrap();
    assert!(spool.compressed_len() > 256 * 1024);
    let mut waiting = false;
    let mut sent = 0u64;
    let elapsed = client::send_files_tls_with_spool(
        tls_client,
        &peer,
        &sender,
        &prepared,
        spool,
        Arc::new(AtomicBool::new(false)),
        Arc::new(tokio::sync::Notify::new()),
        || waiting = true,
        |progress| sent = progress.sent_bytes,
    )
    .await
    .unwrap();
    let _ = srv.await;

    assert!(!elapsed.is_zero());
    assert!(waiting);
    assert_eq!(sent, (data1.len() + data2.len()) as u64);
    assert_eq!(std::fs::read(dst_dir.join("photo.jpg")).unwrap(), data1);
    assert_eq!(std::fs::read(dst_dir.join("note.txt")).unwrap(), data2);
}
