//! `_airdrop._tcp.local` mDNS 응답기 패킷 단위 테스트.

use std::net::{Ipv6Addr, SocketAddr};

use airdrop_stack::mdns::*;
use airdrop_stack::net::{AIRDROP_PORT, MDNS_PORT, eui64_link_local};

const MAC: [u8; 6] = [0x00, 0x11, 0x22, 0x33, 0x44, 0x55];

fn responder() -> MdnsResponder {
    MdnsResponder::new(MdnsConfig::new("0123456789ab", "ag-pc", eui64_link_local(MAC)))
}

fn src(port: u16) -> SocketAddr {
    SocketAddr::new("fe80::aa:bbff:fecc:ddee".parse().unwrap(), port)
}

fn find(msg: &Message, rtype: u16) -> Option<&Record> {
    msg.records.iter().find(|r| r.rtype == rtype)
}

fn assert_full_service(msg: &Message) {
    let ll = eui64_link_local(MAC);
    assert!(ll.is_unicast_link_local());
    assert_eq!(find(msg, TYPE_PTR).unwrap().data, RData::Ptr("0123456789ab._airdrop._tcp.local".into()));
    match &find(msg, TYPE_SRV).unwrap().data {
        RData::Srv { port, target, .. } => {
            assert_eq!(*port, AIRDROP_PORT);
            assert_eq!(target, "ag-pc.local");
        }
        d => panic!("{d:?}"),
    }
    match &find(msg, TYPE_TXT).unwrap().data {
        RData::Txt(t) => assert!(t.iter().any(|s| s == "flags=1017"), "{t:?}"),
        d => panic!("{d:?}"),
    }
    let aaaa = find(msg, TYPE_AAAA).unwrap();
    assert_eq!(aaaa.name, "ag-pc.local");
    assert_eq!(aaaa.data, RData::Aaaa(ll));
}

#[test]
fn link_local_is_fe80_eui64() {
    let ll = eui64_link_local(MAC);
    assert_eq!(ll, "fe80::211:22ff:fe33:4455".parse::<Ipv6Addr>().unwrap());
    assert_eq!(airdrop_stack::net::mac_from_eui64(&ll), Some(MAC));
    assert_eq!(airdrop_stack::net::multicast_mac(&airdrop_stack::net::MDNS_GROUP), [0x33, 0x33, 0, 0, 0, 0xfb]);
}

#[test]
fn ptr_query_gets_multicast_answer_with_additionals() {
    let q = build_query(0, &[(SERVICE, TYPE_PTR, false)]);
    let reply = responder().handle_packet(&q, src(MDNS_PORT)).unwrap();
    assert_eq!(reply.dest, ReplyDest::Multicast);
    let msg = parse_message(&reply.packet).unwrap();
    assert!(msg.is_response());
    assert_eq!(msg.flags & 0x0400, 0x0400, "AA 비트");
    assert_eq!(msg.answer_count, 1);
    assert_eq!(msg.records[0].rtype, TYPE_PTR);
    assert_full_service(&msg);
    // SRV/TXT/AAAA는 cache-flush 비트 설정, 공유 PTR은 미설정
    assert_eq!(find(&msg, TYPE_PTR).unwrap().class, 1);
    assert_eq!(find(&msg, TYPE_SRV).unwrap().class, 0x8001);
}

#[test]
fn qu_query_gets_unicast_reply() {
    let q = build_query(0, &[(SERVICE, TYPE_PTR, true)]);
    let reply = responder().handle_packet(&q, src(MDNS_PORT)).unwrap();
    assert_eq!(reply.dest, ReplyDest::Unicast(src(MDNS_PORT)));
}

#[test]
fn legacy_unicast_query_echoes_id_and_question() {
    let q = build_query(0x1234, &[(SERVICE, TYPE_PTR, false)]);
    let reply = responder().handle_packet(&q, src(50000)).unwrap();
    assert_eq!(reply.dest, ReplyDest::Unicast(src(50000)));
    let msg = parse_message(&reply.packet).unwrap();
    assert_eq!(msg.id, 0x1234);
    assert_eq!(msg.questions.len(), 1);
    assert!(msg.records.iter().all(|r| r.ttl <= 10));
    assert!(msg.records.iter().all(|r| r.class & 0x8000 == 0), "레거시 응답에는 cache-flush 금지");
}

