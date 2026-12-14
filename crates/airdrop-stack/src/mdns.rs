//! `_airdrop._tcp.local` mDNS 응답기 (RFC 6762 / RFC 6763).
//!
//! 패킷 단위 순수 함수로 구현되어 있어 smoltcp UDP 소켓 없이도 테스트할 수 있다.
//! - PTR `_airdrop._tcp.local` → `<instance>._airdrop._tcp.local`
//! - SRV `<instance>` → `<host>.local:8770`
//! - TXT `<instance>` → `flags=<n>`
//! - AAAA `<host>.local` → 링크-로컬 주소
//! - QU 비트(질문 class 최상위 비트)가 켜진 질문, 또는 출발 포트가 5353이 아닌
//!   레거시 유니캐스트 질의는 질의자에게 유니캐스트로 응답한다.

use std::collections::HashMap;
use std::net::{Ipv6Addr, SocketAddr};

pub const SERVICE: &str = "_airdrop._tcp.local";
pub const SERVICES_META: &str = "_services._dns-sd._udp.local";

pub const TYPE_A: u16 = 1;
pub const TYPE_PTR: u16 = 12;
pub const TYPE_TXT: u16 = 16;
pub const TYPE_AAAA: u16 = 28;
pub const TYPE_SRV: u16 = 33;
pub const TYPE_ANY: u16 = 255;

const CLASS_IN: u16 = 1;
const CACHE_FLUSH: u16 = 0x8000;
const QU_BIT: u16 = 0x8000;

#[derive(Debug, Clone)]
pub struct MdnsConfig {
    /// 서비스 인스턴스 이름 (AirDrop은 보통 12자리 16진수 ID).
    pub instance: String,
    /// `.local`을 뺀 호스트 이름.
    pub hostname: String,
    pub port: u16,
    /// TXT `flags=` 값 (AirDrop 기능 비트, 기본 1017 = 0x3f9: SUPPORTS_DVZIP(0x02) 비활성).
    pub flags: u16,
    pub addr: Ipv6Addr,
    pub ttl: u32,
}

impl MdnsConfig {
    pub fn new(instance: impl Into<String>, hostname: impl Into<String>, addr: Ipv6Addr) -> Self {
        Self {
            instance: instance.into(),
            hostname: hostname.into(),
            port: crate::net::AIRDROP_PORT,
            flags: 1017,
            addr,
            ttl: 120,
        }
    }

    pub fn instance_name(&self) -> String {
        format!("{}.{SERVICE}", self.instance)
    }

    pub fn host_name(&self) -> String {
        format!("{}.local", self.hostname)
    }
}

/// 응답을 보낼 목적지.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReplyDest {
    /// `[ff02::fb]:5353`
    Multicast,
    Unicast(SocketAddr),
}

