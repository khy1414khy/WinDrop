//! 종단 간 시뮬레이션: `SimPhy` 쌍 위에서 실제 [`Pipeline`](AWDL 엔진 + airdrop-stack)을
//! 가상 iPhone(마스터 PSF 송신 + awdl-core 캡슐화 + smoltcp + rustls 클라이언트)이
//! `mDNS → Discover → Ask(수락) → Upload(gzip+cpio)` 순서로 구동하고,
//! 받은 파일이 임시 `SaveDir`에 기록되는지 확인한다.

use std::io::{self, Read, Write};
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use windrop::pipeline::{AskMode, Pipeline, PipelineConfig, PipelineEvent, TxGating};
use airdrop_stack::cpio::CpioWriter;
use airdrop_stack::mdns::{self, RData};
use airdrop_stack::net::{AIRDROP_PORT, AwdlDevice, MDNS_GROUP, MDNS_PORT, MacAddr, eui64_link_local};
use airdrop_stack::{AskDecision, ReceiverEvent, tls};
use awdl_core::{
    AWDL_BSSID, ActionFrame, ActionKind, ActionTx, AwSchedule, ChannelSequence, DataFrame,
    ElectionParamsV2, SimPhy, SyncParams, Tlv, encapsulate_ethernet,
};
use plist::{Dictionary, Value};
use radio_phy::{PhyError, RadioCapabilities, RadioPhy, RxFrame, TxRate};
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::crypto::CryptoProvider;
use rustls::pki_types::{CertificateDer, ServerName, UnixTime};
use rustls::{ClientConfig, ClientConnection, DigitallySignedStruct, SignatureScheme};
use smoltcp::iface::{Config, Interface, SocketHandle, SocketSet};
use smoltcp::socket::{tcp, udp};
use smoltcp::wire::{HardwareAddress, IpAddress, IpCidr, IpEndpoint, TcpOption, TcpPacket};
use win_ui::SaveDir;

const RECEIVER_MAC: MacAddr = [0x02, 0x11, 0x22, 0x33, 0x44, 0x55];
const PHONE_MAC: MacAddr = [0x06, 0xaa, 0xbb, 0xcc, 0xdd, 0xee];
const COMPUTER_NAME: &str = "AG Test PC";
const PHASE_TIMEOUT: Duration = Duration::from_secs(60);
const ADDBA_TOKEN: u8 = 0x5a;

fn plenty(_: &Path) -> io::Result<u64> {
    Ok(u64::MAX / 2)
}

/// 자체 서명 서버 인증서를 신뢰하되 핸드셰이크 서명은 실제로 검증한다.
#[derive(Debug)]
struct TrustSelfSigned(Arc<CryptoProvider>);

impl ServerCertVerifier for TrustSelfSigned {
    fn verify_server_cert(
        &self,
        _end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _server_name: &ServerName<'_>,
        _ocsp: &[u8],
        _now: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        Ok(ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls12_signature(message, cert, dss, &self.0.signature_verification_algorithms)
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls13_signature(message, cert, dss, &self.0.signature_verification_algorithms)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.0.signature_verification_algorithms.supported_schemes()
    }
}

/// iOS 송신자처럼 자체 서명 클라이언트 인증서를 제시하는 TLS 클라이언트.
fn tls_client() -> ClientConnection {
    let provider = tls::crypto_provider();
    let id = tls::generate_self_signed("iPhone").unwrap();
    let config = ClientConfig::builder_with_provider(provider.clone())
        .with_safe_default_protocol_versions()
        .unwrap()
        .dangerous()
        .with_custom_certificate_verifier(Arc::new(TrustSelfSigned(provider)))
        .with_client_auth_cert(id.cert_chain, id.key)
        .unwrap();
    ClientConnection::new(Arc::new(config), ServerName::try_from("ag-test-pc.local").unwrap()).unwrap()
}

/// smoltcp TCP 소켓을 rustls `read_tls`/`write_tls`용 비차단 I/O로 노출한다.
struct SocketIo<'a, 'b>(&'a mut tcp::Socket<'b>);

impl Read for SocketIo<'_, '_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if !self.0.may_recv() && self.0.recv_queue() == 0 {
            return Ok(0);
        }
        match self.0.recv_slice(buf) {
            Ok(0) => Err(io::ErrorKind::WouldBlock.into()),
            Ok(n) => Ok(n),
            Err(e) => Err(io::Error::other(format!("{e:?}"))),
        }
    }
}

