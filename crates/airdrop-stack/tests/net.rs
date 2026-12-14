//! smoltcp 유저모드 스택 E2E 테스트.
//!
//! 테스트 쪽에 두 번째 smoltcp 인터페이스(가상 iPhone)를 만들고, 두 [`AwdlDevice`] 사이에서
//! Ethernet II 프레임을 메모리로 주고받아 `fe80::` 링크-로컬 위의 mDNS / TCP 8770 / HTTP를 검증한다.

mod common;

use std::sync::Arc;

use airdrop_stack::cpio::CpioWriter;
use airdrop_stack::mdns::{self, MdnsConfig, MdnsResponder, RData};
use airdrop_stack::net::*;
use airdrop_stack::{AirDropReceiver, AskDecision};
use common::*;
use smoltcp::iface::{Config, Interface, SocketHandle, SocketSet};
use smoltcp::socket::{tcp, udp};
use smoltcp::time::{Duration, Instant};
use smoltcp::wire::{HardwareAddress, IpAddress, IpCidr, IpEndpoint};

const SERVER_MAC: MacAddr = [0x00, 0x11, 0x22, 0x33, 0x44, 0x55];
const PHONE_MAC: MacAddr = [0x06, 0xaa, 0xbb, 0xcc, 0xdd, 0xee];

struct Harness {
    now: Instant,
    server: NetStack,
    phone_dev: AwdlDevice,
    phone: Interface,
    sockets: SocketSet<'static>,
    udp: SocketHandle,
    receiver: Option<Arc<AirDropReceiver>>,
    accepted: usize,
}

impl Harness {
    fn new() -> Self {
        Self::with_config(NetConfig::new(SERVER_MAC))
    }

    fn with_config(net: NetConfig) -> Self {
        let now = Instant::from_millis(1);
        let mut server = NetStack::new(net, now);
        let ll = server.link_local();
        server.set_mdns_responder(MdnsResponder::new(MdnsConfig::new("0123456789ab", "ag-pc", ll)));

        let mut phone_dev = AwdlDevice::new(PHONE_MAC);
        let mut phone = Interface::new(Config::new(HardwareAddress::Ip), &mut phone_dev, now);
        phone.update_ip_addrs(|a| a.push(IpCidr::new(IpAddress::Ipv6(eui64_link_local(PHONE_MAC)), 64)).unwrap());
        phone.join_multicast_group(IpAddress::Ipv6(MDNS_GROUP)).unwrap();

        let mut sockets = SocketSet::new(Vec::new());
        let mut u = udp::Socket::new(
            udp::PacketBuffer::new(vec![udp::PacketMetadata::EMPTY; 8], vec![0; 8192]),
            udp::PacketBuffer::new(vec![udp::PacketMetadata::EMPTY; 8], vec![0; 8192]),
        );
        u.bind(MDNS_PORT).unwrap();
        let udp = sockets.add(u);
        Self { now, server, phone_dev, phone, sockets, udp, receiver: None, accepted: 0 }
    }

    /// 1ms 가상 시간을 진행하며 양쪽 스택을 구동하고 프레임을 교환한다.
    async fn step(&mut self) {
        self.now += Duration::from_millis(1);
        for stream in self.server.poll(self.now) {
            assert_eq!(stream.remote.map(|a| a.ip()), Some(eui64_link_local(PHONE_MAC).into()));
            self.accepted += 1;
            let receiver = self.receiver.clone().expect("수신기 미설정");
            tokio::spawn(async move { receiver.serve_connection(stream).await });
        }
        self.phone.poll(self.now, &mut self.phone_dev, &mut self.sockets);
        while let Some(f) = self.server.device.pop_tx_frame() {
            assert_eq!(&f[6..12], &SERVER_MAC);
            self.phone_dev.push_rx_frame(&f);
        }
        while let Some(f) = self.phone_dev.pop_tx_frame() {
            self.server.device.push_rx_frame(&f);
        }
        for _ in 0..4 {
            tokio::task::yield_now().await;
        }
    }

    async fn mdns_query(&mut self, steps: usize) -> Option<mdns::Message> {
        let q = mdns::build_query(0, &[(mdns::SERVICE, mdns::TYPE_PTR, false)]);
        self.sockets
            .get_mut::<udp::Socket>(self.udp)
            .send_slice(&q, IpEndpoint::new(IpAddress::Ipv6(MDNS_GROUP), MDNS_PORT))
            .unwrap();
        for _ in 0..steps {
            self.step().await;
            if let Ok((data, meta)) = self.sockets.get_mut::<udp::Socket>(self.udp).recv() {
                assert_eq!(meta.endpoint.addr, IpAddress::Ipv6(self.server.link_local()));
                return mdns::parse_message(data);
            }
        }
        None
    }