#[derive(Debug, Clone)]
pub struct MdnsReply {
    pub packet: Vec<u8>,
    pub dest: ReplyDest,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Question {
    pub name: String,
    pub qtype: u16,
    pub unicast_response: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RData {
    Ptr(String),
    Srv { priority: u16, weight: u16, port: u16, target: String },
    Txt(Vec<String>),
    Aaaa(Ipv6Addr),
    Other(Vec<u8>),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Record {
    pub name: String,
    pub rtype: u16,
    pub class: u16,
    pub ttl: u32,
    pub data: RData,
}

#[derive(Debug, Clone)]
pub struct Message {
    pub id: u16,
    pub flags: u16,
    pub questions: Vec<Question>,
    /// answer + authority + additional 섹션 전체.
    pub records: Vec<Record>,
    pub answer_count: usize,
}

impl Message {
    pub fn is_response(&self) -> bool {
        self.flags & 0x8000 != 0
    }

    fn is_successful_response(&self) -> bool {
        self.is_response() && self.flags & 0x780f == 0
    }
}

pub struct MdnsResponder {
    config: MdnsConfig,
}

impl MdnsResponder {
    pub fn new(config: MdnsConfig) -> Self {
        Self { config }
    }

    pub fn config(&self) -> &MdnsConfig {
        &self.config
    }

    /// 수신한 mDNS 패킷을 처리해 필요 시 응답을 만든다.
    pub fn handle_packet(&self, packet: &[u8], src: SocketAddr) -> Option<MdnsReply> {
        let msg = parse_message(packet)?;
        if msg.is_response() || msg.flags & 0x7800 != 0 {
            return None; // 응답 패킷 또는 표준 QUERY 이외 opcode
        }
        let legacy = src.port() != crate::net::MDNS_PORT;
        let instance = self.config.instance_name();
        let host = self.config.host_name();

        let mut answers: Vec<u16> = Vec::new(); // 레코드 종류 (TYPE_*), 중복 제거
        let mut want_unicast = true;
        let mut matched_questions = Vec::new();
        for q in &msg.questions {
            let name = q.name.as_str();
            let any = q.qtype == TYPE_ANY;
            let mut hit = Vec::new();
            if name.eq_ignore_ascii_case(SERVICE) && (q.qtype == TYPE_PTR || any) {
                hit.push(TYPE_PTR);
            }
            if name.eq_ignore_ascii_case(SERVICES_META) && (q.qtype == TYPE_PTR || any) {
                hit.push(META_PTR);
            }
            if name.eq_ignore_ascii_case(&instance) {
                if q.qtype == TYPE_SRV || any {
                    hit.push(TYPE_SRV);
                }
                if q.qtype == TYPE_TXT || any {
                    hit.push(TYPE_TXT);
                }
            }
            if name.eq_ignore_ascii_case(&host) && (q.qtype == TYPE_AAAA || any) {
                hit.push(TYPE_AAAA);
            }
            if !hit.is_empty() {
                want_unicast &= q.unicast_response;
                matched_questions.push(q.clone());
                for h in hit {
                    if !answers.contains(&h) {
                        answers.push(h);
                    }
                }
            }
        }
        if answers.is_empty() {
            return None;
        }

        // 추가 섹션: PTR 응답에는 SRV/TXT/AAAA, SRV 응답에는 AAAA
        let mut additionals = Vec::new();
        if answers.contains(&TYPE_PTR) {
            additionals.extend([TYPE_SRV, TYPE_TXT, TYPE_AAAA]);
        }
        if answers.contains(&TYPE_SRV) {
            additionals.push(TYPE_AAAA);
        }
        additionals.retain(|t| !answers.contains(t));
        additionals.dedup();

        let ttl = if legacy { self.config.ttl.min(10) } else { self.config.ttl };
        let mut w = Writer::default();
        w.u16(if legacy { msg.id } else { 0 });
        w.u16(0x8400); // QR + AA
        w.u16(if legacy { matched_questions.len() as u16 } else { 0 });
        w.u16(answers.len() as u16);
        w.u16(0);
        w.u16(additionals.len() as u16);
        if legacy {
            for q in &matched_questions {
                w.name(&q.name);
                w.u16(q.qtype);
                w.u16(CLASS_IN);
            }
        }
        for t in answers.iter().chain(additionals.iter()) {
            self.write_record(&mut w, *t, ttl, !legacy);
        }

        let dest = if legacy || want_unicast { ReplyDest::Unicast(src) } else { ReplyDest::Multicast };
        Some(MdnsReply { packet: w.buf, dest })
    }

    /// 서비스 시작 시 보낼 비요청(unsolicited) 알림 패킷.
    pub fn announcement(&self) -> Vec<u8> {
        self.service_records(self.config.ttl)
    }

    pub fn goodbye(&self) -> MdnsReply {
        MdnsReply { packet: self.service_records(0), dest: ReplyDest::Multicast }
    }

    fn service_records(&self, ttl: u32) -> Vec<u8> {
        let mut w = Writer::default();
        w.u16(0);
        w.u16(0x8400);
        w.u16(0);
        w.u16(4);
        w.u16(0);
        w.u16(0);
        for t in [TYPE_PTR, TYPE_SRV, TYPE_TXT, TYPE_AAAA] {
            self.write_record(&mut w, t, ttl, true);
        }
        w.buf
    }

    fn write_record(&self, w: &mut Writer, kind: u16, ttl: u32, flush: bool) {
        let c = &self.config;
        let unique = if flush { CLASS_IN | CACHE_FLUSH } else { CLASS_IN };
        match kind {
            TYPE_PTR => {
                w.name(SERVICE);
                w.rr_head(TYPE_PTR, CLASS_IN, ttl);
                w.rdata(|w| w.name(&c.instance_name()));
            }
            META_PTR => {
                w.name(SERVICES_META);
                w.rr_head(TYPE_PTR, CLASS_IN, ttl);
                w.rdata(|w| w.name(SERVICE));
            }
            TYPE_SRV => {
                w.name(&c.instance_name());
                w.rr_head(TYPE_SRV, unique, ttl);
                w.rdata(|w| {
                    w.u16(0);
                    w.u16(0);
                    w.u16(c.port);
                    w.name(&c.host_name());
                });
            }
            TYPE_TXT => {
                w.name(&c.instance_name());
                w.rr_head(TYPE_TXT, unique, ttl);
                w.rdata(|w| {
                    let s = format!("flags={}", c.flags);
                    w.buf.push(s.len() as u8);
                    w.buf.extend_from_slice(s.as_bytes());
                });
            }
            TYPE_AAAA => {
                w.name(&c.host_name());
                w.rr_head(TYPE_AAAA, unique, ttl);
                w.rdata(|w| w.buf.extend_from_slice(&c.addr.octets()));
            }
            _ => unreachable!(),
        }
    }
}

/// mDNS 응답에서 발견된 주변 AirDrop 피어 정보.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiscoveredPeer {
    /// 서비스 인스턴스 ID (예: 12자리 16진수).
    pub id: String,
    pub ip: Ipv6Addr,
    pub port: u16,
    pub flags: Option<u16>,
}

/// `_airdrop._tcp.local` PTR 탐색 질의 패킷을 생성한다 (QM 멀티캐스트 응답 요청).
pub fn browse_query() -> Vec<u8> {
    build_query(0, &[(SERVICE, TYPE_PTR, false)])
}

/// `_airdrop._tcp.local` PTR 탐색 질의 패킷을 생성한다 (QU 유니캐스트 응답 요청: Apple mDNSResponder 즉시 응답 유도).
pub fn browse_query_unicast() -> Vec<u8> {
    build_query(0, &[(SERVICE, TYPE_PTR, true)])
}

fn strip_service_suffix(name: &str) -> Option<String> {
    let suffix = format!(".{SERVICE}");
    let lower = name.to_ascii_lowercase();
    if lower.ends_with(&suffix) {
        let id = &name[..name.len() - suffix.len()];
        if !id.is_empty() && !id.contains('.') {
            return Some(id.to_owned());
        }
    }
    None
}

/// 수신한 mDNS 응답 패킷에서 주변 AirDrop 피어를 추출한다 (`own_instance` 제외).
pub fn parse_discovered_peers(packet: &[u8], src_ip: Ipv6Addr, own_instance: &str) -> Vec<DiscoveredPeer> {
    let Some(msg) = parse_message(packet) else { return Vec::new() };
    if !msg.is_successful_response() {
        return Vec::new();
    }
    let mut ids: Vec<String> = Vec::new();
    let mut srvs: std::collections::HashMap<String, (u16, String)> = std::collections::HashMap::new();
    let mut flags_map: std::collections::HashMap<String, u16> = std::collections::HashMap::new();
    let mut aaaas: std::collections::HashMap<String, Ipv6Addr> = std::collections::HashMap::new();

    for rec in &msg.records {
        if rec.ttl == 0 || rec.class & !CACHE_FLUSH != CLASS_IN {
            continue;
        }
        match &rec.data {
            RData::Ptr(target) if rec.name.eq_ignore_ascii_case(SERVICE) => {
                if let Some(id) = strip_service_suffix(target)
                    && !id.eq_ignore_ascii_case(own_instance)
                    && !ids.iter().any(|x| x.eq_ignore_ascii_case(&id))
                {
                    ids.push(id);
                }
            }
            RData::Srv { port, target, .. } => {
                if let Some(id) = strip_service_suffix(&rec.name)
                    && !id.eq_ignore_ascii_case(own_instance)
                {
                    if !ids.iter().any(|x| x.eq_ignore_ascii_case(&id)) {
                        ids.push(id.clone());
                    }
                    srvs.insert(id.to_ascii_lowercase(), (*port, target.to_ascii_lowercase()));
                }
            }
            RData::Txt(items) => {
                if let Some(id) = strip_service_suffix(&rec.name) {
                    for item in items {
                        if let Some(v) = item.strip_prefix("flags=").and_then(|s| s.parse::<u16>().ok()) {
                            flags_map.insert(id.to_ascii_lowercase(), v);
                        }
                    }
                }
            }
            RData::Aaaa(ip) => {
                aaaas.insert(rec.name.to_ascii_lowercase(), *ip);
            }
            _ => {}
        }
    }

    ids.into_iter()
        .map(|id| {
            let key = id.to_ascii_lowercase();
            let (port, ip) = match srvs.get(&key) {
                Some((port, target)) => (*port, aaaas.get(target).copied().unwrap_or(src_ip)),
                None => (crate::net::AIRDROP_PORT, src_ip),
            };
            DiscoveredPeer { id, ip, port, flags: flags_map.get(&key).copied() }
        })
        .collect()
}

/// 인스턴스의 SRV·TXT를 묻는 후속 질의 (PTR만 받은 피어의 실제 포트·호스트 확인용).
pub fn service_query(instance: &str) -> Vec<u8> {
    let name = format!("{instance}.{SERVICE}");
    build_query(0, &[(name.as_str(), TYPE_SRV, false), (name.as_str(), TYPE_TXT, false)])
}

/// SRV 대상 호스트의 AAAA를 묻는 후속 질의.
pub fn address_query(host: &str) -> Vec<u8> {
    build_query(0, &[(host, TYPE_AAAA, false)])
}

/// PTR 이후 SRV/AAAA가 오지 않을 때 PTR + 패킷 출발 주소(+기본 포트)로 확정하는 대기 시간.
pub const RESOLVE_FALLBACK_MS: u64 = 1500;
/// 후속 질의 재전송 간격.
const RESOLVE_QUERY_INTERVAL_MS: u64 = 500;
const MAX_PENDING_PEERS: usize = 64;

struct PendingPeer {
    id: String,
    src_ip: Ipv6Addr,
    /// SRV에서 확인한 (포트, 소문자 대상 호스트).
    srv: Option<(u16, String)>,
    addr: Option<Ipv6Addr>,
    flags: Option<u16>,
    first_seen_ms: u64,
    next_query_ms: u64,
}

impl PendingPeer {
    fn resolve(&self, aliases: &mut Vec<(String, Ipv6Addr, Ipv6Addr)>) -> DiscoveredPeer {
        let ip = self.addr.unwrap_or(self.src_ip);
        aliases.retain(|(id, src, _)| !(*src == self.src_ip && id.eq_ignore_ascii_case(&self.id)));
        if ip != self.src_ip {
            if aliases.len() == MAX_PENDING_PEERS {
                aliases.remove(0);
            }
            aliases.push((self.id.clone(), self.src_ip, ip));
        }
        let port = self.srv.as_ref().map_or(crate::net::AIRDROP_PORT, |(port, _)| *port);
        DiscoveredPeer { id: self.id.clone(), ip, port, flags: self.flags }
    }
}

/// 2단계 mDNS 해석기 (PTR → SRV → AAAA).
///
/// PTR·SRV·AAAA가 한 패킷에 함께 오면 지연 없이 즉시 확정한다. 일부만 온 피어는 보류해 두고
/// [`Self::poll`]이 [`service_query`]/[`address_query`] 후속 질의를 내보내며, 나머지 레코드가
/// 도착하면 실제 SRV 포트와 AAAA 주소로 확정한다. [`RESOLVE_FALLBACK_MS`] 안에 오지 않으면
/// 알고 있는 정보(없으면 기본 포트·패킷 출발 주소)로 확정해 단일 패킷 레거시 피어도 동작한다.
#[derive(Default)]
pub struct PeerResolver {
    pending: Vec<PendingPeer>,
    // A PTR-only goodbye carries the sender address, which can differ from the resolved AAAA.
    address_aliases: Vec<(String, Ipv6Addr, Ipv6Addr)>,
    departed: Vec<(String, Ipv6Addr)>,
}

impl PeerResolver {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn take_departed_peers(&mut self) -> Vec<(String, Ipv6Addr)> {
        std::mem::take(&mut self.departed)
    }

    fn entry(&mut self, id: &str, src_ip: Ipv6Addr, now_ms: u64) -> &mut PendingPeer {
        let idx = match self.pending.iter().position(|p| p.id.eq_ignore_ascii_case(id)) {
            Some(idx) => idx,
            None => {
                if self.pending.len() >= MAX_PENDING_PEERS {
                    self.pending.remove(0);
                }
                self.pending.push(PendingPeer {
                    id: id.to_owned(),
                    src_ip,
                    srv: None,
                    addr: None,
                    flags: None,
                    first_seen_ms: now_ms,
                    next_query_ms: now_ms,
                });
                self.pending.len() - 1
            }
        };
        &mut self.pending[idx]
    }

    /// 수신한 mDNS 응답 패킷을 반영하고, 이 패킷으로 해석이 끝난 피어를 반환한다 (`own_instance` 제외).
    pub fn handle_packet(
        &mut self,
        packet: &[u8],
        src_ip: Ipv6Addr,
        own_instance: &str,
        now_ms: u64,
    ) -> Vec<DiscoveredPeer> {
        let Some(msg) = parse_message(packet) else { return Vec::new() };
        if !msg.is_successful_response() {
            return Vec::new();
        }
        let mut goodbyes = Vec::new();
        let mut flags_map: HashMap<String, u16> = HashMap::new();
        let mut aaaas: HashMap<String, Ipv6Addr> = HashMap::new();
        for rec in &msg.records {
            if rec.class & !CACHE_FLUSH != CLASS_IN {
                continue;
            }
            match &rec.data {
                RData::Ptr(target) if rec.name.eq_ignore_ascii_case(SERVICE) => {
                    let Some(id) = strip_service_suffix(target) else { continue };
                    if id.eq_ignore_ascii_case(own_instance) {
                        continue;
                    }
                    if rec.ttl == 0 {
                        goodbyes.push(id);
                    } else {
                        self.entry(&id, src_ip, now_ms);
                    }
                }
                RData::Srv { port, target, .. } if rec.ttl != 0 => {
                    if let Some(id) = strip_service_suffix(&rec.name)
                        && !id.eq_ignore_ascii_case(own_instance)
                    {
                        let target = target.to_ascii_lowercase();
                        let peer = self.entry(&id, src_ip, now_ms);
                        if peer.srv.as_ref().is_some_and(|(_, old)| *old != target) {
                            peer.addr = None;
                        }
                        peer.srv = Some((*port, target));
                    }
                }
                RData::Txt(items) if rec.ttl != 0 => {
                    if let Some(id) = strip_service_suffix(&rec.name)
                        && let Some(v) = items.iter().find_map(|i| i.strip_prefix("flags=")?.parse::<u16>().ok())
                    {
                        flags_map.insert(id.to_ascii_lowercase(), v);
                    }
                }
                RData::Aaaa(ip) if rec.ttl != 0 => {
                    // 한 호스트에 주소가 여럿이면 AWDL에서 도달 가능한 링크-로컬을 우선한다
                    let slot = aaaas.entry(rec.name.to_ascii_lowercase()).or_insert(*ip);
                    if ip.is_unicast_link_local() && !slot.is_unicast_link_local() {
                        *slot = *ip;
                    }
                }
                _ => {}
            }
        }
        // 같은 패킷에 SRV가 뒤따라도 goodbye가 취소한 조회를 다시 시작하지 않는다.
        for id in goodbyes {
            self.pending.retain(|p| !(p.src_ip == src_ip && p.id.eq_ignore_ascii_case(&id)));
            let ip = self.address_aliases.iter()
                .find(|(name, src, _)| *src == src_ip && name.eq_ignore_ascii_case(&id))
                .map_or(src_ip, |(_, _, ip)| *ip);
            if !self.departed.iter().any(|(name, addr)| *addr == ip && name.eq_ignore_ascii_case(&id)) {
                self.departed.push((id, ip));
            }
        }
        // 레코드 순서와 무관하게 TXT·AAAA를 보류 중인 피어에 반영한다
        for peer in &mut self.pending {
            if let Some(v) = flags_map.get(&peer.id.to_ascii_lowercase()) {
                peer.flags = Some(*v);
            }
            if let Some((_, target)) = &peer.srv
                && let Some(ip) = aaaas.get(target)
            {
                peer.addr = Some(*ip);
            }
        }
        let mut resolved = Vec::new();
        self.pending.retain(|p| match (&p.srv, p.addr) {
            (Some(_), Some(_)) => {
                resolved.push(p.resolve(&mut self.address_aliases));
                false
            }
            _ => true,
        });
        resolved
    }

    /// 지금 보내야 할 후속 질의 패킷과, 대기 시간이 지나 폴백으로 확정된 피어를 반환한다.
    pub fn poll(&mut self, now_ms: u64) -> (Vec<Vec<u8>>, Vec<DiscoveredPeer>) {
        let mut queries = Vec::new();
        let mut resolved = Vec::new();
        self.pending.retain_mut(|p| {
            if now_ms.saturating_sub(p.first_seen_ms) >= RESOLVE_FALLBACK_MS {
                resolved.push(p.resolve(&mut self.address_aliases));
                return false;
            }
            if now_ms >= p.next_query_ms {
                p.next_query_ms = now_ms.saturating_add(RESOLVE_QUERY_INTERVAL_MS);
                queries.push(match &p.srv {
                    None => service_query(&p.id),
                    Some((_, target)) => address_query(target),
                });
            }
            true
        });
        (queries, resolved)
    }

    /// 다음 후속 질의 또는 폴백 확정이 필요한 시각(ms). 보류 중인 피어가 없으면 `None`.
    pub fn next_deadline_ms(&self) -> Option<u64> {
        self.pending.iter().map(|p| p.next_query_ms.min(p.first_seen_ms.saturating_add(RESOLVE_FALLBACK_MS))).min()
    }
}

/// 응답 패킷 생성기 (테스트/디버그용). 모든 레코드를 answer 섹션에 넣는다.
pub fn build_response(records: &[Record]) -> Vec<u8> {
    let mut w = Writer::default();
    w.u16(0);
    w.u16(0x8400);
    w.u16(0);
    w.u16(records.len() as u16);
    w.u16(0);
    w.u16(0);
    for r in records {
        w.name(&r.name);
        w.rr_head(r.rtype, r.class, r.ttl);
        w.rdata(|w| match &r.data {
            RData::Ptr(target) => w.name(target),
            RData::Srv { priority, weight, port, target } => {
                w.u16(*priority);
                w.u16(*weight);
                w.u16(*port);
                w.name(target);
            }
            RData::Txt(items) => {
                for item in items {
                    let bytes = &item.as_bytes()[..item.len().min(255)];
                    w.buf.push(bytes.len() as u8);
                    w.buf.extend_from_slice(bytes);
                }
            }
            RData::Aaaa(ip) => w.buf.extend_from_slice(&ip.octets()),
            RData::Other(raw) => w.buf.extend_from_slice(raw),
        });
    }
    w.buf
}

/// `_services._dns-sd._udp.local` PTR 응답용 내부 구분값.
const META_PTR: u16 = 0xFFFF;

#[derive(Default)]
struct Writer {
    buf: Vec<u8>,
}

impl Writer {
    fn u16(&mut self, v: u16) {
        self.buf.extend_from_slice(&v.to_be_bytes());
    }

    fn name(&mut self, name: &str) {
        for label in name.trim_end_matches('.').split('.').filter(|l| !l.is_empty()) {
            let bytes = &label.as_bytes()[..label.len().min(63)];
            self.buf.push(bytes.len() as u8);
            self.buf.extend_from_slice(bytes);
        }
        self.buf.push(0);
    }

    fn rr_head(&mut self, rtype: u16, class: u16, ttl: u32) {
        self.u16(rtype);
        self.u16(class);
        self.buf.extend_from_slice(&ttl.to_be_bytes());
    }

    fn rdata(&mut self, f: impl FnOnce(&mut Self)) {
        let len_pos = self.buf.len();
        self.u16(0);
        f(self);
        let len = (self.buf.len() - len_pos - 2) as u16;
        self.buf[len_pos..len_pos + 2].copy_from_slice(&len.to_be_bytes());
    }
}

struct Reader<'a> {
    msg: &'a [u8],
    pos: usize,
}

impl<'a> Reader<'a> {
    fn u16(&mut self) -> Option<u16> {
        let b = self.msg.get(self.pos..self.pos + 2)?;
        self.pos += 2;
        Some(u16::from_be_bytes([b[0], b[1]]))
    }