impl Write for SocketIo<'_, '_> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        match self.0.send_slice(buf) {
            Ok(0) => Err(io::ErrorKind::WouldBlock.into()),
            Ok(n) => Ok(n),
            Err(e) => Err(io::Error::other(format!("{e:?}"))),
        }
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// 가상 iPhone: AWDL 마스터로 PSF를 내보내고, 자체 smoltcp 스택으로 수신기에 접속한다.
struct Phone {
    phy: SimPhy,
    channel: u8,
    window_scale: Option<u8>,
    max_window: usize,
    pure_acks: usize,
    data_segments: usize,
    browse_queries: usize,
    epoch: Instant,
    dev: AwdlDevice,
    iface: Interface,
    sockets: SocketSet<'static>,
    udp: SocketHandle,
    tcp: Option<SocketHandle>,
    tls: Option<ClientConnection>,
    mac_seq: u16,
    awdl_seq: u16,
    aw_sequence: u16,
    last_psf: Option<Instant>,
    mif_hostname: Option<String>,
    addba_declined: bool,
    mdns_ptr: Option<String>,
}

impl Phone {
    fn new(phy: SimPhy) -> Self {
        let epoch = Instant::now();
        let mut dev = AwdlDevice::new(PHONE_MAC);
        let mut iface = Interface::new(Config::new(HardwareAddress::Ip), &mut dev, smoltcp::time::Instant::ZERO);
        iface.update_ip_addrs(|a| a.push(IpCidr::new(IpAddress::Ipv6(eui64_link_local(PHONE_MAC)), 64)).unwrap());
        iface.join_multicast_group(IpAddress::Ipv6(MDNS_GROUP)).unwrap();
        let mut sockets = SocketSet::new(Vec::new());
        let mut u = udp::Socket::new(
            udp::PacketBuffer::new(vec![udp::PacketMetadata::EMPTY; 8], vec![0; 8192]),
            udp::PacketBuffer::new(vec![udp::PacketMetadata::EMPTY; 8], vec![0; 8192]),
        );
        u.bind(MDNS_PORT).unwrap();
        let udp = sockets.add(u);
        Self {
            phy,
            channel: 6,
            window_scale: None,
            max_window: 0,
            pure_acks: 0,
            data_segments: 0,
            browse_queries: 0,
            epoch,
            dev,
            iface,
            sockets,
            udp,
            tcp: None,
            tls: None,
            mac_seq: 0,
            awdl_seq: 0,
            aw_sequence: 0,
            last_psf: None,
            mif_hostname: None,
            addba_declined: false,
            mdns_ptr: None,
        }
    }

    fn now(&self) -> smoltcp::time::Instant {
        smoltcp::time::Instant::from_micros(self.epoch.elapsed().as_micros() as i64)
    }

    fn next_seq(&mut self) -> u16 {
        self.mac_seq = (self.mac_seq + 1) & 0x0fff;
        self.mac_seq
    }

    /// 50ms마다 마스터 PSF(SyncParams + ElectionParamsV2)를 브로드캐스트한다.
    fn send_psf(&mut self) {
        if self.last_psf.is_some_and(|t| t.elapsed() < Duration::from_millis(50)) {
            return;
        }
        self.last_psf = Some(Instant::now());
        self.aw_sequence = self.aw_sequence.wrapping_add(4);
        let election = ElectionParamsV2 {
            distance_to_master: 0,
            self_metric: 600,
            ..ElectionParamsV2::always_slave(PHONE_MAC, 600, 42)
        };
        let psf = ActionFrame {
            kind: ActionKind::Psf,
            destination: [0xff; 6],
            source: PHONE_MAC,
            compatibility_version: 0x10,
            tx: ActionTx { mac_sequence: self.next_seq(), phy_tx_us: 0, target_tx_us: 0 },
            tlvs: vec![
                Tlv::SyncParams(SyncParams::for_channel_with_timing(PHONE_MAC, self.aw_sequence, 4, awdl_core::AW_PERIOD_TU, 4, self.channel)),
                Tlv::ElectionParamsV2(election),
            ],
        };
        self.phy.tx(&psf.encode().unwrap(), TxRate::Ofdm6M).unwrap();
    }

