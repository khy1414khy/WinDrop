//! AWDL 데이터 프레임 ↔ smoltcp 유저모드 IPv6 스택 어댑터.
//!
//! - 링크 계층은 `awdl-core`가 802.11/LLC를 벗겨 넘겨주는 Ethernet II 형태
//!   (`dst(6) | src(6) | ethertype(2) | payload`) 프레임으로 주고받는다.
//! - smoltcp는 `Medium::Ip`로 구동하고, 어댑터([`AwdlDevice`])가 정적/학습 이웃
//!   테이블로 MAC을 직접 결정한다. AWDL에는 NDP 응답이 보장되지 않으므로 smoltcp의
//!   neighbor cache(60초 만료)에 의존하지 않는 "정적 피어 이웃 엔트리"가 된다.
//! - AW(Availability Window) 밖에서는 [`AwdlDevice::set_tx_gate`]로 송신을 막아
//!   smoltcp가 공중에 나가지 못할 재전송을 쏟아내지 않도록 한다.

use std::borrow::Cow;
use std::collections::{HashMap, VecDeque};
use std::io;
use std::net::{Ipv6Addr, SocketAddr, SocketAddrV6};
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll, Waker};

use bytes::{Buf, Bytes};
use smoltcp::iface::{Config, Interface, PollIngressSingleResult, SocketHandle, SocketSet};
use smoltcp::phy::{Device, DeviceCapabilities, Medium};
use smoltcp::socket::{tcp, udp};
use smoltcp::time::{Duration, Instant};
use smoltcp::wire::{HardwareAddress, IpAddress, IpCidr, IpEndpoint, IpListenEndpoint};
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio::sync::{Notify, mpsc, oneshot};

use crate::mdns::{DiscoveredPeer, MdnsResponder, PeerResolver, ReplyDest};

pub type MacAddr = [u8; 6];

pub const ETHERTYPE_IPV6: u16 = 0x86DD;
pub const ETH_HEADER_LEN: usize = 14;
pub const MDNS_PORT: u16 = 5353;
pub const AIRDROP_PORT: u16 = 8770;
pub const MDNS_GROUP: Ipv6Addr = Ipv6Addr::new(0xff02, 0, 0, 0, 0, 0, 0, 0xfb);

/// EUI-64(U/L 비트 반전)로 MAC에서 `fe80::/64` 링크-로컬 주소를 만든다.
pub fn eui64_link_local(mac: MacAddr) -> Ipv6Addr {
    Ipv6Addr::new(
        0xfe80,
        0,
        0,
        0,
        u16::from_be_bytes([mac[0] ^ 0x02, mac[1]]),
        u16::from_be_bytes([mac[2], 0xff]),
        u16::from_be_bytes([0xfe, mac[3]]),
        u16::from_be_bytes([mac[4], mac[5]]),
    )
}

/// EUI-64 기반 링크-로컬 주소에서 MAC을 역산한다.
pub fn mac_from_eui64(addr: &Ipv6Addr) -> Option<MacAddr> {
    let o = addr.octets();
    if o[..8] != [0xfe, 0x80, 0, 0, 0, 0, 0, 0] || o[11] != 0xff || o[12] != 0xfe {
        return None;
    }
    Some([o[8] ^ 0x02, o[9], o[10], o[13], o[14], o[15]])
}

/// IPv6 멀티캐스트 → `33:33:xx:xx:xx:xx`.
pub fn multicast_mac(addr: &Ipv6Addr) -> MacAddr {
    let o = addr.octets();
    [0x33, 0x33, o[12], o[13], o[14], o[15]]
}

fn icmpv6_checksum(src: &Ipv6Addr, dst: &Ipv6Addr, icmp: &[u8]) -> u16 {
    let mut sum: u32 = 0;
    for word in src.segments().into_iter().chain(dst.segments()) {
        sum += u32::from(word);
    }
    let len = icmp.len() as u32;
    sum += (len >> 16) + (len & 0xFFFF);
    sum += 58u32; // Next Header = ICMPv6
    let (words, rest) = icmp.as_chunks::<2>();
    for word in words {
        sum += u32::from(u16::from_be_bytes(*word));
    }
    if let &[rem] = rest {
        sum += u16::from_be_bytes([rem, 0]) as u32;
    }
    while (sum >> 16) != 0 {
        sum = (sum & 0xFFFF) + (sum >> 16);
    }
    let csum = !(sum as u16);
    if csum == 0 { 0xFFFF } else { csum }
}

/// smoltcp 시각을 mDNS 해석기가 쓰는 음이 아닌 밀리초로 바꾼다.
fn smol_millis(now: Instant) -> u64 {
    u64::try_from(now.total_millis()).unwrap_or(0)
}

/// smoltcp `Device` 구현. 큐 기반이라 실제 USB I/O와 분리되어 있다.
pub struct AwdlDevice {
    mac: MacAddr,
    link_local: Ipv6Addr,
    mtu: usize,
    rx_queue: VecDeque<Vec<u8>>,
    tx_queue: VecDeque<Vec<u8>>,
    neighbors: Neighbors,
    tx_gate_open: bool,
    max_queue: usize,
    ndp_na_sent: u64,
    /// 마지막 egress 이후 큐에 넣은 벌크(풀사이즈급) TCP 데이터 세그먼트 수.
    rx_bulk_segments: usize,
    /// 마지막 egress 이후 즉시 응답이 필요한 TCP 패킷(SYN/FIN/RST, 짧은 세그먼트, 순수 ACK)을 받았는지.
    rx_prompt: bool,
}

/// 이 크기 이상의 TCP 페이로드만 "벌크 수신"으로 보고 ACK를 묶는다. 더 짧은 세그먼트는
/// 쓰기 버스트의 끝이거나 핸드셰이크·요청/응답 패킷이므로 ACK를 미루지 않는다.
const BULK_SEGMENT_MIN_PAYLOAD: usize = 1000;

/// `ip`는 확장 헤더 없는 IPv6 패킷(고정 헤더 40바이트 이상 보장). TCP가 아니면 `None`.
fn tcp_segment_is_bulk(ip: &[u8]) -> Option<bool> {
    const NEXT_HEADER_TCP: u8 = 6;
    const SYN_FIN_RST: u8 = 0x07;
    if ip[6] != NEXT_HEADER_TCP {
        return None;
    }
    let tcp = &ip[40..];
    if tcp.len() < 20 {
        return Some(false);
    }
    let header = usize::from(tcp[12] >> 4) * 4;
    Some(tcp[13] & SYN_FIN_RST == 0 && tcp.len() >= header + BULK_SEGMENT_MIN_PAYLOAD)
}

const LEARNED_NEIGHBOR_CAP: usize = 64;
const LEARNED_NEIGHBOR_TTL: std::time::Duration = std::time::Duration::from_secs(180);

#[derive(Default)]
struct Neighbors {
    statics: HashMap<Ipv6Addr, MacAddr>,
    learned: HashMap<Ipv6Addr, (MacAddr, std::time::Instant)>,
}

impl Neighbors {
    fn resolve(&self, dst: &Ipv6Addr) -> Option<MacAddr> {
        if dst.is_multicast() {
            return Some(multicast_mac(dst));
        }
        let now = std::time::Instant::now();
        self.statics
            .get(dst)
            .copied()
            .or_else(|| {
                self.learned
                    .get(dst)
                    .filter(|(_, seen)| now.saturating_duration_since(*seen) < LEARNED_NEIGHBOR_TTL)
                    .map(|(mac, _)| *mac)
            })
            .or_else(|| mac_from_eui64(dst))
    }

    fn learn(&mut self, ip: Ipv6Addr, mac: MacAddr, now: std::time::Instant) {
        if self.statics.contains_key(&ip) {
            return;
        }
        if !self.learned.contains_key(&ip) && self.learned.len() >= LEARNED_NEIGHBOR_CAP {
            self.learned
                .retain(|_, (_, seen)| now.saturating_duration_since(*seen) < LEARNED_NEIGHBOR_TTL);
            while self.learned.len() >= LEARNED_NEIGHBOR_CAP {
                let Some(oldest) = self.learned.iter().min_by_key(|(_, (_, t))| *t).map(|(k, _)| *k) else {
                    break;
                };
                self.learned.remove(&oldest);
            }
        }
        self.learned.insert(ip, (mac, now));
    }
}

impl AwdlDevice {
    pub fn new(mac: MacAddr) -> Self {
        Self {
            mac,
            link_local: eui64_link_local(mac),
            mtu: 1452,
            rx_queue: VecDeque::new(),
            tx_queue: VecDeque::new(),
            neighbors: Neighbors::default(),
            tx_gate_open: true,
            max_queue: 1024,
            rx_bulk_segments: 0,
            rx_prompt: false,
            ndp_na_sent: 0,
        }
    }

    pub fn ndp_na_sent(&self) -> u64 {
        self.ndp_na_sent
    }

    pub fn mac(&self) -> MacAddr {
        self.mac
    }

    /// 피어의 IPv6 → MAC 정적 이웃 엔트리를 등록한다 (만료 없음).
    pub fn add_static_neighbor(&mut self, ip: Ipv6Addr, mac: MacAddr) {
        self.neighbors.statics.insert(ip, mac);
    }

    /// AWDL 피어 MAC을 EUI-64 링크-로컬 주소와 함께 정적 등록한다 (명시적 설정·테스트용).
    pub fn add_static_peer(&mut self, mac: MacAddr) -> Ipv6Addr {
        let ip = eui64_link_local(mac);
        self.add_static_neighbor(ip, mac);
        ip
    }

    /// 무선으로 발견한 AWDL 피어를 크기·수명이 제한된 학습 캐시에 등록한다.
    pub fn learn_peer(&mut self, mac: MacAddr) -> Ipv6Addr {
        let ip = eui64_link_local(mac);
        self.neighbors.learn(ip, mac, std::time::Instant::now());
        ip
    }

    /// AW 진입/이탈에 맞춰 송신 허용 여부를 바꾼다.
    pub fn set_tx_gate(&mut self, open: bool) {
        self.tx_gate_open = open;
    }

    /// AWDL 계층에서 받은 Ethernet II 프레임을 넣는다. 수용 여부를 반환.
    pub fn push_rx_frame(&mut self, frame: &[u8]) -> bool {
        self.enqueue_rx_frame(Cow::Borrowed(frame))
    }

