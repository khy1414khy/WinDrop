//! rustls-rustcrypto 기반 TLS 서버 메모리 내 핸드셰이크 테스트 (TLS 1.2 / 1.3, 클라이언트 인증서).

mod common;

use std::sync::Arc;

use airdrop_stack::tls;
use airdrop_stack::{AirDropReceiver, AskDecision};
use common::*;
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::crypto::CryptoProvider;
use rustls::pki_types::{CertificateDer, ServerName, UnixTime};
use rustls::{ClientConfig, DigitallySignedStruct, SignatureScheme};

/// 자체 서명 서버 인증서를 신뢰하되, 핸드셰이크 서명은 실제로 검증하는 클라이언트 검증기.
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

fn client_config(version: &'static rustls::SupportedProtocolVersion, client_cert: bool) -> Arc<ClientConfig> {
    let provider = tls::crypto_provider();
    let builder = ClientConfig::builder_with_provider(provider.clone())
        .with_protocol_versions(&[version])
        .unwrap()
        .dangerous()
        .with_custom_certificate_verifier(Arc::new(TrustSelfSigned(provider)));
    let config = if client_cert {
        // iOS 송신자처럼 자체 서명(공개 CA 아님) 클라이언트 인증서를 제시
        let id = tls::generate_self_signed("iPhone").unwrap();
        builder.with_client_auth_cert(id.cert_chain, id.key).unwrap()
    } else {
        builder.with_no_client_auth()
    };
    Arc::new(config)
}

async fn discover_over_tls(version: &'static rustls::SupportedProtocolVersion, client_cert: bool) {
    let dir = tempfile::tempdir().unwrap();
    let (receiver, ask_rx, _events) = AirDropReceiver::new(config(dir.path()));
    let _ui = spawn_ui(ask_rx, AskDecision::Accept);
    let identity = tls::generate_self_signed("ag-pc").unwrap();
    let acceptor = tls::acceptor(&identity).unwrap();

    let (client_io, server_io) = tokio::io::duplex(1 << 20);
    let server = {
        let receiver = receiver.clone();
        tokio::spawn(async move { receiver.serve_tls(&acceptor, server_io).await })
    };

    let connector = tokio_rustls::TlsConnector::from(client_config(version, client_cert));
    let mut tls = connector.connect(ServerName::try_from("ag-pc.local").unwrap(), client_io).await.unwrap();
    assert_eq!(tls.get_ref().1.protocol_version(), Some(version.version));
    let presented = tls.get_ref().1.peer_certificates().unwrap();
    assert_eq!(presented[0].as_ref(), identity.cert_chain[0].as_ref());

    let (status, body) = roundtrip(&mut tls, &request("POST", "/Discover", &plist_bytes(Default::default()))).await;
    assert_eq!(status, 200);
    assert_eq!(plist_dict(&body).get("ReceiverComputerName").and_then(plist::Value::as_string), Some("AG-PC"));

    let (status, _) = roundtrip(&mut tls, &request("POST", "/Ask", &ask_body("a.jpg"))).await;
    assert_eq!(status, 200);

    drop(tls);
    server.await.unwrap().ok();
}

#[test]
fn provider_is_pure_rust_rustcrypto() {
    let provider = tls::crypto_provider();
    assert!(!provider.cipher_suites.is_empty());
    assert!(!provider.kx_groups.is_empty());
    assert!(provider.signature_verification_algorithms.supported_schemes().contains(&SignatureScheme::ECDSA_NISTP256_SHA256));
}

#[test]
fn self_signed_cert_is_loadable() {
    let id = tls::generate_self_signed("ag-pc").unwrap();
    assert_eq!(id.cert_chain.len(), 1);
    assert_eq!(id.cert_chain[0][0], 0x30, "DER SEQUENCE");
    let key = tls::crypto_provider().key_provider.load_private_key(id.key.clone_key()).unwrap();
    assert_eq!(key.algorithm(), rustls::SignatureAlgorithm::ECDSA);
    tls::server_config(&id).unwrap();
}

#[tokio::test]
async fn tls13_handshake_and_discover() {
    discover_over_tls(&rustls::version::TLS13, false).await;
}

#[tokio::test]
async fn tls12_handshake_and_discover() {
    discover_over_tls(&rustls::version::TLS12, false).await;
}

#[tokio::test]
async fn tls13_with_apple_style_client_cert() {
    discover_over_tls(&rustls::version::TLS13, true).await;
}

#[tokio::test]
async fn tls12_with_apple_style_client_cert() {
    discover_over_tls(&rustls::version::TLS12, true).await;
}

/// TCP는 열렸지만 ClientHello를 보내지 않는 연결은 핸드셰이크 타임아웃으로 정리된다.
#[tokio::test]
async fn stalled_tls_handshake_times_out() {
    let dir = tempfile::tempdir().unwrap();
    let mut cfg = config(dir.path());
    cfg.tls_handshake_timeout = std::time::Duration::from_millis(100);
    let (receiver, _ask_rx, _events) = AirDropReceiver::new(cfg);
    let acceptor = tls::acceptor(&tls::generate_self_signed("ag-pc").unwrap()).unwrap();
    let (_client_io, server_io) = tokio::io::duplex(1 << 16);
    let result = tokio::time::timeout(std::time::Duration::from_secs(5), receiver.serve_tls(&acceptor, server_io))
        .await
        .expect("핸드셰이크 타임아웃이 적용되지 않음");
    assert!(result.is_err());
}