    fn send_addba_request(&mut self) {
        let mut frame = vec![0xd0, 0, 0, 0];
        frame.extend(RECEIVER_MAC);
        frame.extend(PHONE_MAC);
        frame.extend(AWDL_BSSID);
        frame.extend((self.next_seq() << 4).to_le_bytes());
        // Block Ack / ADDBA Request, TID 5, immediate policy, 64 buffers
        frame.extend([3, 0, ADDBA_TOKEN]);
        frame.extend(((64u16 << 6) | (5 << 2) | 0x02).to_le_bytes());
        frame.extend(0u16.to_le_bytes());
        frame.extend(0u16.to_le_bytes());
        self.phy.tx(&frame, TxRate::Ofdm6M).unwrap();
    }

    fn handle_rx(&mut self, frame: &[u8]) {
        if let Ok(action) = ActionFrame::parse(frame) {
            assert_eq!(action.source, RECEIVER_MAC);
            if action.kind == ActionKind::Mif {
                for tlv in &action.tlvs {
                    match tlv {
                        Tlv::Arpa(arpa) => self.mif_hostname = Some(arpa.hostname().to_owned()),
                        // 수신기는 항상-슬레이브로 우리를 마스터로 따라야 한다
                        Tlv::ElectionParamsV2(e) => assert_eq!(e.master, PHONE_MAC),
                        Tlv::SyncParams(s) => assert_eq!(s.master, PHONE_MAC),
                        _ => {}
                    }
                }
            }
            return;
        }
        if frame.first() == Some(&0xd0) && frame.get(24..27) == Some(&[3, 1, ADDBA_TOKEN]) {
            assert_eq!(&frame[4..10], &PHONE_MAC);
            assert_eq!(u16::from_le_bytes([frame[27], frame[28]]), 37, "REQUEST_DECLINED");
            self.addba_declined = true;
            return;
        }
        let data = DataFrame::parse(frame).expect("수신기는 AWDL 데이터 프레임만 보내야 한다");
        assert_eq!(data.source, RECEIVER_MAC);
        if data.ipv6[6] == 6 {
            let tcp = TcpPacket::new_checked(&data.ipv6[40..]).unwrap();
            if tcp.src_port() == AIRDROP_PORT && tcp.syn() {
                let mut options = tcp.options();
                while !options.is_empty() {
                    let (rest, option) = TcpOption::parse(options).unwrap();
                    if let TcpOption::WindowScale(scale) = option {
                        self.window_scale = Some(scale);
                    }
                    options = rest;
                }
            } else if tcp.src_port() == AIRDROP_PORT && tcp.ack() && tcp.payload().is_empty() {
                self.pure_acks += 1;
                let window = usize::from(tcp.window_len()) << self.window_scale.unwrap_or(0);
                self.max_window = self.max_window.max(window);
            }
        }
        self.dev.push_rx_frame(&data.to_ethernet());
    }

    /// PHY ↔ smoltcp ↔ TLS를 한 번 구동한다.
    fn step(&mut self) {
        self.send_psf();
        while let Some(rx) = self.phy.rx().unwrap() {
            self.handle_rx(&rx.payload);
        }
        let now = self.now();
        self.iface.poll(now, &mut self.dev, &mut self.sockets);
        self.pump_tls();
        self.iface.poll(now, &mut self.dev, &mut self.sockets);
        while let Some(eth) = self.dev.pop_tx_frame() {
            if eth[20] == 6 {
                let tcp = TcpPacket::new_checked(&eth[54..]).unwrap();
                if tcp.dst_port() == AIRDROP_PORT && !tcp.payload().is_empty() {
                    self.data_segments += 1;
                }
            }
            let seq = self.next_seq();
            self.awdl_seq = self.awdl_seq.wrapping_add(1);
            let frame = encapsulate_ethernet(&eth, seq, self.awdl_seq).unwrap();
            self.phy.tx(&frame, TxRate::Ofdm24M).unwrap();
        }
        self.poll_mdns();
    }

    fn pump_tls(&mut self) {
        let (Some(handle), Some(conn)) = (self.tcp, self.tls.as_mut()) else { return };
        let socket = self.sockets.get_mut::<tcp::Socket>(handle);
        if !socket.is_active() {
            return;
        }
        while conn.wants_write() && socket.can_send() {
            match conn.write_tls(&mut SocketIo(socket)) {
                Ok(_) => {}
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => break,
                Err(e) => panic!("TLS 쓰기 실패: {e}"),
            }
        }
        while socket.can_recv() {
            match conn.read_tls(&mut SocketIo(socket)) {
                Ok(0) => break,
                Ok(_) => {
                    conn.process_new_packets().expect("TLS 처리 실패");
                }
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => break,
                Err(e) => panic!("TLS 읽기 실패: {e}"),
            }
        }
    }