#[test]
fn srv_txt_aaaa_and_any_queries() {
    let r = responder();
    let srv = parse_message(&r.handle_packet(&build_query(0, &[("0123456789ab._airdrop._tcp.local", TYPE_SRV, false)]), src(MDNS_PORT)).unwrap().packet).unwrap();
    assert_eq!(srv.records[0].rtype, TYPE_SRV);
    assert!(find(&srv, TYPE_AAAA).is_some(), "SRV 응답에는 AAAA 추가");

    let aaaa = parse_message(&r.handle_packet(&build_query(0, &[("AG-PC.local", TYPE_AAAA, false)]), src(MDNS_PORT)).unwrap().packet).unwrap();
    assert_eq!(aaaa.records.len(), 1);
    assert_eq!(aaaa.records[0].data, RData::Aaaa(eui64_link_local(MAC)));

    let any = parse_message(&r.handle_packet(&build_query(0, &[(SERVICE, TYPE_ANY, false)]), src(MDNS_PORT)).unwrap().packet).unwrap();
    assert_full_service(&any);

    let meta = r.handle_packet(&build_query(0, &[(SERVICES_META, TYPE_PTR, false)]), src(MDNS_PORT)).unwrap();
    let meta = parse_message(&meta.packet).unwrap();
    assert_eq!(meta.records[0].data, RData::Ptr(SERVICE.into()));
}

#[test]
fn ignores_unrelated_queries_responses_and_garbage() {
    let r = responder();
    assert!(r.handle_packet(&build_query(0, &[("_raop._tcp.local", TYPE_PTR, false)]), src(MDNS_PORT)).is_none());
    assert!(r.handle_packet(&build_query(0, &[("ag-pc.local", TYPE_A, false)]), src(MDNS_PORT)).is_none());
    // 자기 응답(QR=1)은 무시
    assert!(r.handle_packet(&r.announcement(), src(MDNS_PORT)).is_none());
    assert!(r.handle_packet(&[0u8; 5], src(MDNS_PORT)).is_none());
    // 압축 포인터 루프
    let mut evil = vec![0, 0, 0, 0, 0, 1, 0, 0, 0, 0, 0, 0];
    evil.extend_from_slice(&[0xc0, 12, 0, 12, 0, 1]);
    assert!(r.handle_packet(&evil, src(MDNS_PORT)).is_none());
}

const PEER_INSTANCE: &str = "aabbccddeeff._airdrop._tcp.local";

fn peer_ip() -> Ipv6Addr {
    "fe80::1234:5678:9abc:def0".parse().unwrap()
}

/// AAAA와 다른 출발 주소 (폴백이 아니라 AAAA가 쓰였는지 구분하기 위함).
fn packet_src() -> Ipv6Addr {
    "fe80::99".parse().unwrap()
}

fn record(name: &str, rtype: u16, data: RData) -> Record {
    Record { name: name.into(), rtype, class: 1, ttl: 120, data }
}

fn ptr_only() -> Vec<u8> {
    build_response(&[record(SERVICE, TYPE_PTR, RData::Ptr(PEER_INSTANCE.into()))])
}

#[test]
fn ptr_name_must_end_at_the_declared_rdata_boundary() {
    let mut packet = build_response(&[record(SERVICE, TYPE_PTR, RData::Ptr(String::new()))]);
    let size_index = packet.len() - 2;
    packet[size_index] = 2;
    *packet.last_mut().unwrap() = 0xc0;
    packet.push(12); // The owner name starts immediately after the DNS header.
    assert_eq!(parse_message(&packet).unwrap().records[0].data, RData::Ptr(SERVICE.into()));
    packet[size_index] = 1;
    assert!(parse_message(&packet).is_none());
}

#[test]
fn peer_resolution_ignores_error_responses_and_other_record_classes() {
    let mut wrong_class = record(SERVICE, TYPE_PTR, RData::Ptr(PEER_INSTANCE.into()));
    wrong_class.class = 3;
    let mut error_response = ptr_only();
    error_response[3] = 3;
    for packet in [error_response, build_response(&[wrong_class])] {
        let mut resolver = PeerResolver::new();
        assert!(resolver.handle_packet(&packet, packet_src(), "", 0).is_empty());
        assert_eq!(resolver.next_deadline_ms(), None);
        assert!(airdrop_stack::mdns::parse_discovered_peers(&packet, packet_src(), "").is_empty());
    }
}

