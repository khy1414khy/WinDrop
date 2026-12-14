//! AirDrop 수신기 L3-L7 유저모드 스택.
//!
//! 계층 구성:
//! - [`net`]: AWDL 데이터 프레임 ↔ smoltcp(IPv6 링크-로컬, TCP/UDP) 어댑터
//! - [`mdns`]: `_airdrop._tcp.local` mDNS 응답기
//! - [`tls`]: rustls(rustls-rustcrypto) TLS 서버 설정, 자체 서명 인증서, iOS 클라이언트 인증서 검증기
//! - [`http`]: HTTP/1.1 + chunked 최소 구현
//! - [`server`]: `/Discover`, `/Ask`, `/Upload` 엔드포인트
//! - [`cpio`]: gzip 해제 후 ODC cpio(`070707`) 스트리밍 추출기 (보안 가드 포함)

pub mod client;
pub mod cpio;
pub mod http;
pub mod mdns;
pub mod net;
pub mod server;
pub mod tls;

pub use client::{PeerInfo, SendProgress, SenderIdentity};
pub use server::{AirDropReceiver, AskDecision, AskInfo, PendingAsk, ReceiverConfig, ReceiverEvent};

/// 크레이트 공통 오류.
#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
    #[error("TLS error: {0}")]
    Tls(#[from] rustls::Error),
    #[error("Certificate error: {0}")]
    Cert(#[from] rcgen::Error),
    #[error("Plist error: {0}")]
    Plist(#[from] plist::Error),
    #[error("HTTP protocol error: {0}")]
    Http(String),
    #[error("Extraction error: {0}")]
    Extract(#[from] cpio::ExtractError),
    #[error("Peer certificate changed; rediscover and retry")]
    PeerIdentityChanged,
    #[error("Transfer cancelled")]
    Cancelled,
}

pub type Result<T> = std::result::Result<T, Error>;