    fn query_mdns(&mut self) {
        let q = mdns::build_query(0, &[(mdns::SERVICE, mdns::TYPE_PTR, false)]);
        self.sockets
            .get_mut::<udp::Socket>(self.udp)
            .send_slice(&q, IpEndpoint::new(IpAddress::Ipv6(MDNS_GROUP), MDNS_PORT))
            .unwrap();
    }

    fn poll_mdns(&mut self) {
        let socket = self.sockets.get_mut::<udp::Socket>(self.udp);
        while let Ok((data, _)) = socket.recv() {
            let Some(msg) = mdns::parse_message(data) else { continue };
            if !msg.is_response() {
                self.browse_queries += 1;
                continue;
            }
            for record in &msg.records {
                if let RData::Ptr(target) = &record.data
                    && record.name.trim_end_matches('.') == mdns::SERVICE
                {
                    self.mdns_ptr = Some(target.clone());
                }
            }
        }
    }

    fn connect(&mut self) {
        let mut s = tcp::Socket::new(tcp::SocketBuffer::new(vec![0; 64 * 1024]), tcp::SocketBuffer::new(vec![0; 64 * 1024]));
        s.set_nagle_enabled(false);
        let remote = IpEndpoint::new(IpAddress::Ipv6(eui64_link_local(RECEIVER_MAC)), AIRDROP_PORT);
        s.connect(self.iface.context(), remote, 49152).unwrap();
        self.tcp = Some(self.sockets.add(s));
        self.tls = Some(tls_client());
    }

    fn tls(&mut self) -> &mut ClientConnection {
        self.tls.as_mut().expect("TLS 미연결")
    }
}

struct Harness {
    phone: Phone,
    pipeline: Pipeline,
    events: Vec<PipelineEvent>,
}

impl Harness {
    /// 조건이 참이 될 때까지 가상 iPhone을 구동한다.
    fn run_until<T>(&mut self, what: &str, mut done: impl FnMut(&mut Phone, &[PipelineEvent]) -> Option<T>) -> T {
        let deadline = Instant::now() + PHASE_TIMEOUT;
        loop {
            self.phone.step();
            while let Ok(ev) = self.pipeline.events().try_recv() {
                if let PipelineEvent::EngineStopped(err) = &ev {
                    panic!("엔진이 예기치 않게 정지: {err:?}");
                }
                self.events.push(ev);
            }
            if let Some(v) = done(&mut self.phone, &self.events) {
                return v;
            }
            assert!(Instant::now() < deadline, "시간 초과: {what} (이벤트: {:?})", self.events);
            std::thread::sleep(Duration::from_millis(1));
        }
    }

    /// TLS 위로 HTTP 요청 하나를 보내고 `(status, body)` 응답을 기다린다.
    fn http(&mut self, request: &[u8]) -> (u16, Vec<u8>) {
        self.http_paced(request, None)
    }

    fn http_paced(&mut self, request: &[u8], pace: Option<Duration>) -> (u16, Vec<u8>) {
        let mut next_write = Instant::now();
        // rustls 평문 버퍼(기본 64KB)가 비는 만큼 나눠 쓴다
        let mut pending = request;
        let mut buf = Vec::new();
        self.run_until("HTTP 응답", |phone, _| {
            while !pending.is_empty() && Instant::now() >= next_write {
                let batch = if pace.is_some() { pending.len().min(16 * 1024) } else { pending.len() };
                match phone.tls().writer().write(&pending[..batch]) {
                    Ok(0) => break,
                    Ok(n) => {
                        pending = &pending[n..];
                        if let Some(interval) = pace {
                            next_write = Instant::now() + interval;
                        }
                    }
                    Err(e) => panic!("TLS 평문 쓰기 실패: {e}"),
                }
            }
            let mut tmp = [0u8; 4096];
            loop {
                match phone.tls().reader().read(&mut tmp) {
                    Ok(0) => return Some(parse_response(&buf).unwrap_or_else(|| {
                        panic!("응답 전 TLS 종료: {:?}", String::from_utf8_lossy(&buf))
                    })),
                    Ok(n) => buf.extend_from_slice(&tmp[..n]),
                    Err(e) if e.kind() == io::ErrorKind::WouldBlock => break,
                    Err(e) => panic!("TLS 평문 읽기 실패: {e}"),
                }
            }
            parse_response(&buf)
        })
    }
}