    fn u32(&mut self) -> Option<u32> {
        Some(((self.u16()? as u32) << 16) | self.u16()? as u32)
    }

    fn bytes(&mut self, n: usize) -> Option<&'a [u8]> {
        let b = self.msg.get(self.pos..self.pos.checked_add(n)?)?;
        self.pos += n;
        Some(b)
    }

    fn name(&mut self) -> Option<String> {
        let (name, end) = read_name(self.msg, self.pos)?;
        self.pos = end;
        Some(name)
    }
}

/// 압축 포인터를 지원하는 DNS 이름 디코더. (이름, 포인터 이전 끝 위치) 반환.
fn read_name(msg: &[u8], start: usize) -> Option<(String, usize)> {
    let mut labels: Vec<String> = Vec::new();
    let mut pos = start;
    let mut end = None;
    let mut jumps = 0;
    let mut total = 0usize;
    loop {
        let len = *msg.get(pos)? as usize;
        match len & 0xC0 {
            0x00 => {
                if len == 0 {
                    return Some((labels.join("."), end.unwrap_or(pos + 1)));
                }
                let label = msg.get(pos + 1..pos + 1 + len)?;
                total += len + 1;
                if total > 255 {
                    return None;
                }
                labels.push(String::from_utf8_lossy(label).into_owned());
                pos += 1 + len;
            }
            0xC0 => {
                let ptr = ((len & 0x3F) << 8) | *msg.get(pos + 1)? as usize;
                end.get_or_insert(pos + 2);
                jumps += 1;
                if jumps > 32 || ptr >= msg.len() {
                    return None;
                }
                pos = ptr;
            }
            _ => return None,
        }
    }
}