    /// Transfer a decoded Ethernet frame to smoltcp without copying its IPv6 payload.
    pub fn push_rx_frame_owned(&mut self, frame: Vec<u8>) -> bool {
        self.enqueue_rx_frame(Cow::Owned(frame))
    }

    fn enqueue_rx_frame(&mut self, frame: Cow<'_, [u8]>) -> bool {
        if frame.len() < ETH_HEADER_LEN + 40 || self.rx_queue.len() >= self.max_queue {
            return false;
        }
        let dst: MacAddr = frame[0..6].try_into().unwrap();
        let src: MacAddr = frame[6..12].try_into().unwrap();
        let ethertype = u16::from_be_bytes([frame[12], frame[13]]);
        if ethertype != ETHERTYPE_IPV6 {
            return false;
        }
        let for_us = dst == self.mac || dst == [0xff; 6] || (dst[0] == 0x33 && dst[1] == 0x33);
        if !for_us || src[0] & 0x01 != 0 {
            return false;
        }
        let ip = &frame[ETH_HEADER_LEN..];
        if ip[0] >> 4 != 6 {
            return false;
        }
        let payload_len = u16::from_be_bytes([ip[4], ip[5]]) as usize;
        let Some(ip) = ip.get(..40 + payload_len) else { return false };
        let src_ip = Ipv6Addr::from(<[u8; 16]>::try_from(&ip[8..24]).unwrap());
        // smoltcp `Medium::Ip`는 ICMPv6 Neighbor Solicitation(Type 135)에 응답하지 않으므로,
        // iOS `awdl0`이 TCP SYN 전에 보내는 NS에 직접 Neighbor Advertisement(Type 136)를 응답한다.
        let Ok(handled) = self.maybe_reply_neighbor_solicitation(src, src_ip, ip) else { return false };
        if src_ip.is_unicast_link_local() {
            self.neighbors.learn(src_ip, src, std::time::Instant::now());
        }
        if !handled {
            match tcp_segment_is_bulk(ip) {
                Some(true) => self.rx_bulk_segments += 1,
                Some(false) => self.rx_prompt = true,
                None => {}
            }
            let len = ETH_HEADER_LEN + ip.len();
            let packet = match frame {
                Cow::Owned(mut bytes) => {
                    bytes.truncate(len);
                    bytes
                }
                Cow::Borrowed(bytes) => bytes[..len].to_vec(),
            };
            self.rx_queue.push_back(packet);
        }
        true
    }

    fn maybe_reply_neighbor_solicitation(&mut self, src_mac: MacAddr, src_ip: Ipv6Addr, ip: &[u8]) -> Result<bool, ()> {
        const NEXT_HEADER_ICMPV6: u8 = 58;
        const ICMPV6_NS: u8 = 135;
        const ICMPV6_NA: u8 = 136;
        const OPT_TARGET_LLADDR: u8 = 2;

        if ip.len() < 40 + 24 || ip[0] >> 4 != 6 || ip[6] != NEXT_HEADER_ICMPV6 || ip[7] != 255 {
            return Ok(false);
        }
        let icmp = &ip[40..];
        if icmp[0] != ICMPV6_NS || icmp[1] != 0 {
            return Ok(false);
        }
        let target = Ipv6Addr::from(<[u8; 16]>::try_from(&icmp[8..24]).unwrap());
        if target != self.link_local {
            return Ok(false);
        }
        let dst_ip = Ipv6Addr::from(<[u8; 16]>::try_from(&ip[24..40]).unwrap());
        if icmpv6_checksum(&src_ip, &dst_ip, icmp) != 0xffff {
            return Err(());
        }
        if self.tx_queue.len() >= self.max_queue {
            return Ok(true);
        }

        let (dst_ip, dst_mac, flags) = if src_ip.is_unspecified() {
            let all_nodes = Ipv6Addr::new(0xff02, 0, 0, 0, 0, 0, 0, 1);
            (all_nodes, multicast_mac(&all_nodes), 0x20u8) // Override
        } else {
            (src_ip, src_mac, 0x60u8) // Solicited | Override
        };

        let mut na = [0u8; 32];
        na[0] = ICMPV6_NA;
        na[1] = 0;
        na[4] = flags;
        na[8..24].copy_from_slice(&self.link_local.octets());
        na[24] = OPT_TARGET_LLADDR;
        na[25] = 1; // 8 bytes
        na[26..32].copy_from_slice(&self.mac);

        let csum = icmpv6_checksum(&self.link_local, &dst_ip, &na);
        na[2..4].copy_from_slice(&csum.to_be_bytes());

        let mut frame = Vec::with_capacity(ETH_HEADER_LEN + 40 + na.len());
        frame.extend_from_slice(&dst_mac);
        frame.extend_from_slice(&self.mac);
        frame.extend_from_slice(&ETHERTYPE_IPV6.to_be_bytes());
        frame.extend_from_slice(&[0x60, 0x00, 0x00, 0x00]);
        frame.extend_from_slice(&(na.len() as u16).to_be_bytes());
        frame.push(NEXT_HEADER_ICMPV6);
        frame.push(255); // Hop Limit = 255 (RFC 4861 필수)
        frame.extend_from_slice(&self.link_local.octets());
        frame.extend_from_slice(&dst_ip.octets());
        frame.extend_from_slice(&na);

        self.tx_queue.push_back(frame);
        self.ndp_na_sent += 1;
        log::info!("ICMPv6 Neighbor Solicitation ({src_ip}) -> Neighbor Advertisement sent");
        Ok(true)
    }

    /// AWDL 계층으로 보낼 Ethernet II 프레임을 꺼낸다.
    pub fn pop_tx_frame(&mut self) -> Option<Vec<u8>> {
        self.tx_queue.pop_front()
    }

    /// 송신 창이 닫힌 경우 꺼낸 프레임을 큐의 맨 앞에 돌려놓는다.
    pub fn requeue_tx_frame(&mut self, frame: Vec<u8>) {
        self.tx_queue.push_front(frame);
    }

    pub fn tx_pending(&self) -> usize {
        self.tx_queue.len()
    }
}

pub struct AwdlRxToken(Vec<u8>);

pub struct AwdlTxToken<'a> {
    mac: MacAddr,
    queue: &'a mut VecDeque<Vec<u8>>,
    neighbors: &'a Neighbors,
}

impl smoltcp::phy::RxToken for AwdlRxToken {
    fn consume<R, F: FnOnce(&[u8]) -> R>(self, f: F) -> R {
        f(&self.0[ETH_HEADER_LEN..])
    }
}

impl smoltcp::phy::TxToken for AwdlTxToken<'_> {
    fn consume<R, F: FnOnce(&mut [u8]) -> R>(self, len: usize, f: F) -> R {
        let mut frame = vec![0u8; ETH_HEADER_LEN + len];
        let r = f(&mut frame[ETH_HEADER_LEN..]);
        let ip = &frame[ETH_HEADER_LEN..];
        if ip.len() < 40 || ip[0] >> 4 != 6 {
            return r;
        }
        let dst_ip = Ipv6Addr::from(<[u8; 16]>::try_from(&ip[24..40]).unwrap());
        match self.neighbors.resolve(&dst_ip) {
            Some(dst_mac) => {
                frame[0..6].copy_from_slice(&dst_mac);
                frame[6..12].copy_from_slice(&self.mac);
                frame[12..14].copy_from_slice(&ETHERTYPE_IPV6.to_be_bytes());
                self.queue.push_back(frame);
            }
            None => log::debug!("Dropping packet with unknown neighbor MAC: {dst_ip}"),
        }
        r
    }
}

impl Device for AwdlDevice {
    type RxToken<'a> = AwdlRxToken;
    type TxToken<'a> = AwdlTxToken<'a>;

    fn receive(&mut self, _timestamp: Instant) -> Option<(Self::RxToken<'_>, Self::TxToken<'_>)> {
        if self.tx_queue.len() >= self.max_queue {
            return None;
        }
        let packet = self.rx_queue.pop_front()?;
        Some((
            AwdlRxToken(packet),
            AwdlTxToken { mac: self.mac, queue: &mut self.tx_queue, neighbors: &self.neighbors },
        ))
    }

    fn transmit(&mut self, _timestamp: Instant) -> Option<Self::TxToken<'_>> {
        if !self.tx_gate_open || self.tx_queue.len() >= self.max_queue {
            return None;
        }
        Some(AwdlTxToken { mac: self.mac, queue: &mut self.tx_queue, neighbors: &self.neighbors })
    }

    fn capabilities(&self) -> DeviceCapabilities {
        let mut caps = DeviceCapabilities::default();
        caps.medium = Medium::Ip;
        caps.max_transmission_unit = self.mtu;
        caps
    }
}

/// TCP/스택 튜닝 값.
#[derive(Debug, Clone)]
pub struct NetConfig {
    pub mac: MacAddr,
    /// TCP 수신 버퍼. 64KB 초과 시 smoltcp가 자동으로 window scale 옵션을 협상한다.
    pub tcp_rx_buffer: usize,
    pub tcp_tx_buffer: usize,
    pub outbound_tcp_segment_limit: Option<usize>,
    /// 동시에 Listen 상태로 둘 소켓 수.
    pub listen_backlog: usize,
    /// Listen + 반개방(`SynReceived`) + 수립된 연결을 합친 TCP 소켓 총수 상한.
    /// 상한에 도달하면 Listen 소켓을 보충하지 않으므로 새 SYN은 RST로 거절된다.
    pub max_connections: usize,
    /// 반개방 연결이 `Established`에 도달해야 하는 시간. 초과 시 중단한다.
    pub syn_timeout: Duration,
    pub ack_delay: Option<Duration>,
    /// 수신 전용 벌크 구간에서 누적 ACK 하나로 묶을 풀사이즈 세그먼트 수.
    /// smoltcp 0.12는 미확인 데이터가 1 MSS를 넘으면 `ack_delay`와 무관하게 즉시 ACK하므로
    /// (≈2 세그먼트당 ACK 1개), 그 사이의 egress를 잠시 보류해 반이중 매체의 ACK 점유를 줄인다.
    pub ack_coalesce_segments: usize,
    /// 묶음 ACK를 보류할 수 있는 최대 시간. `None`이면 ACK 묶기를 끈다.
    pub ack_coalesce_delay: Option<Duration>,
    /// 무응답 연결 종료 시간. AW 공백(수백 ms)을 견디도록 넉넉히 둔다.
    pub tcp_timeout: Option<Duration>,
    pub keep_alive: Option<Duration>,
    /// 사전 등록할 AWDL 피어 MAC (EUI-64 링크-로컬과 함께 정적 이웃으로 등록).
    pub static_peers: Vec<MacAddr>,
}