fn plist_bytes(d: Dictionary) -> Vec<u8> {
    let mut out = Vec::new();
    plist::to_writer_binary(&mut out, &Value::Dictionary(d)).unwrap();
    out
}

fn plist_dict(body: &[u8]) -> Dictionary {
    plist::from_bytes::<Value>(body).unwrap().into_dictionary().unwrap()
}

fn request(path: &str, body: &[u8]) -> Vec<u8> {
    let mut r = format!(
        "POST {path} HTTP/1.1\r\nHost: ag-test-pc.local:8770\r\nContent-Type: application/octet-stream\r\nContent-Length: {}\r\n\r\n",
        body.len()
    )
    .into_bytes();
    r.extend_from_slice(body);
    r
}

/// iOS `/Upload` 형식: `Transfer-Encoding: chunked` + `application/x-cpio`.
fn chunked_upload(body: &[u8], chunk: usize) -> Vec<u8> {
    let mut r = b"POST /Upload HTTP/1.1\r\nHost: ag-test-pc.local:8770\r\nContent-Type: application/x-cpio\r\nTransfer-Encoding: chunked\r\n\r\n".to_vec();
    for c in body.chunks(chunk) {
        r.extend_from_slice(format!("{:x}\r\n", c.len()).as_bytes());
        r.extend_from_slice(c);
        r.extend_from_slice(b"\r\n");
    }
    r.extend_from_slice(b"0\r\n\r\n");
    r
}