/// DNS 메시지 파서 (질문/레코드 모두).
pub fn parse_message(msg: &[u8]) -> Option<Message> {
    let mut r = Reader { msg, pos: 0 };
    let id = r.u16()?;
    let flags = r.u16()?;
    let qd = r.u16()? as usize;
    let an = r.u16()? as usize;
    let ns = r.u16()? as usize;
    let ar = r.u16()? as usize;
    if qd > 64 || an + ns + ar > 256 {
        return None;
    }
    let mut questions = Vec::with_capacity(qd);
    for _ in 0..qd {
        let name = r.name()?;
        let qtype = r.u16()?;
        let qclass = r.u16()?;
        questions.push(Question { name, qtype, unicast_response: qclass & QU_BIT != 0 });
    }
    let mut records = Vec::new();
    for _ in 0..an + ns + ar {
        let name = r.name()?;
        let rtype = r.u16()?;
        let class = r.u16()?;
        let ttl = r.u32()?;
        let rdlen = r.u16()? as usize;
        let rd_start = r.pos;
        let raw = r.bytes(rdlen)?;
        // Compression pointers can reference the whole packet, but their wire bytes must fit in RDATA.
        let rdata_name = |offset| {
            let (name, end) = read_name(msg, rd_start + offset)?;
            (end == r.pos).then_some(name)
        };
        let data = match rtype {
            TYPE_PTR => RData::Ptr(rdata_name(0)?),
            TYPE_SRV if rdlen >= 7 => RData::Srv {
                priority: u16::from_be_bytes([raw[0], raw[1]]),
                weight: u16::from_be_bytes([raw[2], raw[3]]),
                port: u16::from_be_bytes([raw[4], raw[5]]),
                target: rdata_name(6)?,
            },
            TYPE_TXT => {
                let mut out = Vec::new();
                let mut i = 0;
                while i < raw.len() {
                    let l = raw[i] as usize;
                    out.push(String::from_utf8_lossy(raw.get(i + 1..i + 1 + l)?).into_owned());
                    i += 1 + l;
                }
                RData::Txt(out)
            }
            TYPE_AAAA if rdlen == 16 => RData::Aaaa(Ipv6Addr::from(<[u8; 16]>::try_from(raw).ok()?)),
            _ => RData::Other(raw.to_vec()),
        };
        records.push(Record { name, rtype, class, ttl, data });
    }
    Some(Message { id, flags, questions, records, answer_count: an })
}