    /// TCP 소켓으로 요청을 보내고 HTTP 응답 하나를 받는다.
    async fn exchange(&mut self, tcp: SocketHandle, req: &[u8]) -> (u16, Vec<u8>) {
        let mut sent = 0;
        let mut resp = Vec::new();
        for _ in 0..200_000 {
            self.step().await;
            let s = self.sockets.get_mut::<tcp::Socket>(tcp);
            if sent < req.len() && s.can_send() {
                sent += s.send_slice(&req[sent..]).unwrap();
            }
            while s.can_recv() {
                s.recv(|b| {
                    resp.extend_from_slice(b);
                    (b.len(), ())
                })
                .unwrap();
            }
            if let Some(r) = parse_response(&resp) {
                assert_eq!(sent, req.len());
                return r;
            }
        }
        panic!("응답 없음 (sent={sent}/{}, state={})", req.len(), self.sockets.get::<tcp::Socket>(tcp).state());
    }
}

#[test]
fn device_filters_frames() {
    let mut dev = AwdlDevice::new(SERVER_MAC);
    let mut frame = vec![0u8; ETH_HEADER_LEN + 40];
    frame[0..6].copy_from_slice(&SERVER_MAC);
    frame[6..12].copy_from_slice(&PHONE_MAC);
    frame[12..14].copy_from_slice(&ETHERTYPE_IPV6.to_be_bytes());
    frame[ETH_HEADER_LEN] = 0x60;
    frame[ETH_HEADER_LEN + 8..ETH_HEADER_LEN + 24].copy_from_slice(&eui64_link_local(PHONE_MAC).octets());
    assert!(dev.push_rx_frame(&frame));
    let mut truncated = frame.clone();
    truncated[ETH_HEADER_LEN + 5] = 1;
    assert!(!dev.push_rx_frame(&truncated));

    let mut ipv4 = frame.clone();
    ipv4[12..14].copy_from_slice(&0x0800u16.to_be_bytes());
    assert!(!dev.push_rx_frame(&ipv4), "IPv4 거부");

    let mut other = frame.clone();
    other[0..6].copy_from_slice(&[0x02, 9, 9, 9, 9, 9]);
    assert!(!dev.push_rx_frame(&other), "다른 MAC 대상 프레임 거부");

    let mut mcast_src = frame.clone();
    mcast_src[6] |= 0x01;
    assert!(!dev.push_rx_frame(&mcast_src), "멀티캐스트 출발지 거부");

    assert!(!dev.push_rx_frame(&frame[..ETH_HEADER_LEN + 10]), "짧은 프레임 거부");
}

#[tokio::test]
async fn link_local_and_mdns_over_smoltcp() {
    let mut h = Harness::new();
    let ll = h.server.link_local();
    assert!(ll.is_unicast_link_local());
    assert_eq!(ll.segments()[0], 0xfe80);
    assert_eq!(ll, eui64_link_local(SERVER_MAC));

    let msg = h.mdns_query(50).await.expect("mDNS 응답 없음");
    assert!(msg.is_response());
    assert_eq!(msg.records[0].data, RData::Ptr("0123456789ab._airdrop._tcp.local".into()));
    assert!(msg.records.iter().any(|r| r.data == RData::Aaaa(ll)));
    assert!(msg.records.iter().any(|r| matches!(r.data, RData::Srv { port: AIRDROP_PORT, .. })));

    // AW 밖(tx gate 닫힘)에서는 아무 것도 송신하지 않고, 열리면 보류된 응답이 나간다
    h.server.device.set_tx_gate(false);
    assert!(h.mdns_query(20).await.is_none());
    assert_eq!(h.server.device.tx_pending(), 0);
    h.server.device.set_tx_gate(true);
    let mut got = false;
    for _ in 0..20 {
        h.step().await;
        if h.sockets.get_mut::<udp::Socket>(h.udp).recv().is_ok() {
            got = true;
            break;
        }
    }
    assert!(got, "게이트 개방 후 보류된 mDNS 응답이 송신되어야 함");

    // 비요청 알림은 ff02::fb로
    h.server.announce();
    let mut announced = false;
    for _ in 0..20 {
        h.step().await;
        if let Ok((data, _)) = h.sockets.get_mut::<udp::Socket>(h.udp).recv() {
            announced = mdns::parse_message(data).unwrap().answer_count == 4;
            break;
        }
    }
    assert!(announced);
}