fn parse_response(buf: &[u8]) -> Option<(u16, Vec<u8>)> {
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

fn gzip(data: &[u8]) -> Vec<u8> {
    let mut enc = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
    enc.write_all(data).unwrap();
    enc.finish().unwrap()
}

/// 압축이 잘 안 되는 의사 난수 바이트 (여러 TCP 세그먼트/AWDL 프레임으로 나뉘도록).
fn photo_bytes(len: usize) -> Vec<u8> {
    let mut x = 0x2545_f491_4f6c_dd1d_u64;
    (0..len)
        .map(|_| {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            x as u8
        })
        .collect()
}

#[test]
fn phy_tx_waits_for_peer_channel_six() {
    let tmp = tempfile::tempdir().unwrap();
    let save_dir = SaveDir::new(tmp.path().join("AirDrop")).unwrap();
    let (receiver_phy, phone_phy) = SimPhy::pair();
    let mut phone = Phone::new(phone_phy);
    let sync = SyncParams::channel_6(PHONE_MAC, 15, 4);
    let mut off_channel = ChannelSequence::channel_6();
    off_channel.slots.fill([44, 0x73]);
    let mut action = ActionFrame {
        kind: ActionKind::Psf,
        destination: [0xff; 6],
        source: PHONE_MAC,
        compatibility_version: 0x10,
        tx: ActionTx { mac_sequence: 0, phy_tx_us: 0, target_tx_us: 0 },
        tlvs: vec![
            Tlv::SyncParams(sync.clone()),
            Tlv::ElectionParamsV2(ElectionParamsV2::always_slave(PHONE_MAC, 600, 42)),
            Tlv::ChannelSequence(off_channel),
        ],
    };
    phone.phy.tx(&action.encode().unwrap(), TxRate::Ofdm6M).unwrap();
    action.tlvs.pop();
    let mut no_sequence = sync.clone();
    no_sequence.channel_sequence = None;
    action.tlvs[0] = Tlv::SyncParams(no_sequence);
    phone.phy.tx(&action.encode().unwrap(), TxRate::Ofdm6M).unwrap();
    phone.send_addba_request();

    let config = PipelineConfig::new(RECEIVER_MAC, COMPUTER_NAME, save_dir);
    let pipeline = Pipeline::start(Box::new(receiver_phy), config).unwrap();
    let deadline = Instant::now() + Duration::from_secs(2);
    loop {
        let event = pipeline.events().recv_timeout(deadline.saturating_duration_since(Instant::now())).unwrap();
        if matches!(event, PipelineEvent::MasterSynced(PHONE_MAC)) {
            break;
        }
    }
    std::thread::sleep(Duration::from_millis(30));
    assert!(phone.phy.rx().unwrap().is_none());

    action.tlvs[0] = Tlv::SyncParams(sync.clone());
    phone.phy.tx(&action.encode().unwrap(), TxRate::Ofdm6M).unwrap();
    // 앞서 보낸 세 프레임이 SimPhy의 TSF 0~2를 사용했다.
    let schedule = AwSchedule::from_sync(3, &sync).unwrap();
    let deadline = Instant::now() + Duration::from_secs(2);
    let (mut action_seen, mut data_seen) = (false, false);
    while !(action_seen && data_seen) {
        assert!(Instant::now() < deadline, "채널 6에서 액션 또는 데이터 송신이 없었습니다");
        if let Some(frame) = phone.phy.rx().unwrap() {
            if let Ok(action) = ActionFrame::parse(&frame.payload) {
                let Tlv::SyncParams(tx_sync) = &action.tlvs[0] else { panic!("송신 동기화 정보 누락") };
                let tx_tsf = u64::from(action.tx.phy_tx_us);
                assert_eq!(action.tx.phy_tx_us, action.tx.target_tx_us);
                assert_eq!(tx_sync.aw_sequence, schedule.aw_sequence_at(tx_tsf));
                assert_eq!(Some(tx_sync.tx_down_counter_tu), schedule.tx_down_counter_tu(tx_tsf));
                action_seen = true;
            }
            data_seen |= DataFrame::parse(&frame.payload).is_ok();
        } else {
            std::thread::sleep(Duration::from_millis(1));
        }
    }
    assert_eq!(pipeline.stop().unwrap().addba_declined, 0);
}

fn ask_request(files: &[(&str, &str)]) -> Vec<u8> {
    let files = files.iter().copied().map(|(name, ty)| {
        let mut file = Dictionary::new();
        file.insert("FileName".into(), Value::String(name.into()));
        file.insert("FileType".into(), Value::String(ty.into()));
        file.insert("FileIsDirectory".into(), Value::Boolean(false));
        Value::Dictionary(file)
    }).collect();
    let mut ask = Dictionary::new();
    ask.insert("SenderComputerName".into(), Value::String("iPhone".into()));
    ask.insert("SenderModelName".into(), Value::String("iPhone15,2".into()));
    ask.insert("SenderID".into(), Value::String("abcdef123456".into()));
    ask.insert("BundleID".into(), Value::String("com.apple.mobileslideshow".into()));
    ask.insert("Files".into(), Value::Array(files));
    request("/Ask", &plist_bytes(ask))
}

#[test]
fn iphone_transfers_two_files_and_rolls_back_an_incomplete_upload() {
    let tmp = tempfile::tempdir().unwrap();
    let save_dir = SaveDir::new(tmp.path().join("AirDrop")).unwrap();
    let (receiver_phy, phone_phy) = SimPhy::pair();

    let mut config = PipelineConfig::new(RECEIVER_MAC, COMPUTER_NAME, save_dir.clone());
    config.ask_mode = AskMode::AutoAccept;
    config.ble_wakeup = false;
    config.tx_gating = TxGating::Always;
    config.action_interval = Duration::from_millis(20);
    config.disk_space = plenty;
    config.limits.disk_reserve_bytes = 0;
    let pipeline = Pipeline::start(Box::new(receiver_phy), config).unwrap();
    assert_eq!(pipeline.link_local(), eui64_link_local(RECEIVER_MAC));

    let mut h = Harness { phone: Phone::new(phone_phy), pipeline, events: Vec::new() };

    // 1) PSF 동기화 → 수신기가 우리를 마스터로 따르고 항상-슬레이브 MIF(ARPA 호스트명 포함)를 송신
    let hostname = h.run_until("마스터 동기화 + MIF", |phone, events| {
        let synced = events.iter().any(|e| matches!(e, PipelineEvent::MasterSynced(m) if *m == PHONE_MAC));
        phone.mif_hostname.clone().filter(|_| synced)
    });
    assert_eq!(hostname, "AG-Test-PC");

    // 2) ADDBA 요청 → REQUEST_DECLINED
    h.phone.send_addba_request();
    h.run_until("ADDBA 거절", |phone, events| {
        let ev = events.iter().any(|e| matches!(e, PipelineEvent::AddbaDeclined { peer, tid: 5 } if *peer == PHONE_MAC));
        (phone.addba_declined && ev).then_some(())
    });

    // 3) mDNS `_airdrop._tcp.local` PTR 조회 (AWDL 데이터 프레임 위 IPv6 멀티캐스트)
    h.phone.query_mdns();
    let ptr = h.run_until("mDNS PTR 응답", |phone, _| phone.mdns_ptr.clone());
    assert!(ptr.starts_with("021122334455."), "PTR 대상: {ptr}");

    // 4) TCP 8770 + TLS(클라이언트 인증서) 핸드셰이크
    h.phone.connect();
    h.run_until("TLS 핸드셰이크", |phone, _| (!phone.tls().is_handshaking()).then_some(()));

    // 5) POST /Discover
    let mut discover = Dictionary::new();
    discover.insert("SenderRecordData".into(), Value::Data(Vec::new()));
    let (status, body) = h.http(&request("/Discover", &plist_bytes(discover)));
    assert_eq!(status, 200);
    let d = plist_dict(&body);
    assert_eq!(d.get("ReceiverComputerName").and_then(Value::as_string), Some(COMPUTER_NAME));

    // 6) POST /Ask → 자동 수락
    let names = ["IMG_0001.JPG", "caption.txt"];
    let ask = ask_request(&[(names[0], "public.jpeg"), (names[1], "public.plain-text")]);
    let (status, body) = h.http(&ask);
    assert_eq!(status, 200);
    assert_eq!(plist_dict(&body).get("ReceiverComputerName").and_then(Value::as_string), Some(COMPUTER_NAME));
    assert!(h.events.iter().any(|e| matches!(
        e,
        PipelineEvent::AskDecided { info, decision: AskDecision::Accept }
            if info.files.iter().map(|file| file.name.as_str()).eq(names)
    )));

    // 7) POST /Upload (gzip + ODC cpio, chunked)
    let photo = photo_bytes(96 * 1024);
    let caption = b"Photo caption\n";
    let archive = gzip(&CpioWriter::new().file(names[0], &photo).file(names[1], caption).finish());
    let (status, _) = h.http(&chunked_upload(&archive, 16 * 1024));
    assert_eq!(status, 200);
    let summary = h.run_until("UploadCompleted", |_, events| {
        events.iter().find_map(|e| match e {
            PipelineEvent::Receiver(ReceiverEvent::UploadCompleted(s, _)) => Some(s.clone()),
            _ => None,
        })
    });
    assert_eq!(summary.total_bytes, (photo.len() + caption.len()) as u64);
    let saved = names.map(|name| save_dir.path().join(name).canonicalize().unwrap());
    assert_eq!(summary.files.len(), saved.len());
    assert!(saved.iter().all(|path| summary.files.contains(path)));
    assert_eq!(std::fs::read_dir(save_dir.path()).unwrap().count(), 2);

    // 두 파일을 승인한 뒤 첫 파일만 전송하면 수신기는 임시 파일을 정리해야 한다.
    assert_eq!(h.http(&ask).0, 200);
    let incomplete = gzip(&CpioWriter::new().file(names[0], b"incomplete retry").finish());
    assert_eq!(h.http(&chunked_upload(&incomplete, 64)).0, 400);
    h.run_until("UploadFailed", |_, events| {
        events.iter().any(|e| matches!(e, PipelineEvent::Receiver(ReceiverEvent::UploadFailed(_)))).then_some(())
    });
    assert_eq!(std::fs::read_dir(save_dir.path()).unwrap().count(), 2);
    assert_eq!(std::fs::read(&saved[0]).unwrap(), photo);
    assert_eq!(std::fs::read(&saved[1]).unwrap(), caption);

    let stats = h.pipeline.stop().unwrap();
    assert!(stats.sync_frames > 0 && stats.action_tx > 0, "{stats:?}");
    assert_eq!(stats.addba_declined, 1, "{stats:?}");
    assert_eq!(stats.connections, 1, "{stats:?}");
    assert!(stats.data_rx > 70 && stats.data_tx > 10, "{stats:?}");
    assert_eq!(stats.tx_errors, 0, "{stats:?}");
}

// SimPhy discards the requested PHY rate. Observe successful submissions at its TX boundary.
struct FiveGhzRadio {
    phy: SimPhy,
    rates: Arc<Mutex<Vec<TxRate>>>,
}

impl RadioPhy for FiveGhzRadio {
    fn capabilities(&self) -> RadioCapabilities {
        RadioCapabilities { supports_5ghz: true, ..Default::default() }
    }

    fn tx(&mut self, frame: &[u8], rate: TxRate) -> Result<(), PhyError> {
        self.phy.tx(frame, rate)?;
        if matches!(rate, TxRate::Ofdm24M | TxRate::Ofdm54M)
            && DataFrame::parse(frame).is_ok_and(|d| d.destination == PHONE_MAC)
        {
            let mut rates = self.rates.lock().unwrap();
            if rates.last() != Some(&rate) {
                rates.push(rate);
            }
        }
        Ok(())
    }

    fn rx(&mut self) -> Result<Option<RxFrame>, PhyError> { self.phy.rx() }
    fn set_channel(&mut self, channel: u8) -> Result<(), PhyError> { self.phy.set_channel(channel) }
    fn set_mac_addr(&mut self, mac: MacAddr) -> Result<(), PhyError> { self.phy.set_mac_addr(mac) }
}

#[test]
fn bulk_upload_coalesces_acks_and_defers_discovery_on_5ghz() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = SaveDir::new(tmp.path().join("AirDrop")).unwrap();
    let mut config = PipelineConfig::new(RECEIVER_MAC, COMPUTER_NAME, dir.clone());
    config.tx_gating = TxGating::Always;
    config.require_mdns_id = true;
    config.ble_advertising = false;
    config.disk_space = plenty;
    let (phy, peer) = SimPhy::pair();
    let rates = Arc::new(Mutex::new(Vec::new()));
    let mut phone = Phone::new(peer);
    phone.channel = 149;
    phone.phy.set_channel(phone.channel).unwrap();
    let pipeline = Pipeline::start(Box::new(FiveGhzRadio { phy, rates: rates.clone() }), config).unwrap();
    let mut h = Harness { phone, pipeline, events: Vec::new() };
    h.run_until("channel 149 MIF", |phone, _| phone.mif_hostname.clone());
    h.phone.query_mdns();
    h.run_until("AirDrop PTR", |phone, _| phone.mdns_ptr.clone());
    h.phone.connect();
    h.run_until("TLS", |phone, _| (!phone.tls().is_handshaking()).then_some(()));
    assert_eq!(h.http(&request("/Discover", &plist_bytes(Dictionary::new()))).0, 200);
    let name = "bulk.bin";
    assert_eq!(h.http(&ask_request(&[(name, "public.data")])).0, 200);
    let file = photo_bytes(3 * 1024 * 1024);
    let upload = chunked_upload(&gzip(&CpioWriter::new().file(name, &file).finish()), 16384);

    let before_browse = h.phone.browse_queries;
    h.pipeline.set_browsing(true);
    // The browser queries both the multicast group and the known AWDL peer.
    h.run_until("initial browse queries", |phone, _| (phone.browse_queries >= before_browse + 2).then_some(()));
    let queries = h.phone.browse_queries;
    let acks = h.phone.pure_acks;
    let segments = h.phone.data_segments;
    h.phone.max_window = 0;
    let start = Instant::now();
    // Pace the upload across the normal 1.5 s browse interval.
    assert_eq!(h.http_paced(&upload, Some(Duration::from_millis(12))).0, 200);
    let elapsed = start.elapsed();
    let segments = h.phone.data_segments - segments;
    let acks = h.phone.pure_acks - acks;
    eprintln!("upload: {} bytes in {elapsed:?}, {segments} data segments, {acks} ACKs, window {}", file.len(), h.phone.max_window);
    assert!(elapsed > Duration::from_millis(1500));
    assert_eq!(h.phone.browse_queries, queries, "periodic discovery during bulk upload");
    assert!(acks > 0 && acks * 2 < segments, "{acks} pure ACKs for {segments} segments");
    let quantum = 1usize << h.phone.window_scale.expect("SYN-ACK window scale");
    assert!((512 * 1024 - quantum..=512 * 1024).contains(&h.phone.max_window));
    assert_eq!(*rates.lock().unwrap(), [TxRate::Ofdm24M, TxRate::Ofdm54M]);
    assert!(std::fs::read(dir.path().join(name)).unwrap() == file, "saved bytes differ");
    h.run_until("browse resumes after bulk", |phone, _| (phone.browse_queries > queries).then_some(()));
    assert_eq!(h.pipeline.stop().unwrap().tx_errors, 0);
}