/// PTR만 먼저 오면 보류하고 SRV 후속 질의를 보내며, 뒤따른 SRV(포트 9999)+AAAA로 확정한다.
#[test]
fn split_ptr_then_srv_and_aaaa_resolves_custom_port() {
    let mut resolver = PeerResolver::new();
    assert!(resolver.handle_packet(&ptr_only(), packet_src(), "0123456789ab", 0).is_empty(), "PTR만으로 확정하면 안 됨");

    let (queries, peers) = resolver.poll(0);
    assert!(peers.is_empty());
    assert_eq!(queries.len(), 1);
    let query = parse_message(&queries[0]).unwrap();
    assert!(!query.is_response());
    assert!(query.questions.iter().any(|q| q.name == PEER_INSTANCE && q.qtype == TYPE_SRV));
    assert_eq!(queries[0], service_query("aabbccddeeff"));
    assert!(resolver.poll(100).0.is_empty(), "재전송 간격 전에는 다시 질의하지 않음");

    // 포트 9999로 광고하는 실제 응답기가 후속 질의에 답한다 (SRV + TXT, 추가 섹션에 AAAA)
    let phone = MdnsResponder::new(MdnsConfig { port: 9999, ..MdnsConfig::new("aabbccddeeff", "iphone", peer_ip()) });
    let reply = phone.handle_packet(&queries[0], src(MDNS_PORT)).unwrap();
    let peers = resolver.handle_packet(&reply.packet, packet_src(), "0123456789ab", 200);
    assert_eq!(peers, vec![DiscoveredPeer { id: "aabbccddeeff".into(), ip: peer_ip(), port: 9999, flags: Some(1017) }]);

    let (queries, peers) = resolver.poll(10_000);
    assert!(queries.is_empty() && peers.is_empty(), "확정 후에는 보류 항목이 남지 않음");
    assert_eq!(resolver.next_deadline_ms(), None);
}

/// PTR → SRV → AAAA가 각각 다른 패킷으로 와도 SRV 대상 호스트의 AAAA를 질의해 확정한다.
#[test]
fn srv_without_aaaa_triggers_address_query() {
    let mut resolver = PeerResolver::new();
    resolver.handle_packet(&ptr_only(), packet_src(), "", 0);
    let srv = RData::Srv { priority: 0, weight: 0, port: 9999, target: "iPhone.local".into() };
    let packet = build_response(&[record(PEER_INSTANCE, TYPE_SRV, srv)]);
    assert!(resolver.handle_packet(&packet, packet_src(), "", 10).is_empty());

    let (queries, _) = resolver.poll(10);
    let query = parse_message(&queries[0]).unwrap();
    assert!(query.questions.iter().any(|q| q.name == "iphone.local" && q.qtype == TYPE_AAAA));

    let aaaa = build_response(&[record("iphone.local", TYPE_AAAA, RData::Aaaa(peer_ip()))]);
    let peers = resolver.handle_packet(&aaaa, packet_src(), "", 20);
    assert_eq!(peers, vec![DiscoveredPeer { id: "aabbccddeeff".into(), ip: peer_ip(), port: 9999, flags: None }]);
}

/// 한 패킷에 PTR+SRV+AAAA가 모두 있으면 지연·후속 질의 없이 즉시 확정한다.
#[test]
fn full_announcement_resolves_with_zero_latency() {
    let phone = MdnsResponder::new(MdnsConfig { port: 9999, ..MdnsConfig::new("aabbccddeeff", "iphone", peer_ip()) });
    let mut resolver = PeerResolver::new();
    let peers = resolver.handle_packet(&phone.announcement(), packet_src(), "0123456789ab", 0);
    assert_eq!(peers.len(), 1);
    assert_eq!((peers[0].ip, peers[0].port, peers[0].flags), (peer_ip(), 9999, Some(1017)));
    assert!(resolver.poll(0).0.is_empty());
    // 자기 자신의 인스턴스와 goodbye(TTL 0)는 무시
    assert!(resolver.handle_packet(&phone.announcement(), packet_src(), "AABBCCDDEEFF", 0).is_empty());
    assert!(resolver.handle_packet(&phone.goodbye().packet, packet_src(), "0123456789ab", 0).is_empty());
    assert_eq!(resolver.next_deadline_ms(), None);
}

/// SRV/AAAA가 끝내 오지 않는 단일 패킷 레거시 피어는 ~1.5초 뒤 PTR + 출발 주소 + 기본 포트로 확정한다.
#[test]
fn ptr_only_peer_falls_back_after_timeout() {
    let mut resolver = PeerResolver::new();
    resolver.handle_packet(&ptr_only(), packet_src(), "", 1_000);
    assert_eq!(resolver.next_deadline_ms(), Some(1_000));
    let mut sent = 0;
    for now in (1_000..1_000 + RESOLVE_FALLBACK_MS).step_by(100) {
        let (queries, peers) = resolver.poll(now);
        assert!(peers.is_empty(), "{now}ms: 폴백이 너무 이름");
        sent += queries.len();
    }
    assert_eq!(sent, 3, "후속 질의는 500ms 간격으로만 재전송");
    let (_, peers) = resolver.poll(1_000 + RESOLVE_FALLBACK_MS);
    assert_eq!(peers, vec![DiscoveredPeer { id: "aabbccddeeff".into(), ip: packet_src(), port: AIRDROP_PORT, flags: None }]);
}

#[test]
fn announcement_contains_all_records() {
    let msg = parse_message(&responder().announcement()).unwrap();
    assert!(msg.is_response());
    assert_eq!(msg.answer_count, 4);
    assert_full_service(&msg);
}