impl NetConfig {
    pub fn new(mac: MacAddr) -> Self {
        Self {
            mac,
            tcp_rx_buffer: 512 * 1024,
            tcp_tx_buffer: 512 * 1024,
            outbound_tcp_segment_limit: None,
            listen_backlog: 2,
            max_connections: 8,
            syn_timeout: Duration::from_secs(15),
            ack_delay: Some(Duration::from_millis(2)),
            ack_coalesce_segments: 8,
            ack_coalesce_delay: Some(Duration::from_millis(4)),
            tcp_timeout: Some(Duration::from_secs(60)),
            keep_alive: Some(Duration::from_secs(15)),
            static_peers: Vec::new(),
        }
    }
}

/// 앱→스택 송신 채널 최대 대기 바이트 (배압 상한: 256 KiB).
/// 이 상한 덕분에 대용량 파일 송신 시 UI 진행률과 실제 무선 전송률이 동기화되면서도 5 GHz 버스트가 마르지 않는다.
const TX_IN_FLIGHT_CAP: usize = 256 * 1024;

// Leave further data in the TCP socket while the radio is busy or outside its window.
const TX_BURST_FRAMES: usize = 16;

struct Conn {
    handle: SocketHandle,
    to_app: Option<mpsc::Sender<Vec<u8>>>,
    from_app: mpsc::UnboundedReceiver<Vec<u8>>,
    pending_tx: Bytes,
    tx_in_flight: Arc<AtomicUsize>,
    tx_waker: Arc<Mutex<Option<Waker>>>,
    tx_closed: Arc<AtomicBool>,
    app_closed: bool,
}

impl Conn {
    fn wake_writer(&self) {
        if let Ok(mut guard) = self.tx_waker.lock()
            && let Some(w) = guard.take()
        {
            w.wake();
        }
    }
}

impl Drop for Conn {
    fn drop(&mut self) {
        self.tx_closed.store(true, Ordering::Release);
        self.wake_writer();
    }
}

/// smoltcp 인터페이스 + 소켓 + mDNS 응답기를 묶은 유저모드 스택.
///
/// 호출자(앱)는 프레임을 [`AwdlDevice::push_rx_frame`]으로 넣고 [`NetStack::poll`]을 부른 뒤
/// [`AwdlDevice::pop_tx_frame`]으로 송신 프레임을 꺼낸다. 새 TCP 연결은
/// [`TcpBridgeStream`]으로 반환되어 tokio에서 TLS/HTTP를 처리할 수 있다.
pub struct NetStack {
    pub device: AwdlDevice,
    iface: Interface,
    sockets: SocketSet<'static>,
    config: NetConfig,
    link_local: Ipv6Addr,
    mdns_socket: SocketHandle,
    mdns: Option<MdnsResponder>,
    listeners: Vec<SocketHandle>,
    /// Listen을 벗어났지만 아직 `Established`가 아닌 소켓과 그 마감 시각.
    half_open: Vec<(SocketHandle, Instant)>,
    /// 아웃바운드 `connect()` 대기 중인 소켓과 응답 채널.
    pending_connects: Vec<(SocketHandle, Instant, oneshot::Sender<io::Result<TcpBridgeStream>>)>,
    next_ephemeral_port: u16,
    discovered_peers: Vec<DiscoveredPeer>,
    departed_peers: Vec<(String, Ipv6Addr)>,
    /// PTR만 먼저 도착한 피어를 보류하고 SRV/AAAA 후속 질의로 해석하는 2단계 해석기.
    resolver: PeerResolver,
    conns: Vec<Conn>,
    notify: Arc<Notify>,
    /// 묶음 ACK 보류가 시작된 시각. egress를 실행하면 해제된다.
    ack_hold_since: Option<Instant>,
}

impl NetStack {
    pub fn new(config: NetConfig, now: Instant) -> Self {
        let mut device = AwdlDevice::new(config.mac);
        for peer in &config.static_peers {
            device.add_static_peer(*peer);
        }
        let mut iface_config = Config::new(HardwareAddress::Ip);
        iface_config.random_seed = u64::from_le_bytes([config.mac[0], config.mac[1], config.mac[2], config.mac[3], config.mac[4], config.mac[5], 0, 0])
            ^ now.total_micros() as u64;
        let mut iface = Interface::new(iface_config, &mut device, now);
        let link_local = eui64_link_local(config.mac);
        iface.update_ip_addrs(|addrs| {
            addrs.push(IpCidr::new(IpAddress::Ipv6(link_local), 64)).expect("주소 슬롯");
        });
        if let Err(e) = iface.join_multicast_group(IpAddress::Ipv6(MDNS_GROUP)) {
            log::warn!("ff02::fb multicast join failed: {e:?}");
        }

        let mut sockets = SocketSet::new(Vec::new());
        let mut udp_socket = udp::Socket::new(
            udp::PacketBuffer::new(vec![udp::PacketMetadata::EMPTY; 32], vec![0; 32 * 1024]),
            udp::PacketBuffer::new(vec![udp::PacketMetadata::EMPTY; 32], vec![0; 32 * 1024]),
        );
        // RFC 6762 §11: Apple mDNSResponder는 Hop Limit 255가 아닌 멀티캐스트 응답을 폐기할 수 있다.
        udp_socket.set_hop_limit(Some(255));
        udp_socket.bind(IpListenEndpoint { addr: None, port: MDNS_PORT }).expect("mDNS 바인드");
        let mdns_socket = sockets.add(udp_socket);

        let mut stack = Self {
            device,
            iface,
            sockets,
            config,
            link_local,
            mdns_socket,
            mdns: None,
            listeners: Vec::new(),
            half_open: Vec::new(),
            pending_connects: Vec::new(),
            next_ephemeral_port: 49152,
            discovered_peers: Vec::new(),
            departed_peers: Vec::new(),
            resolver: PeerResolver::new(),
            conns: Vec::new(),
            notify: Arc::new(Notify::new()),
            ack_hold_since: None,
        };
        stack.refill_listeners();
        stack
    }

    pub fn link_local(&self) -> Ipv6Addr {
        self.link_local
    }

    pub fn set_mdns_responder(&mut self, responder: MdnsResponder) {
        self.mdns = Some(responder);
    }

    /// 앱 측 스트림이 데이터를 쓰거나 읽어서 `poll`이 필요해지면 깨어나는 알림.
    pub fn notifier(&self) -> Arc<Notify> {
        self.notify.clone()
    }

    pub fn active_connections(&self) -> usize {
        self.conns.len()
    }

    /// 핸드셰이크 중(`SynReceived` 등)인 TCP 연결 수.
    pub fn half_open_connections(&self) -> usize {
        self.half_open.len()
    }

    /// 다음 `poll`까지 기다려도 되는 시간.
    pub fn poll_delay(&mut self, now: Instant) -> Option<Duration> {
        let iface = self.iface.poll_delay(now, &self.sockets);
        // 보류 중인 mDNS 해석(후속 질의·폴백 확정) 마감도 반영한다
        let resolver = self
            .resolver
            .next_deadline_ms()
            .map(|at| Duration::from_millis(at.saturating_sub(smol_millis(now))));
        let handshake = self.half_open.iter().map(|(_, at)| at)
            .chain(self.pending_connects.iter().map(|(_, at, _)| at))
            .min().map(|at| (*at).max(now) - now);
        // 보류 중인 묶음 ACK는 마감 시각에 반드시 내보낸다
        let held_ack = self.held_ack_delay(now);
        [iface, resolver, handshake, held_ack].into_iter().flatten().min()
    }

    /// mDNS 알림 패킷을 멀티캐스트로 송신한다.
    pub fn announce(&mut self) {
        if let Some(packet) = self.mdns.as_ref().map(MdnsResponder::announcement) {
            self.queue_mdns_multicast(&packet);
        }
    }

    /// Withdraw the service before the final poll so queued queries cannot reannounce it.
    pub fn goodbye(&mut self) {
        if let Some(responder) = self.mdns.take() {
            self.queue_mdns_multicast(&responder.goodbye().packet);
        }
    }

    /// 주변 AirDrop 피어를 찾기 위해 `_airdrop._tcp.local` mDNS PTR 질의(QU + QM)를 보낸다.
    pub fn send_mdns_query(&mut self) {
        let qu = crate::mdns::browse_query_unicast();
        self.queue_mdns_multicast(&qu);
        let qm = crate::mdns::browse_query();
        self.queue_mdns_multicast(&qm);
    }

    /// 특정 AWDL 피어의 IPv6 주소로 직접 유니캐스트 QU mDNS 질의를 보낸다 (멀티캐스트 유실/억제 우회).
    pub fn send_mdns_query_to(&mut self, peer_ip: Ipv6Addr) {
        let qu = crate::mdns::browse_query_unicast();
        let socket = self.sockets.get_mut::<udp::Socket>(self.mdns_socket);
        let dest = IpEndpoint::new(IpAddress::Ipv6(peer_ip), MDNS_PORT);
        if let Err(e) = socket.send_slice(&qu, dest) {
            log::debug!("Could not queue unicast mDNS query to {peer_ip}: {e:?}");
        }
    }

    /// 최근 mDNS 응답에서 발견된 주변 피어 목록을 꺼낸다.
    pub fn take_discovered_peers(&mut self) -> Vec<DiscoveredPeer> {
        std::mem::take(&mut self.discovered_peers)
    }

    pub fn take_departed_peers(&mut self) -> Vec<(String, Ipv6Addr)> {
        std::mem::take(&mut self.departed_peers)
    }

    /// 리스너·반개방·아웃바운드 대기·수립된 TCP 소켓 총합.
    fn total_tcp_sockets(&self) -> usize {
        self.listeners.len() + self.half_open.len() + self.pending_connects.len() + self.conns.len()
    }