#[tokio::test]
async fn discover_ask_upload_over_smoltcp_tcp() {
    let dir = tempfile::tempdir().unwrap();
    let (receiver, ask_rx, _events) = AirDropReceiver::new(config(dir.path()));
    let _ui = spawn_ui(ask_rx, AskDecision::Accept);
    let mut h = Harness::new();
    h.receiver = Some(receiver);

    let mut s = tcp::Socket::new(tcp::SocketBuffer::new(vec![0; 256 * 1024]), tcp::SocketBuffer::new(vec![0; 256 * 1024]));
    s.set_nagle_enabled(false);
    s.connect(h.phone.context(), (IpAddress::Ipv6(h.server.link_local()), AIRDROP_PORT), 49152).unwrap();
    let tcp = h.sockets.add(s);

    let (status, body) = h.exchange(tcp, &request("POST", "/Discover", &plist_bytes(Default::default()))).await;
    assert_eq!(status, 200);
    assert_eq!(plist_dict(&body).get("ReceiverComputerName").and_then(plist::Value::as_string), Some("AG-PC"));
    assert_eq!(h.accepted, 1);
    assert_eq!(h.server.active_connections(), 1);

    let (status, _) = h.exchange(tcp, &request("POST", "/Ask", &ask_body("IMG_0002.HEIC"))).await;
    assert_eq!(status, 200);

    // 여러 TCP 세그먼트·윈도우에 걸친 업로드 (≈600KB 비압축 → 소켓 버퍼 초과, 배압 경로 검증)
    let data: Vec<u8> = (0..600_000u32).map(|i| (i.wrapping_mul(2654435761) >> 24) as u8).collect();
    let archive = CpioWriter::new().file("IMG_0002.HEIC", &data).finish();
    let (status, _) = h.exchange(tcp, &chunked_request("POST", "/Upload", &archive, 16 * 1024)).await;
    assert_eq!(status, 200);
    assert_eq!(std::fs::read(dir.path().join("IMG_0002.HEIC")).unwrap(), data);
    assert_eq!(h.accepted, 1, "keep-alive로 같은 연결을 재사용해야 함");

    // 클라이언트 종료 → 서버 소켓 정리
    h.sockets.get_mut::<tcp::Socket>(tcp).close();
    for _ in 0..2000 {
        h.step().await;
        if h.server.active_connections() == 0 {
            break;
        }
    }
    assert_eq!(h.server.active_connections(), 0, "종료된 연결은 정리되어야 함");
}

fn phone_connect(h: &mut Harness, local_port: u16) -> SocketHandle {
    let mut s = tcp::Socket::new(tcp::SocketBuffer::new(vec![0; 8192]), tcp::SocketBuffer::new(vec![0; 8192]));
    s.connect(h.phone.context(), (IpAddress::Ipv6(h.server.link_local()), AIRDROP_PORT), local_port).unwrap();
    h.sockets.add(s)
}

#[tokio::test]
async fn ask_reaches_ui_on_new_connection_after_discover_peer_reset() {
    let dir = tempfile::tempdir().unwrap();
    let (receiver, mut asks, _events) = AirDropReceiver::new(config(dir.path()));
    let mut h = Harness::new();
    h.receiver = Some(receiver);
    let discover = phone_connect(&mut h, 51083);
    let (status, _) = h.exchange(discover, &request("POST", "/Discover", &plist_bytes(Default::default()))).await;
    assert_eq!(status, 200);
    h.sockets.get_mut::<tcp::Socket>(discover).abort();
    for _ in 0..10 {
        h.step().await;
    }
    assert_eq!(h.server.active_connections(), 0);

    let ask = phone_connect(&mut h, 51084);
    let post = request("POST", "/Ask", &ask_body("photo.jpg"));
    let ((status, _), ()) = tokio::join!(h.exchange(ask, &post), async {
        let prompt = asks.recv().await.unwrap();
        assert_eq!(prompt.info.files[0].name, "photo.jpg");
        assert!(prompt.respond(AskDecision::Accept));
    });
    assert_eq!(status, 200);
    assert_eq!(h.accepted, 2);
}

/// 수립·반개방 TCP 연결 총수는 `max_connections`를 넘지 않고, 초과 SYN은 거절된다.
#[tokio::test]
async fn tcp_connection_cap_is_enforced() {
    let dir = tempfile::tempdir().unwrap();
    let (receiver, ask_rx, _events) = AirDropReceiver::new(config(dir.path()));
    let _ui = spawn_ui(ask_rx, AskDecision::Accept);
    let mut cfg = NetConfig::new(SERVER_MAC);
    cfg.max_connections = 2;
    let mut h = Harness::with_config(cfg);
    h.receiver = Some(receiver);

    let socks: Vec<_> = (0..5).map(|i| phone_connect(&mut h, 50000 + i)).collect();
    for _ in 0..500 {
        h.step().await;
        assert!(h.server.active_connections() + h.server.half_open_connections() <= 2);
    }
    assert_eq!(h.accepted, 2);
    let established = socks.iter().filter(|s| h.sockets.get::<tcp::Socket>(**s).state() == tcp::State::Established).count();
    assert_eq!(established, 2);
}