/// 질의 패킷 생성기 (테스트/디버그용).
pub fn build_query(id: u16, questions: &[(&str, u16, bool)]) -> Vec<u8> {
    let mut w = Writer::default();
    w.u16(id);
    w.u16(0);
    w.u16(questions.len() as u16);
    w.u16(0);
    w.u16(0);
    w.u16(0);
    for (name, qtype, qu) in questions {
        w.name(name);
        w.u16(*qtype);
        w.u16(if *qu { CLASS_IN | QU_BIT } else { CLASS_IN });
    }
    w.buf
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ptr_goodbye_records_the_resolved_peer_once_and_cancels_pending_lookup() {
        let src = Ipv6Addr::from(1);
        let ip = Ipv6Addr::from(2);
        let phone = MdnsResponder::new(MdnsConfig::new("Phone", "host", ip));
        let ptr = Record {
            name: SERVICE.into(), rtype: TYPE_PTR, class: CLASS_IN, ttl: 120,
            data: RData::Ptr(format!("Phone.{SERVICE}")),
        };
        let mut resolver = PeerResolver::new();
        assert_eq!(resolver.handle_packet(&phone.announcement(), src, "", 0)[0].ip, ip);
        resolver.handle_packet(&build_response(std::slice::from_ref(&ptr)), src, "", 1);
        let goodbye = build_response(&[Record { ttl: 0, ..ptr }]);
        resolver.handle_packet(&goodbye, src, "PHONE", 2);
        assert!(resolver.departed.is_empty());
        resolver.handle_packet(&goodbye, src, "", 3);
        resolver.handle_packet(&goodbye, src, "", 4);
        assert_eq!(resolver.take_departed_peers(), vec![("Phone".into(), ip)]);
        assert!(resolver.take_departed_peers().is_empty());
        assert!(resolver.poll(10_000).1.is_empty());
    }
}