    /// 아웃바운드 TCP 연결을 시작하고, `Established` 시 스트림을 돌려주는 채널을 반환한다.
    pub fn connect(
        &mut self,
        remote_ip: Ipv6Addr,
        remote_port: u16,
        now: Instant,
    ) -> oneshot::Receiver<io::Result<TcpBridgeStream>> {
        let (tx, rx) = oneshot::channel();
        self.connect_with_reply(remote_ip, remote_port, now, tx);
        rx
    }

    /// Start a connection on behalf of the task that will receive its stream.
    pub fn connect_with_reply(
        &mut self,
        remote_ip: Ipv6Addr,
        remote_port: u16,
        now: Instant,
        tx: oneshot::Sender<io::Result<TcpBridgeStream>>,
    ) {
        if tx.is_closed() {
            return;
        }
        // 소켓 버퍼(수백 KiB)를 할당하기 전에 전체 TCP 소켓 예산을 확인한다.
        // 아웃바운드 대기는 상한의 절반까지만 허용하고, 상한이 4 이상이면 인바운드용 슬롯 2개를
        // 확보하되 이미 할당된 리스너 소켓은 중복 계산하지 않는다.
        let max_total = self.config.max_connections.max(1);
        let max_pending_out = (max_total / 2).max(1);
        let reserve_in: usize = if max_total >= 4 { 2 } else { 0 };
        let extra_reserve = reserve_in.saturating_sub(self.listeners.len());
        if self.pending_connects.len() >= max_pending_out
            || self.total_tcp_sockets().saturating_add(extra_reserve) >= max_total
        {
            let _ = tx.send(Err(io::Error::new(io::ErrorKind::WouldBlock, "TCP connection budget exhausted")));
            return;
        }
        // The socket retains unacknowledged bytes across egress polls.
        let mss = self.device.mtu - smoltcp::wire::IPV6_HEADER_LEN - smoltcp::wire::TCP_HEADER_LEN;
        let tx_bytes = self.config.outbound_tcp_segment_limit.map_or(self.config.tcp_tx_buffer, |segments| {
            self.config.tcp_tx_buffer.min(segments.max(1).saturating_mul(mss))
        });
        let mut s = self.new_tcp_socket(tx_bytes);
        let local_port = self.next_ephemeral_port;
        self.next_ephemeral_port = if self.next_ephemeral_port >= 65000 { 49152 } else { self.next_ephemeral_port + 1 };
        let remote = IpEndpoint::new(IpAddress::Ipv6(remote_ip), remote_port);
        if let Err(e) = s.connect(self.iface.context(), remote, local_port) {
            let _ = tx.send(Err(io::Error::other(format!("TCP connect failed: {e:?}"))));
            return;
        }
        let handle = self.sockets.add(s);
        self.pending_connects.push((handle, now + self.config.syn_timeout, tx));
        self.notify.notify_one();
    }

    fn queue_mdns_multicast(&mut self, packet: &[u8]) {
        let socket = self.sockets.get_mut::<udp::Socket>(self.mdns_socket);
        if let Err(e) = socket.send_slice(packet, IpEndpoint::new(IpAddress::Ipv6(MDNS_GROUP), MDNS_PORT)) {
            log::warn!("Could not queue mDNS multicast: {e:?}");
        }
    }