/// SYN-ACK이 나가지 못한 반개방 연결은 앱에 넘겨지지 않고 `syn_timeout` 후 정리된다.
#[tokio::test]
async fn half_open_connections_are_not_accepted_and_expire() {
    let mut cfg = NetConfig::new(SERVER_MAC);
    cfg.max_connections = 2;
    cfg.syn_timeout = Duration::from_millis(100);
    let mut h = Harness::with_config(cfg);
    h.server.device.set_tx_gate(false);
    for i in 0..4 {
        phone_connect(&mut h, 51000 + i);
    }
    for _ in 0..20 {
        h.step().await;
        assert!(h.server.half_open_connections() <= 2);
    }
    assert_eq!(h.server.half_open_connections(), 2, "SynReceived 소켓은 반개방으로 집계");
    assert_eq!(h.accepted, 0, "Established 전에는 연결을 앱에 넘기지 않음");
    assert_eq!(h.server.active_connections(), 0);
    for _ in 0..150 {
        h.step().await;
    }
    assert_eq!(h.accepted, 0);
    assert!(h.server.half_open_connections() < 2, "만료된 반개방 연결은 정리되어야 함");
}

#[test]
fn neighbor_solicitation_receives_valid_neighbor_advertisement() {
    use airdrop_stack::net::{AwdlDevice, ETHERTYPE_IPV6, eui64_link_local, multicast_mac};

    let server_mac = [0x02, 0x11, 0x22, 0x33, 0x44, 0x55];
    let phone_mac = [0x02, 0xaa, 0xbb, 0xcc, 0xdd, 0xee];
    let server_ip = eui64_link_local(server_mac);
    let phone_ip = eui64_link_local(phone_mac);
    let snmc = std::net::Ipv6Addr::new(
        0xff02, 0, 0, 0, 0, 1, 0xff00 | (server_ip.octets()[13] as u16),
        u16::from_be_bytes([server_ip.octets()[14], server_ip.octets()[15]]),
    );

    let mut dev = AwdlDevice::new(server_mac);
    let mut ns = Vec::new();
    ns.extend_from_slice(&multicast_mac(&snmc));
    ns.extend_from_slice(&phone_mac);
    ns.extend_from_slice(&ETHERTYPE_IPV6.to_be_bytes());
    ns.extend_from_slice(&[0x60, 0, 0, 0]);
    ns.extend_from_slice(&32u16.to_be_bytes());
    ns.push(58); // ICMPv6
    ns.push(255); // Hop Limit 255
    ns.extend_from_slice(&phone_ip.octets());
    ns.extend_from_slice(&snmc.octets());
    // ICMPv6 NS (Type 135) + Source Link-Layer Address option
    ns.extend_from_slice(&[135, 0, 0, 0, 0, 0, 0, 0]);
    ns.extend_from_slice(&server_ip.octets());
    ns.extend_from_slice(&[1, 1]);
    ns.extend_from_slice(&phone_mac);

    assert!(!dev.push_rx_frame(&ns));
    assert_eq!(dev.ndp_na_sent(), 0);
    smoltcp::wire::Icmpv6Packet::new_unchecked(&mut ns[ETH_HEADER_LEN + 40..])
        .fill_checksum(&phone_ip, &snmc);
    assert!(dev.push_rx_frame(&ns));
    assert_eq!(dev.ndp_na_sent(), 1);
    let reply = dev.pop_tx_frame().expect("NA 프레임 생성");
    assert_eq!(&reply[0..6], &phone_mac);
    assert_eq!(&reply[6..12], &server_mac);
    let ip = &reply[14..];
    assert_eq!(ip[6], 58);
    assert_eq!(ip[7], 255);
    assert_eq!(&ip[8..24], &server_ip.octets());
    assert_eq!(&ip[24..40], &phone_ip.octets());
    let icmp = &ip[40..];
    assert_eq!(icmp[0], 136); // Neighbor Advertisement
    assert_eq!(icmp[4], 0x60); // Solicited | Override
    assert_eq!(&icmp[8..24], &server_ip.octets());
    assert_eq!(&icmp[24..32], &[2, 1, 0x02, 0x11, 0x22, 0x33, 0x44, 0x55]);
    // RFC 4443 체크섬 검증: pseudo-header + NA 합산 시 0xFFFF
    let mut sum: u32 = 0;
    for word in server_ip.segments().into_iter().chain(phone_ip.segments()) {
        sum += u32::from(word);
    }
    sum += (icmp.len() as u32) + 58;
    for word in icmp.as_chunks::<2>().0 {
        sum += u32::from(u16::from_be_bytes(*word));
    }
    while (sum >> 16) != 0 {
        sum = (sum & 0xFFFF) + (sum >> 16);
    }
    assert_eq!(sum as u16, 0xFFFF);
}