    fn new_tcp_socket(&self, tx_bytes: usize) -> tcp::Socket<'static> {
        let c = &self.config;
        let mut s = tcp::Socket::new(
            tcp::SocketBuffer::new(vec![0; c.tcp_rx_buffer]),
            tcp::SocketBuffer::new(vec![0; tx_bytes]),
        );
        s.set_ack_delay(c.ack_delay);
        s.set_timeout(c.tcp_timeout);
        s.set_keep_alive(c.keep_alive);
        s.set_nagle_enabled(false);
        s
    }

    fn refill_listeners(&mut self) {
        let max_total = self.config.max_connections.max(1);
        let non_listener = self.conns.len() + self.half_open.len() + self.pending_connects.len();
        let target = self.config.listen_backlog.max(1).min(max_total.saturating_sub(non_listener));
        while self.listeners.len() > target {
            if let Some(handle) = self.listeners.pop() {
                self.sockets.remove(handle);
            }
        }
        while self.listeners.len() < target {
            let mut s = self.new_tcp_socket(self.config.tcp_tx_buffer);
            s.listen(AIRDROP_PORT).expect("8770 listen");
            self.listeners.push(self.sockets.add(s));
        }
    }

    /// 스택을 한 번 구동한다. 새로 수립된 TCP 연결을 반환한다.
    pub fn poll(&mut self, now: Instant) -> Vec<TcpBridgeStream> {
        while self.iface.poll_ingress_single(now, &mut self.device, &mut self.sockets)
            != PollIngressSingleResult::None {}
        self.process_mdns(now);
        let accepted = self.accept_connections(now);
        self.poll_pending_connects(now);
        self.pump_connections();
        if self.hold_egress_for_ack_coalescing(now) {
            return accepted;
        }
        self.ack_hold_since = None;
        self.device.rx_bulk_segments = 0;
        self.device.rx_prompt = false;
        // ACK after the bridge drains RX, with the window actually available to the peer.
        // smoltcp 0.12 dispatches at most one segment per socket per egress pass.
        while self.device.tx_pending() < TX_BURST_FRAMES {
            let pending = self.device.tx_pending();
            self.iface.poll_egress(now, &mut self.device, &mut self.sockets);
            if self.device.tx_pending() == pending {
                break;
            }
        }
        accepted
    }

    /// 수신 전용 벌크 구간이면 egress(=ACK 송신)를 건너뛰어 여러 세그먼트를 누적 ACK 하나로 묶는다.
    ///
    /// 보류 조건은 보수적이다: 보낼 데이터·핸드셰이크·mDNS 응답이 하나라도 있거나, 짧은 세그먼트
    /// (버스트 끝)·제어 패킷을 받았거나, 수신 버퍼가 절반 넘게 찼으면(윈도우 갱신 필요) 즉시 내보낸다.
    /// 순서가 어긋난 세그먼트의 dup ACK는 smoltcp가 ingress 단계에서 바로 응답하므로 영향이 없다.
    fn hold_egress_for_ack_coalescing(&mut self, now: Instant) -> bool {
        let Some(max_delay) = self.config.ack_coalesce_delay else { return false };
        let pending = self.device.rx_bulk_segments;
        if pending == 0 || self.device.rx_prompt || pending >= self.config.ack_coalesce_segments {
            return false;
        }
        let since = *self.ack_hold_since.get_or_insert(now);
        if now >= since + max_delay || !self.half_open.is_empty() || !self.pending_connects.is_empty() {
            return false;
        }
        if self.sockets.get::<udp::Socket>(self.mdns_socket).send_queue() > 0 {
            return false;
        }
        self.conns.iter().all(|conn| {
            let socket = self.sockets.get::<tcp::Socket>(conn.handle);
            socket.state() == tcp::State::Established
                && socket.send_queue() == 0
                && conn.pending_tx.is_empty()
                && socket.recv_queue() <= socket.recv_capacity() / 2
        })
    }

    /// Time left before the engine must poll to release a cumulative ACK.
    pub fn held_ack_delay(&self, now: Instant) -> Option<Duration> {
        self.ack_hold_since.zip(self.config.ack_coalesce_delay)
            .map(|(since, delay)| (since + delay).max(now) - now)
    }

    fn process_mdns(&mut self, now: Instant) {
        let now_ms = smol_millis(now);
        let own_instance = self.mdns.as_ref().map_or("", |m| m.config().instance.as_str());
        let mut incoming = Vec::new();
        {
            let socket = self.sockets.get_mut::<udp::Socket>(self.mdns_socket);
            while let Ok((data, meta)) = socket.recv() {
                let IpAddress::Ipv6(src_ip) = meta.endpoint.addr;
                let src = SocketAddr::V6(SocketAddrV6::new(src_ip, meta.endpoint.port, 0, 0));
                incoming.push((data.to_vec(), src_ip, src));
            }
        }
        for (data, src_ip, src) in incoming {
            if src.port() == MDNS_PORT {
                let peers = self.resolver.handle_packet(&data, src_ip, own_instance, now_ms);
                for (id, ip) in self.resolver.take_departed_peers() {
                    self.discovered_peers.retain(|p| !(p.ip == ip && p.id.eq_ignore_ascii_case(&id)));
                    if !self.departed_peers.iter().any(|(name, addr)| *addr == ip && name.eq_ignore_ascii_case(&id)) {
                        self.departed_peers.push((id, ip));
                    }
                }
                if !peers.is_empty() {
                    log::info!("mDNS resolved {} AirDrop peer(s) from {src_ip}: {:?}", peers.len(), peers);
                }
                self.discovered_peers.extend(peers);
            }
            let Some(responder) = &self.mdns else { continue };
            let Some(reply) = responder.handle_packet(&data, src) else { continue };
            let dest = match reply.dest {
                ReplyDest::Multicast => IpEndpoint::new(IpAddress::Ipv6(MDNS_GROUP), MDNS_PORT),
                ReplyDest::Unicast(SocketAddr::V6(addr)) => IpEndpoint::new(IpAddress::Ipv6(*addr.ip()), addr.port()),
                ReplyDest::Unicast(SocketAddr::V4(_)) => continue,
            };
            let socket = self.sockets.get_mut::<udp::Socket>(self.mdns_socket);
            if let Err(e) = socket.send_slice(&reply.packet, dest) {
                log::debug!("Could not send mDNS response: {e:?}");
            } else {
                log::info!("mDNS AirDrop query ({src}) -> reply ({:?}, {}B)", reply.dest, reply.packet.len());
            }
        }
        // SRV/AAAA가 빠진 피어에 대한 후속 질의 전송과, 대기 시간이 지난 피어의 폴백 확정
        let (queries, peers) = self.resolver.poll(now_ms);
        self.discovered_peers.extend(peers);
        for query in queries {
            self.queue_mdns_multicast(&query);
        }
    }

    fn poll_pending_connects(&mut self, now: Instant) {
        let mut i = 0;
        while i < self.pending_connects.len() {
            let (handle, deadline, reply) = &self.pending_connects[i];
            if reply.is_closed() {
                let (handle, _, _) = self.pending_connects.swap_remove(i);
                self.sockets.get_mut::<tcp::Socket>(handle).abort();
                self.sockets.remove(handle);
                continue;
            }
            let state = self.sockets.get::<tcp::Socket>(*handle).state();
            match state {
                tcp::State::SynSent | tcp::State::SynReceived if now < *deadline => {
                    i += 1;
                    continue;
                }
                tcp::State::Established | tcp::State::CloseWait => {
                    let (handle, _, tx) = self.pending_connects.swap_remove(i);
                    let stream = self.bridge(handle);
                    if tx.send(Ok(stream)).is_err() {
                        self.conns.pop(); // bridge() appended this connection before the reply was cancelled.
                        self.sockets.get_mut::<tcp::Socket>(handle).abort();
                        self.sockets.remove(handle);
                    }
                }
                _ => {
                    let (handle, _, tx) = self.pending_connects.swap_remove(i);
                    self.sockets.get_mut::<tcp::Socket>(handle).abort();
                    self.sockets.remove(handle);
                    let err = if matches!(state, tcp::State::SynSent | tcp::State::SynReceived) {
                        io::Error::new(io::ErrorKind::TimedOut, "TCP connect timed out")
                    } else {
                        io::Error::new(io::ErrorKind::ConnectionRefused, format!("TCP connect failed ({state:?})"))
                    };
                    let _ = tx.send(Err(err));
                }
            }
        }
    }

    /// Listen → 반개방 → 수립 순으로 소켓을 옮긴다. 앱(TLS)에는 `Established` 이후에만 넘긴다.
    fn accept_connections(&mut self, now: Instant) -> Vec<TcpBridgeStream> {
        let mut i = 0;
        while i < self.listeners.len() {
            let handle = self.listeners[i];
            let socket = self.sockets.get::<tcp::Socket>(handle);
            if socket.state() == tcp::State::Listen {
                i += 1;
                continue;
            }
            if let Some(peer) = socket.remote_endpoint() {
                // A lower-numbered listener can consume a repeated SYN before the original socket.
                let duplicate = socket.state() == tcp::State::SynReceived
                    && self.half_open.iter().map(|&(h, _)| h).chain(self.conns.iter().map(|c| c.handle))
                        .any(|h| {
                            let other = self.sockets.get::<tcp::Socket>(h);
                            other.local_endpoint() == socket.local_endpoint() && other.remote_endpoint() == Some(peer)
                        });
                if duplicate {
                    self.listeners.swap_remove(i);
                    self.sockets.remove(handle);
                    continue;
                }
                log::info!("TCP 8770 inbound handshake: peer={peer} state={}", socket.state());
            }
            self.listeners.swap_remove(i);
            self.half_open.push((handle, now + self.config.syn_timeout));
        }

        let mut out = Vec::new();
        let mut i = 0;
        while i < self.half_open.len() {
            let (handle, deadline) = self.half_open[i];
            let socket = self.sockets.get_mut::<tcp::Socket>(handle);
            match socket.state() {
                tcp::State::SynReceived | tcp::State::SynSent if now < deadline => {
                    i += 1;
                    continue;
                }
                tcp::State::SynReceived | tcp::State::SynSent => {
                    log::info!("Aborting timed-out TCP handshake ({:?}): {:?}", socket.state(), socket.remote_endpoint());
                    socket.abort();
                    self.half_open.swap_remove(i);
                    self.sockets.remove(handle);
                    continue;
                }
                // SynReceived에서 RST를 받으면 smoltcp는 Listen으로 되돌린다.
                // 설정된 backlog 여유가 있을 때만 유지하고 초과 소켓은 제거해 발신 connect 슬롯 고갈을 막는다.
                tcp::State::Listen => {
                    self.half_open.swap_remove(i);
                    if self.listeners.len() < self.config.listen_backlog.max(1) {
                        self.listeners.push(handle);
                    } else {
                        self.sockets.remove(handle);
                    }
                    continue;
                }
                tcp::State::Established | tcp::State::CloseWait => {}
                _ => {
                    self.half_open.swap_remove(i);
                    self.sockets.remove(handle);
                    continue;
                }
            }
            self.half_open.swap_remove(i);
            out.push(self.bridge(handle));
        }
        self.refill_listeners();
        out
    }

    fn bridge(&mut self, handle: SocketHandle) -> TcpBridgeStream {
        let remote = self.sockets.get::<tcp::Socket>(handle).remote_endpoint();
        let (to_app, app_rx) = mpsc::channel(128);
        let (app_tx, from_app) = mpsc::unbounded_channel();
        let tx_in_flight = Arc::new(AtomicUsize::new(0));
        let tx_waker = Arc::new(Mutex::new(None));
        let tx_closed = Arc::new(AtomicBool::new(false));
        self.conns.push(Conn {
            handle,
            to_app: Some(to_app),
            from_app,
            pending_tx: Bytes::new(),
            tx_in_flight: tx_in_flight.clone(),
            tx_waker: tx_waker.clone(),
            tx_closed: tx_closed.clone(),
            app_closed: false,
        });
        TcpBridgeStream {
            rx: app_rx,
            buf: Vec::new(),
            pos: 0,
            tx: Some(app_tx),
            tx_in_flight,
            tx_waker,
            tx_closed,
            notify: self.notify.clone(),
            remote: remote.map(|ep| {
                let IpAddress::Ipv6(ip) = ep.addr;
                SocketAddr::V6(SocketAddrV6::new(ip, ep.port, 0, 0))
            }),
        }
    }

    fn pump_connections(&mut self) {
        let mut closed = Vec::new();
        for (idx, conn) in self.conns.iter_mut().enumerate() {
            let socket = self.sockets.get_mut::<tcp::Socket>(conn.handle);

            if conn.tx_closed.load(Ordering::Acquire) {
                socket.abort();
                // The endpoint is cleared after RST dispatch, possibly at the next AW.
                if socket.remote_endpoint().is_none() {
                    closed.push(idx);
                }
                continue;
            }

            // 수신: 채널 여유가 있을 때만 꺼내 TCP 윈도우로 자연스럽게 배압을 건다
            let mut app_rx_dropped = false;
            while socket.can_recv() {
                let Some(to_app) = &conn.to_app else { break };
                match to_app.try_reserve() {
                    Ok(permit) => {
                        let Ok(chunk) = socket.recv(|bytes| {
                            let n = bytes.len().min(64 * 1024);
                            (n, bytes[..n].to_vec())
                        }) else { break };
                        permit.send(chunk);
                    }
                    Err(mpsc::error::TrySendError::Full(())) => break,
                    Err(mpsc::error::TrySendError::Closed(())) => {
                        app_rx_dropped = true;
                        break;
                    }
                }
            }
            if app_rx_dropped {
                conn.to_app = None;
            }
            // SynReceived 등 핸드셰이크 중에는 may_recv()가 false이므로 EOF로 오인하지 않는다
            let handshaking = matches!(socket.state(), tcp::State::Listen | tcp::State::SynSent | tcp::State::SynReceived);
            if !handshaking && !socket.may_recv() && socket.recv_queue() == 0 && conn.to_app.is_some() {
                log::info!(
                    "TCP peer EOF {:?}: state={:?} tx_q={} pending_tx={}",
                    socket.remote_endpoint(),
                    socket.state(),
                    socket.send_queue(),
                    conn.pending_tx.len()
                );
                conn.to_app = None; // 원격 FIN → 앱 측 EOF
            }

            // 송신
            loop {
                if conn.pending_tx.is_empty() {
                    match conn.from_app.try_recv() {
                        Ok(data) => conn.pending_tx = data.into(),
                        Err(mpsc::error::TryRecvError::Empty) => break,
                        Err(mpsc::error::TryRecvError::Disconnected) => {
                            if !conn.app_closed {
                                conn.app_closed = true;
                                socket.close();
                            }
                            break;
                        }
                    }
                }
                if !socket.can_send() {
                    break;
                }
                match socket.send_slice(&conn.pending_tx) {
                    Ok(n) => {
                        conn.pending_tx.advance(n);
                        if n == 0 {
                            break;
                        }
                        let prev = conn.tx_in_flight.fetch_sub(n, Ordering::AcqRel);
                        if prev >= TX_IN_FLIGHT_CAP && prev.saturating_sub(n) < TX_IN_FLIGHT_CAP {
                            conn.wake_writer();
                        }
                    }
                    Err(_) => {
                        conn.pending_tx.clear();
                        conn.tx_closed.store(true, Ordering::Release);
                        conn.wake_writer();
                        break;
                    }
                }
            }

            if matches!(socket.state(), tcp::State::Closed) {
                closed.push(idx);
            }
        }
        for idx in closed.into_iter().rev() {
            let conn = self.conns.swap_remove(idx);
            self.sockets.remove(conn.handle);
        }
    }
}

/// smoltcp TCP 소켓과 tokio 사이의 바이트 브리지.
pub struct TcpBridgeStream {
    rx: mpsc::Receiver<Vec<u8>>,
    buf: Vec<u8>,
    pos: usize,
    tx: Option<mpsc::UnboundedSender<Vec<u8>>>,
    tx_in_flight: Arc<AtomicUsize>,
    tx_waker: Arc<Mutex<Option<Waker>>>,
    tx_closed: Arc<AtomicBool>,
    notify: Arc<Notify>,
    pub remote: Option<SocketAddr>,
}

impl TcpBridgeStream {
    /// Stop sending buffered bytes on this connection when the transfer is cancelled.
    pub fn abort_handle(&self) -> impl FnOnce() + use<> {
        let closed = self.tx_closed.clone();
        let notify = self.notify.clone();
        move || {
            closed.store(true, Ordering::Release);
            notify.notify_one();
        }
    }
}

impl AsyncRead for TcpBridgeStream {
    fn poll_read(mut self: Pin<&mut Self>, cx: &mut Context<'_>, out: &mut ReadBuf<'_>) -> Poll<io::Result<()>> {
        if self.pos >= self.buf.len() {
            match self.rx.poll_recv(cx) {
                Poll::Ready(Some(data)) => {
                    self.buf = data;
                    self.pos = 0;
                    // 채널에 자리가 생겼으므로 스택이 소켓에서 더 꺼내도록 깨운다
                    self.notify.notify_one();
                }
                Poll::Ready(None) => return Poll::Ready(Ok(())),
                Poll::Pending => return Poll::Pending,
            }
        }
        let n = out.remaining().min(self.buf.len() - self.pos);
        let start = self.pos;
        out.put_slice(&self.buf[start..start + n]);
        self.pos += n;
        Poll::Ready(Ok(()))
    }
}

impl AsyncWrite for TcpBridgeStream {
    fn poll_write(self: Pin<&mut Self>, cx: &mut Context<'_>, data: &[u8]) -> Poll<io::Result<usize>> {
        if self.tx_closed.load(Ordering::Acquire) {
            return Poll::Ready(Err(io::ErrorKind::BrokenPipe.into()));
        }
        let Some(tx) = &self.tx else { return Poll::Ready(Err(io::ErrorKind::BrokenPipe.into())) };
        let mut in_flight = self.tx_in_flight.load(Ordering::Acquire);
        if in_flight >= TX_IN_FLIGHT_CAP {
            if let Ok(mut guard) = self.tx_waker.lock() {
                *guard = Some(cx.waker().clone());
            }
            // waker 등록 직전 공간이 생겼을 수 있으므로 재확인한다.
            if self.tx_closed.load(Ordering::Acquire) {
                return Poll::Ready(Err(io::ErrorKind::BrokenPipe.into()));
            }
            in_flight = self.tx_in_flight.load(Ordering::Acquire);
            if in_flight >= TX_IN_FLIGHT_CAP {
                return Poll::Pending;
            }
        }
        let avail = TX_IN_FLIGHT_CAP.saturating_sub(in_flight);
        let n = data.len().min(avail);
        if n == 0 {
            return Poll::Ready(Ok(0));
        }
        self.tx_in_flight.fetch_add(n, Ordering::AcqRel);
        if tx.send(data[..n].to_vec()).is_err() {
            self.tx_in_flight.fetch_sub(n, Ordering::AcqRel);
            return Poll::Ready(Err(io::ErrorKind::BrokenPipe.into()));
        }
        self.notify.notify_one();
        Poll::Ready(Ok(n))
    }

    fn poll_flush(self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Poll::Ready(Ok(()))
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        self.tx = None;
        self.notify.notify_one();
        Poll::Ready(Ok(()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const REMOTE: Ipv6Addr = Ipv6Addr::new(0xfe80, 0, 0, 0, 0, 0, 0, 2);

    #[tokio::test]
    async fn bulk_transfer_batches_segments_and_advertises_the_drained_window() {
        use smoltcp::wire::{TcpOption, TcpPacket};
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let mut now = Instant::from_millis(1);
        let mut sender = NetStack::new(NetConfig::new([2, 0, 0, 0, 0, 1]), now);
        let mut receiver = NetStack::new(NetConfig::new([2, 0, 0, 0, 0, 2]), now);
        let mut connection = sender.connect(receiver.link_local(), AIRDROP_PORT, now);
        let mut inbound = None;
        let mut scale = None;
        for _ in 0..10 {
            now += Duration::from_millis(1);
            sender.poll(now);
            while let Some(f) = sender.device.pop_tx_frame() {
                assert!(receiver.device.push_rx_frame(&f));
            }
            if let Some(stream) = receiver.poll(now).pop() {
                inbound = Some(stream);
            }
            while let Some(f) = receiver.device.pop_tx_frame() {
                if f[ETH_HEADER_LEN + 6] == 6 {
                    let tcp = TcpPacket::new_checked(&f[ETH_HEADER_LEN + 40..]).unwrap();
                    if tcp.syn() {
                        let mut options = tcp.options();
                        while !options.is_empty() {
                            let (rest, option) = TcpOption::parse(options).unwrap();
                            if let TcpOption::WindowScale(bits) = option {
                                scale = Some(bits);
                            }
                            options = rest;
                        }
                    }
                }
                assert!(sender.device.push_rx_frame(&f));
            }
        }
        let scale = scale.expect("window scale in SYN-ACK");
        let mut sender_stream = connection.try_recv().unwrap().unwrap();
        let mut receiver_stream = inbound.unwrap();
        let payload: Vec<_> = (0..256 * 1024).map(|i| (i % 251) as u8).collect();
        sender_stream.write_all(&payload).await.unwrap();
        let mut data_frames = 0;
        let mut acks = 0;
        let mut peak_burst = 0;
        let mut min_window = usize::MAX;
        let mut bytes = 0;
        let mut ticks = 0;
        while bytes < payload.len() && ticks < 512 {
            ticks += 1;
            now += Duration::from_millis(1);
            sender.poll(now);
            let mut burst = 0;
            while let Some(f) = sender.device.pop_tx_frame() {
                let tcp = TcpPacket::new_checked(&f[ETH_HEADER_LEN + 40..]).unwrap();
                if !tcp.payload().is_empty() {
                    bytes += tcp.payload().len();
                    burst += 1;
                }
                assert!(receiver.device.push_rx_frame(&f));
            }
            data_frames += burst;
            peak_burst = peak_burst.max(burst);
            receiver.poll(now);
            while let Some(f) = receiver.device.pop_tx_frame() {
                let tcp = TcpPacket::new_checked(&f[ETH_HEADER_LEN + 40..]).unwrap();
                assert!(tcp.ack() && tcp.payload().is_empty());
                min_window = min_window.min(usize::from(tcp.window_len()) << scale);
                acks += 1;
                assert!(sender.device.push_rx_frame(&f));
            }
        }
        println!("256 KiB, 1 ms ticks: ticks={ticks} data={data_frames} acks={acks} peak_burst={peak_burst} min_window={min_window} scale={scale}");
        assert_eq!(bytes, payload.len());
        assert!(peak_burst >= 8 && ticks <= 32 && acks * 4 < data_frames);
        assert!(min_window >= 512 * 1024 - (1 << scale));
        let mut received = vec![0; bytes];
        receiver_stream.read_exact(&mut received).await.unwrap();
        assert_eq!(received, payload);
    }

    /// 핸드셰이크를 끝낸 (송신 스택, 수신 스택, 송신 스트림, 수신 스트림, 현재 시각).
    fn established_pair(receiver_cfg: NetConfig) -> (NetStack, NetStack, TcpBridgeStream, TcpBridgeStream, Instant) {
        established_pair_with_sender(NetConfig::new([2, 0, 0, 0, 0, 1]), receiver_cfg)
    }

    fn established_pair_with_sender(sender_cfg: NetConfig, receiver_cfg: NetConfig) -> (NetStack, NetStack, TcpBridgeStream, TcpBridgeStream, Instant) {
        let mut now = Instant::from_millis(1);
        let mut sender = NetStack::new(sender_cfg, now);
        let mut receiver = NetStack::new(receiver_cfg, now);
        let mut connection = sender.connect(receiver.link_local(), AIRDROP_PORT, now);
        let mut inbound = None;
        for _ in 0..10 {
            now += Duration::from_millis(1);
            sender.poll(now);
            while let Some(f) = sender.device.pop_tx_frame() {
                assert!(receiver.device.push_rx_frame(&f));
            }
            if let Some(stream) = receiver.poll(now).pop() {
                inbound = Some(stream);
            }
            while let Some(f) = receiver.device.pop_tx_frame() {
                assert!(sender.device.push_rx_frame(&f));
            }
        }
        (sender, receiver, connection.try_recv().unwrap().unwrap(), inbound.unwrap(), now)
    }

    fn tcp_payload_len(frame: &[u8]) -> usize {
        smoltcp::wire::TcpPacket::new_checked(&frame[ETH_HEADER_LEN + 40..]).unwrap().payload().len()
    }

    #[tokio::test]
    async fn outbound_segment_limit_bounds_unacknowledged_upload_across_polls() {
        use tokio::io::AsyncWriteExt;

        for limit in [None, Some(16)] {
            let mut cfg = NetConfig::new([2, 0, 0, 0, 0, 1]);
            cfg.outbound_tcp_segment_limit = limit;
            let mut peer = NetConfig::new([2, 0, 0, 0, 0, 2]);
            peer.outbound_tcp_segment_limit = Some(16);
            let (mut sender, mut receiver, mut tx, _rx, mut now) = established_pair_with_sender(cfg, peer);
            let inbound = receiver.sockets.get::<tcp::Socket>(receiver.conns[0].handle);
            assert_eq!(inbound.send_capacity(), receiver.config.tcp_tx_buffer);
            const BYTES: usize = 60 * 1024;
            tx.write_all(&[7; BYTES]).await.unwrap();
            let mut sent = 0;
            for _ in 0..8 {
                now += Duration::from_millis(1);
                sender.poll(now);
                while let Some(frame) = sender.device.pop_tx_frame() {
                    sent += tcp_payload_len(&frame);
                    assert!(receiver.device.push_rx_frame(&frame));
                }
            }
            if limit.is_some() {
                assert_eq!(sent, 16 * (1452 - 40 - 20));
                let mut resumed = false;
                for _ in 0..8 {
                    now += Duration::from_millis(1);
                    receiver.poll(now);
                    while let Some(ack) = receiver.device.pop_tx_frame() {
                        assert!(sender.device.push_rx_frame(&ack));
                    }
                    sender.poll(now);
                    if sender.device.pop_tx_frame().is_some_and(|f| tcp_payload_len(&f) > 0) {
                        resumed = true;
                        break;
                    }
                }
                assert!(resumed, "ACK did not release more data");
            } else {
                assert_eq!(sent, BYTES);
            }
        }
    }

    #[tokio::test]
    async fn upload_repairs_a_missing_segment_before_sending_another_flight() {
        use smoltcp::wire::TcpPacket;
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let mut cfg = NetConfig::new([2, 0, 0, 0, 0, 1]);
        cfg.outbound_tcp_segment_limit = Some(16);
        let peer = NetConfig::new([2, 0, 0, 0, 0, 2]);
        let (mut sender, mut receiver, mut tx, mut rx, mut now) = established_pair_with_sender(cfg, peer);
        let payload: Vec<u8> = (0..128 * 1024).map(|i| (i % 251) as u8).collect();
        tx.write_all(&payload).await.unwrap();

        // Drop the first segment. Deliver later segments and all duplicate ACKs.
        let mut missing = None;
        let mut repaired = false;
        let mut before_repair = 0;
        for _ in 0..1000 {
            now += Duration::from_millis(1);
            sender.poll(now);
            while let Some(frame) = sender.device.pop_tx_frame() {
                let tcp = TcpPacket::new_checked(&frame[ETH_HEADER_LEN + 40..]).unwrap();
                if !repaired && !tcp.payload().is_empty() {
                    if missing == Some(tcp.seq_number()) {
                        repaired = true;
                    } else {
                        before_repair += tcp.payload().len();
                        if missing.is_none() {
                            missing = Some(tcp.seq_number());
                            continue;
                        }
                    }
                }
                assert!(receiver.device.push_rx_frame(&frame));
            }
            receiver.poll(now);
            while let Some(ack) = receiver.device.pop_tx_frame() {
                assert!(sender.device.push_rx_frame(&ack));
            }
            if repaired && sender.sockets.get::<tcp::Socket>(sender.conns[0].handle).send_queue() == 0 {
                break;
            }
        }
        assert!(repaired);
        assert_eq!(before_repair, 16 * (1452 - 40 - 20));
        let mut received = vec![0; payload.len()];
        rx.read_exact(&mut received).await.unwrap();
        assert_eq!(received, payload);
    }

    /// 현장 로그(`data_rx=52282` vs `data_tx=22734`)의 재현: 프레임이 하나씩 도착해 매번 poll되는
    /// 최악 조건. 반환값은 (데이터 세그먼트 수, 수신 측이 보낸 순수 ACK 수).
    async fn per_frame_transfer(receiver_cfg: NetConfig, frame_gap: Duration) -> (usize, usize) {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};

        let (mut sender, mut receiver, mut tx, mut rx, mut now) = established_pair(receiver_cfg);
        let payload: Vec<_> = (0..192 * 1024).map(|i| (i % 253) as u8).collect();
        tx.write_all(&payload).await.unwrap();
        let (mut data, mut acks, mut bytes) = (0, 0, 0);
        let mut air = VecDeque::new();
        for _ in 0..20_000 {
            if bytes == payload.len() && air.is_empty() {
                break;
            }
            now += frame_gap;
            sender.poll(now);
            while let Some(f) = sender.device.pop_tx_frame() {
                air.push_back(f);
            }
            // 한 번에 한 프레임만 도착한다
            if let Some(f) = air.pop_front() {
                let len = tcp_payload_len(&f);
                bytes += len;
                data += usize::from(len > 0);
                assert!(receiver.device.push_rx_frame(&f));
            }
            receiver.poll(now);
            while let Some(f) = receiver.device.pop_tx_frame() {
                assert_eq!(tcp_payload_len(&f), 0);
                acks += 1;
                assert!(sender.device.push_rx_frame(&f));
            }
        }
        assert_eq!(bytes, payload.len(), "transfer stalled");
        // 프레임마다 poll하면 chunk가 MSS 크기라 브리지 채널(128칸)이 먼저 차고 나머지는 소켓에 남는다.
        // 운영에서는 `poll_read`의 notify가 스택을 다시 깨우므로, 여기서도 읽는 사이사이 poll을 돌린다.
        let mut received = Vec::with_capacity(payload.len());
        let mut buf = vec![0; 64 * 1024];
        for _ in 0..1024 {
            if received.len() == payload.len() {
                break;
            }
            receiver.poll(now);
            loop {
                let n = tokio::select! {
                    biased;
                    read = rx.read(&mut buf) => read.unwrap(),
                    () = std::future::ready(()) => break,
                };
                assert!(n > 0, "unexpected EOF");
                received.extend_from_slice(&buf[..n]);
            }
        }
        assert_eq!(received, payload);
        (data, acks)
    }

    #[tokio::test]
    async fn per_frame_polling_coalesces_acks_instead_of_acking_every_second_segment() {
        let mac = [2, 0, 0, 0, 0, 2];
        let gap = Duration::from_micros(250);
        let mut flood_cfg = NetConfig::new(mac);
        flood_cfg.ack_coalesce_delay = None;
        let (flood_data, flood_acks) = per_frame_transfer(flood_cfg, gap).await;
        let (data, acks) = per_frame_transfer(NetConfig::new(mac), gap).await;
        println!("192 KiB, 1 frame/poll @250us: smoltcp-only data={flood_data} acks={flood_acks}; coalesced data={data} acks={acks}");
        // 묶기 전: smoltcp가 2 세그먼트마다 즉시 ACK한다 (현장 비율 2.3:1과 일치).
        assert!(flood_acks * 5 >= flood_data * 2, "baseline changed: {flood_acks} ACKs for {flood_data} segments");
        // 묶은 뒤: 8 세그먼트당 ACK 1개 수준 (여유를 두어 6:1 이상을 요구).
        assert!(acks * 6 <= data, "{acks} ACKs for {data} segments");
        assert!(acks * 3 <= flood_acks);

        // 느린 링크(세그먼트 간격 > 보류 한도)에서는 세그먼트마다 한도 내에 ACK가 나가 정체되지 않는다.
        let (slow_data, slow_acks) = per_frame_transfer(NetConfig::new(mac), Duration::from_millis(5)).await;
        assert!(slow_acks * 2 >= slow_data, "{slow_acks} ACKs for {slow_data} segments");
    }

    #[tokio::test]
    async fn held_ack_is_released_by_the_deadline_and_by_a_short_segment() {
        use tokio::io::AsyncWriteExt;

        let cfg = NetConfig::new([2, 0, 0, 0, 0, 2]);
        let max_delay = cfg.ack_coalesce_delay.unwrap();
        let (mut sender, mut receiver, mut tx, _rx, mut now) = established_pair(cfg);
        // 풀사이즈 세그먼트 2개 + 짧은 꼬리 1개
        tx.write_all(&vec![7; 3000]).await.unwrap();
        sender.poll(now);
        let segments: Vec<_> = std::iter::from_fn(|| sender.device.pop_tx_frame()).collect();
        let sizes: Vec<_> = segments.iter().map(|f| tcp_payload_len(f)).collect();
        assert!(sizes.len() == 3 && sizes[0] >= 1000 && sizes[1] >= 1000 && sizes[2] < 1000, "{sizes:?}");

        // 풀사이즈 세그먼트 하나: ACK를 보류하되 poll_delay가 마감을 알려준다.
        assert!(receiver.device.push_rx_frame(&segments[0]));
        receiver.poll(now);
        assert_eq!(receiver.device.tx_pending(), 0);
        let wait = receiver.poll_delay(now).expect("held ACK deadline");
        assert!(wait <= max_delay, "{wait}");
        now += Duration::from_millis(1);
        receiver.poll(now);
        assert_eq!(receiver.device.tx_pending(), 0, "ACK released before the deadline");
        now += max_delay;
        receiver.poll(now);
        let ack = receiver.device.pop_tx_frame().expect("ACK at the deadline");
        assert_eq!(tcp_payload_len(&ack), 0);
        assert_eq!(receiver.device.tx_pending(), 0);

        // 다음 풀사이즈 세그먼트는 다시 보류되고, 짧은 꼬리(버스트 끝)가 오면 즉시 누적 ACK한다.
        assert!(receiver.device.push_rx_frame(&segments[1]));
        receiver.poll(now);
        assert_eq!(receiver.device.tx_pending(), 0);
        assert!(receiver.device.push_rx_frame(&segments[2]));
        receiver.poll(now);
        let ack = receiver.device.pop_tx_frame().expect("immediate ACK after the short tail");
        let tcp = smoltcp::wire::TcpPacket::new_checked(&ack[ETH_HEADER_LEN + 40..]).unwrap();
        let first = smoltcp::wire::TcpPacket::new_checked(&segments[0][ETH_HEADER_LEN + 40..]).unwrap();
        assert_eq!(tcp.ack_number(), first.seq_number() + 3000);
        assert_eq!(receiver.device.tx_pending(), 0);
    }

    #[tokio::test]
    async fn ack_hold_never_delays_our_own_data_or_out_of_order_recovery() {
        use tokio::io::AsyncWriteExt;

        let (mut sender, mut receiver, mut tx, mut rx, now) = established_pair(NetConfig::new([2, 0, 0, 0, 0, 2]));
        tx.write_all(&vec![9; 4000]).await.unwrap();
        sender.poll(now);
        let segments: Vec<_> = std::iter::from_fn(|| sender.device.pop_tx_frame()).collect();
        assert!(segments.len() >= 3);

        // 순서가 어긋난 세그먼트: 빠른 재전송을 위해 dup ACK가 즉시 나가야 한다.
        assert!(receiver.device.push_rx_frame(&segments[1]));
        receiver.poll(now);
        let dup = receiver.device.pop_tx_frame().expect("immediate duplicate ACK");
        let first = smoltcp::wire::TcpPacket::new_checked(&segments[0][ETH_HEADER_LEN + 40..]).unwrap();
        let dup = smoltcp::wire::TcpPacket::new_checked(&dup[ETH_HEADER_LEN + 40..]).unwrap();
        assert_eq!(dup.ack_number(), first.seq_number());

        // 수신 중이라도 앱이 보낼 데이터가 있으면 같은 poll에서 바로 나간다.
        while receiver.device.pop_tx_frame().is_some() {}
        assert!(receiver.device.push_rx_frame(&segments[0]));
        rx.write_all(b"response").await.unwrap();
        receiver.poll(now);
        let out: Vec<_> = std::iter::from_fn(|| receiver.device.pop_tx_frame()).collect();
        assert!(out.iter().any(|f| tcp_payload_len(f) == 8), "response was held back");
    }

    fn stack(max_connections: usize) -> NetStack {
        let mut cfg = NetConfig::new([0x02, 0, 0, 0, 0, 0x01]);
        cfg.max_connections = max_connections;
        cfg.tcp_rx_buffer = 2048;
        cfg.tcp_tx_buffer = 2048;
        NetStack::new(cfg, Instant::from_millis(1))
    }

    fn is_budget_error(rx: &mut oneshot::Receiver<io::Result<TcpBridgeStream>>) -> bool {
        matches!(rx.try_recv(), Ok(Err(e)) if e.kind() == io::ErrorKind::WouldBlock)
    }

    /// 대기 중인 아웃바운드 연결은 상한의 절반까지만 허용되고, 초과분은 소켓 할당 없이 거절된다.
    #[test]
    fn connect_is_refused_when_outbound_budget_is_full() {
        let now = Instant::from_millis(1);
        let mut stack = stack(8);
        let mut pending: Vec<_> = (0..4).map(|_| stack.connect(REMOTE, AIRDROP_PORT, now)).collect();
        assert_eq!(stack.pending_connects.len(), 4);
        assert!(pending.iter_mut().all(|rx| rx.try_recv().is_err()), "예산 안의 연결은 아직 대기 중이어야 함");
        let sockets = stack.sockets.iter().count();
        let mut refused = stack.connect(REMOTE, AIRDROP_PORT, now);
        assert!(is_budget_error(&mut refused));
        assert_eq!(stack.sockets.iter().count(), sockets, "거절된 연결이 소켓을 할당함");
        assert_eq!(stack.pending_connects.len(), 4);
        assert_eq!(stack.listeners.len(), 2);
    }

    #[tokio::test]
    async fn cancelled_upload_aborts_queued_bytes_at_the_next_open_window() {
        use tokio::io::AsyncWriteExt;
        let (mut sender, _receiver, mut upload, _incoming, now) =
            established_pair(NetConfig::new([2, 0, 0, 0, 0, 2]));
        sender.device.set_tx_gate(false);
        upload.write_all(&[42; 8192]).await.unwrap();
        sender.poll(now);
        assert_eq!(sender.sockets.get::<tcp::Socket>(sender.conns[0].handle).send_queue(), 8192);
        upload.abort_handle()();
        drop(upload);
        sender.poll(now);
        sender.device.set_tx_gate(true);
        sender.poll(now);
        let frame = sender.device.pop_tx_frame().unwrap();
        let rst = smoltcp::wire::TcpPacket::new_checked(&frame[ETH_HEADER_LEN + 40..]).unwrap();
        assert!(rst.rst() && rst.payload().is_empty());
        sender.poll(now);
        assert!(sender.conns.is_empty());
    }

    #[test]
    fn repeated_syn_after_listener_slot_reuse_establishes_only_one_connection() {
        let now = Instant::from_millis(1);
        let mut client = stack(8);
        let mut server = NetStack::new(NetConfig::new([2, 0, 0, 0, 0, 2]), now);
        let mut connected = client.connect(server.link_local(), AIRDROP_PORT, now);
        client.poll(now);
        let next_tcp = |device: &mut AwdlDevice| std::iter::from_fn(|| device.pop_tx_frame()).find(|f| f[ETH_HEADER_LEN + 6] == 6);
        let syn = next_tcp(&mut client.device).unwrap();

        // Reserve the lower slot until the first SYN has reached the higher listener.
        let lower = server.listeners.remove(0);
        let mut reserved = server.sockets.get_mut::<tcp::Socket>(lower);
        reserved.close();
        reserved.listen(AIRDROP_PORT + 1).unwrap();
        server.device.push_rx_frame(&syn);
        server.poll(now);
        let syn_ack = next_tcp(&mut server.device).unwrap();
        reserved = server.sockets.get_mut::<tcp::Socket>(lower);
        reserved.close();
        reserved.listen(AIRDROP_PORT).unwrap();
        server.listeners.push(lower);

        server.device.push_rx_frame(&syn);
        server.poll(now);
        assert_eq!(server.half_open.len(), 1);
        assert!(next_tcp(&mut server.device).is_none(), "second SYN-ACK for the same connection");
        client.device.push_rx_frame(&syn_ack);
        client.poll(now);
        server.device.push_rx_frame(&next_tcp(&mut client.device).unwrap());
        assert_eq!(server.poll(now).len(), 1);
        assert!(connected.try_recv().unwrap().is_ok());
    }

    #[test]
    fn connect_retry_establishes_tcp_after_a_budget_slot_is_freed() {
        let mut now = Instant::from_millis(1);
        let mut client = stack(3);
        let mut server = NetStack::new(NetConfig::new([2, 0, 0, 0, 0, 2]), now);
        let peer = server.link_local();
        let occupied = client.connect(peer, AIRDROP_PORT, now);
        assert!(is_budget_error(&mut client.connect(peer, AIRDROP_PORT, now)));
        drop(occupied);
        client.poll(now);

        let mut retry = client.connect(peer, AIRDROP_PORT, now);
        for _ in 0..10 {
            now += Duration::from_millis(1);
            client.poll(now);
            while let Some(frame) = client.device.pop_tx_frame() {
                server.device.push_rx_frame(&frame);
            }
            server.poll(now);
            while let Some(frame) = server.device.pop_tx_frame() {
                client.device.push_rx_frame(&frame);
            }
        }
        let stream = retry.try_recv().expect("TCP handshake did not finish").expect("retry failed");
        assert_eq!(stream.remote, Some(SocketAddr::new(peer.into(), AIRDROP_PORT)));
    }

    #[test]
    fn cancelled_connect_releases_its_socket_before_the_deadline() {
        let now = Instant::from_millis(1);
        let mut stack = stack(4);
        let first = stack.connect(REMOTE, AIRDROP_PORT, now);
        let _second = stack.connect(REMOTE, AIRDROP_PORT, now);
        drop(first);
        stack.poll(now);
        assert_eq!(stack.pending_connects.len(), 1);
        assert_eq!(stack.total_tcp_sockets(), 3);
        let mut replacement = stack.connect(REMOTE, AIRDROP_PORT, now);
        assert!(matches!(replacement.try_recv(), Err(oneshot::error::TryRecvError::Empty)));
    }

    #[test]
    fn poll_delay_includes_handshake_deadline() {
        let now = Instant::from_millis(10);
        let mut stack = stack(4);
        stack.config.syn_timeout = Duration::from_millis(1);
        let mut pending = stack.connect(REMOTE, AIRDROP_PORT, now);
        stack.poll(now);
        assert_eq!(stack.poll_delay(now), Some(Duration::from_millis(1)));
        stack.poll(now + Duration::from_millis(1));
        assert!(matches!(pending.try_recv(), Ok(Err(e)) if e.kind() == io::ErrorKind::TimedOut));
    }

    #[tokio::test]
    async fn dropping_stack_wakes_backpressured_writer() {
        use tokio::io::AsyncWriteExt;
        let mut stack = stack(4);
        let handle = stack.listeners.pop().unwrap();
        let mut stream = stack.bridge(handle);
        stream.write_all(&vec![0; TX_IN_FLIGHT_CAP]).await.unwrap();
        let (ready_tx, ready_rx) = oneshot::channel();
        let writer = tokio::spawn(async move {
            let mut write = std::pin::pin!(stream.write_all(b"x"));
            tokio::select! {
                biased;
                _ = &mut write => panic!("full bridge accepted another write"),
                () = std::future::ready(()) => {}
            }
            ready_tx.send(()).unwrap();
            write.await
        });
        ready_rx.await.unwrap();
        drop(stack);
        let result = tokio::time::timeout(std::time::Duration::from_secs(2), writer).await.unwrap().unwrap();
        assert_eq!(result.unwrap_err().kind(), io::ErrorKind::BrokenPipe);
    }

    /// 전체 예산이 거의 찼을 때 아웃바운드는 인바운드용 슬롯 2개를 남기고 거절된다.
    #[test]
    fn connect_preserves_inbound_listener_slots() {
        let now = Instant::from_millis(1);
        let mut stack = stack(8);
        for _ in 0..5 {
            let socket = stack.new_tcp_socket(stack.config.tcp_tx_buffer);
            let handle = stack.sockets.add(socket);
            stack.half_open.push((handle, now));
        }
        let mut accepted = stack.connect(REMOTE, AIRDROP_PORT, now);
        assert!(accepted.try_recv().is_err(), "예산 안의 연결은 대기 상태여야 함");
        assert_eq!(stack.pending_connects.len(), 1);
        let mut refused = stack.connect(REMOTE, AIRDROP_PORT, now);
        assert!(is_budget_error(&mut refused));
        assert_eq!(stack.pending_connects.len(), 1);
        // 남은 예산 2개는 인바운드 Listen 소켓 몫이다.
        stack.refill_listeners();
        assert_eq!(stack.listeners.len(), 2);
        assert!(stack.total_tcp_sockets() <= 8);
    }

    /// 리스너 보충과 아웃바운드 연결이 함께 일어나도 전체 TCP 소켓 수는 `max_connections`를 넘지 않는다.
    #[test]
    fn refill_listeners_accounts_for_pending_connects() {
        let now = Instant::from_millis(1);
        let mut stack = stack(4);
        // 초기 리스너 2개 + 아웃바운드 2개 = 4개(상한)
        let _a = stack.connect(REMOTE, AIRDROP_PORT, now);
        let _b = stack.connect(REMOTE, AIRDROP_PORT, now);
        assert_eq!(stack.total_tcp_sockets(), 4);
        // 리스너 하나가 반개방으로 이동하면(half_open=1, listeners=1, pending=2 -> 합 4) 새 리스너를 추가하면 안 된다.
        let h = stack.listeners.pop().unwrap();
        stack.half_open.push((h, now));
        stack.refill_listeners();
        assert_eq!(stack.listeners.len(), 1);
        assert_eq!(stack.total_tcp_sockets(), 4);
    }

    /// 무선 학습 피어 캐시는 상한(64)과 TTL을 지키고 정적 테이블을 오염시키지 않는다.
    #[test]
    fn learn_peer_is_bounded_and_expires() {
        let mut dev = AwdlDevice::new([0x02, 0, 0, 0, 0, 1]);
        let t0 = std::time::Instant::now();
        for i in 0..(LEARNED_NEIGHBOR_CAP + 20) {
            let mac = [0x02, 0xaa, 0, 0, (i >> 8) as u8, i as u8];
            let ip = eui64_link_local(mac);
            dev.neighbors.learn(ip, mac, t0 + std::time::Duration::from_millis(i as u64));
            assert!(dev.neighbors.learned.len() <= LEARNED_NEIGHBOR_CAP);
        }
        assert!(dev.neighbors.statics.is_empty());
        // learn_peer 공개 메서드도 statics가 아니라 learned에만 기록한다.
        let ip = dev.learn_peer([0x02, 0xbb, 1, 2, 3, 4]);
        assert!(dev.neighbors.statics.is_empty());
        assert!(dev.neighbors.learned.contains_key(&ip));
    }
}
