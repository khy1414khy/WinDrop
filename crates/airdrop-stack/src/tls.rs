//! 포트 8770 TLS 서버 설정 (rustls + rustls-rustcrypto, 순수 Rust 암호 백엔드).
//!
//! iOS AirDrop 송신자는 Apple 기기 인증서(공개 CA 체인 아님)를 클라이언트 인증서로
//! 제시하므로, 체인 검증 대신 "인증서 형식 + 핸드셰이크 서명(키 소유 증명)"만 확인하는
//! 전용 [`AppleClientCertVerifier`]를 사용한다. 연락처 전용 모드가 아닌 "모든 사람" 모드
//! (ADR 0002) 기준이므로 신원 확인은 Ask 단계의 사용자 승인으로 대체된다.

use std::sync::{Arc, LazyLock};
use std::time::{SystemTime, UNIX_EPOCH};

use rand_core::RngCore;
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::crypto::{CryptoProvider, WebPkiSupportedAlgorithms};
use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer, ServerName, UnixTime};
use rustls::server::danger::{ClientCertVerified, ClientCertVerifier};
use rustls::server::ParsedCertificate;
use rustls::{ClientConfig, DigitallySignedStruct, DistinguishedName, ServerConfig, SignatureScheme};

/// 서버 인증서 체인과 개인 키.
pub struct ServerIdentity {
    pub cert_chain: Vec<CertificateDer<'static>>,
    pub key: PrivateKeyDer<'static>,
}

impl Clone for ServerIdentity {
    fn clone(&self) -> Self {
        Self { cert_chain: self.cert_chain.clone(), key: self.key.clone_key() }
    }
}

/// `rcgen`이 crypto 백엔드(ring/aws-lc-rs) 없이도 서명할 수 있도록 p256 ECDSA 키를
/// [`rcgen::RemoteKeyPair`]로 감싼다.
struct P256KeyPair {
    signing_key: p256::ecdsa::SigningKey,
    /// SEC1 비압축 공개 키 (`0x04 || X || Y`)
    public_key: Vec<u8>,
}

impl P256KeyPair {
    fn generate() -> crate::Result<Self> {
        use p256::elliptic_curve::zeroize::Zeroizing;

        let mut candidate = Zeroizing::new(p256::FieldBytes::default());
        let signing_key = loop {
            rand_core::OsRng.try_fill_bytes(&mut candidate[..]).map_err(std::io::Error::from)?;
            if let Ok(key) = p256::ecdsa::SigningKey::from_bytes(&candidate) {
                break key;
            }
        };
        let public_key = signing_key.verifying_key().to_encoded_point(false).as_bytes().to_vec();
        Ok(Self { signing_key, public_key })
    }
}

impl rcgen::RemoteKeyPair for P256KeyPair {
    fn public_key(&self) -> &[u8] {
        &self.public_key
    }

    fn sign(&self, msg: &[u8]) -> Result<Vec<u8>, rcgen::Error> {
        use p256::ecdsa::signature::Signer;
        let sig: p256::ecdsa::Signature = self.signing_key.try_sign(msg).map_err(|_| rcgen::Error::RemoteKeyError)?;
        Ok(sig.to_der().as_bytes().to_vec())
    }

    fn algorithm(&self) -> &'static rcgen::SignatureAlgorithm {
        &rcgen::PKCS_ECDSA_P256_SHA256
    }
}

/// `rcgen`으로 자체 서명 인증서(ECDSA P-256)를 생성한다.
pub fn generate_self_signed(hostname: &str) -> crate::Result<ServerIdentity> {
    generate_self_signed_at(hostname, SystemTime::now())
}

fn generate_self_signed_at(hostname: &str, clock: SystemTime) -> crate::Result<ServerIdentity> {
    use p256::pkcs8::EncodePrivateKey;

    let seconds = clock.duration_since(UNIX_EPOCH).map_err(rustls::Error::from)?.as_secs();
    let clock_error = rustls::Error::FailedToGetCurrentTime;
    let issued = time::OffsetDateTime::from_unix_timestamp(seconds.try_into().map_err(|_| clock_error.clone())?)
        .map_err(|_| clock_error.clone())?;
    let names = vec![hostname.to_owned(), format!("{hostname}.local")];
    let mut params = rcgen::CertificateParams::new(names)?;
    // 피어 시계가 최대 5분 늦어도 새 인증서를 사용할 수 있게 한다.
    params.not_before = issued.saturating_sub(time::Duration::minutes(5)).max(time::OffsetDateTime::UNIX_EPOCH);
    params.not_after = issued.checked_add(time::Duration::days(365)).ok_or(clock_error)?;
    let p256_key = P256KeyPair::generate()?;
    let pkcs8 = p256_key
        .signing_key
        .to_pkcs8_der()
        .map_err(|_| rcgen::Error::RemoteKeyError)?
        .as_bytes()
        .to_vec();
    let key_pair = rcgen::KeyPair::from_remote(Box::new(p256_key))?;
    params.distinguished_name.push(rcgen::DnType::CommonName, hostname);
    params.extended_key_usages =
        vec![rcgen::ExtendedKeyUsagePurpose::ServerAuth, rcgen::ExtendedKeyUsagePurpose::ClientAuth];
    // crypto 백엔드가 없으면 rcgen이 일련번호를 자동 생성하지 못하므로 직접 지정 (RFC 5280: 양수, ≤20바이트)
    let mut serial = [0u8; 16];
    rand_core::OsRng.try_fill_bytes(&mut serial).map_err(std::io::Error::from)?;
    serial[0] = (serial[0] & 0x7f) | 0x01;
    params.serial_number = Some(rcgen::SerialNumber::from_slice(&serial));
    let cert = params.self_signed(&key_pair)?;
    Ok(ServerIdentity {
        cert_chain: vec![cert.der().clone()],
        key: PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(pkcs8)),
    })
}

pub fn crypto_provider() -> Arc<CryptoProvider> {
    static PROVIDER: LazyLock<Arc<CryptoProvider>> = LazyLock::new(|| Arc::new(rustls_rustcrypto::provider()));
    Arc::clone(&PROVIDER)
}

/// 순수 Rust `CryptoProvider`(rustls-rustcrypto)의 SHA-256으로 다이제스트를 계산한다.
/// 공급자에 SHA-256 암호 스위트가 없으면 `None`.
pub fn sha256(data: &[u8]) -> Option<[u8; 32]> {
    let provider = crypto_provider();
    let hash = provider.cipher_suites.iter().find_map(|suite| {
        let common = if let rustls::SupportedCipherSuite::Tls13(s) = suite {
            &s.common
        } else if let rustls::SupportedCipherSuite::Tls12(s) = suite {
            &s.common
        } else {
            return None;
        };
        let hash = common.hash_provider;
        (hash.algorithm() == rustls::crypto::hash::HashAlgorithm::SHA256).then_some(hash)
    })?;
    hash.hash(data).as_ref().try_into().ok()
}

/// TLS 피어(클라이언트 또는 서버)의 end-entity 인증서(DER) SHA-256 지문.
/// 핸드셰이크 전이거나 피어가 인증서를 제시하지 않았으면 `None`.
pub fn peer_cert_sha256<D: rustls::SideData>(conn: &rustls::ConnectionCommon<D>) -> Option<[u8; 32]> {
    if conn.is_handshaking() {
        return None;
    }
    sha256(conn.peer_certificates()?.first()?)
}

/// iOS 클라이언트 인증서를 수용하는 검증기.
#[derive(Debug)]
pub struct AppleClientCertVerifier {
    algorithms: WebPkiSupportedAlgorithms,
    mandatory: bool,
}

impl AppleClientCertVerifier {
    /// `mandatory = false`이면 인증서를 보내지 않는 클라이언트도 허용한다.
    pub fn new(provider: &CryptoProvider, mandatory: bool) -> Self {
        Self { algorithms: provider.signature_verification_algorithms, mandatory }
    }
}

impl ClientCertVerifier for AppleClientCertVerifier {
    fn offer_client_auth(&self) -> bool {
        true
    }

    fn client_auth_mandatory(&self) -> bool {
        self.mandatory
    }

    fn root_hint_subjects(&self) -> &[DistinguishedName] {
        &[]
    }

    fn verify_client_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _now: UnixTime,
    ) -> Result<ClientCertVerified, rustls::Error> {
        ParsedCertificate::try_from(end_entity)?;
        Ok(ClientCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls12_signature(message, cert, dss, &self.algorithms)
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls13_signature(message, cert, dss, &self.algorithms)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.algorithms.supported_schemes()
    }
}

/// AirDrop TLS 서버 설정 (TLS 1.2/1.3, 클라이언트 인증서 요청).
pub fn server_config(identity: &ServerIdentity) -> crate::Result<Arc<ServerConfig>> {
    let provider = crypto_provider();
    let verifier = Arc::new(AppleClientCertVerifier::new(&provider, false));
    let mut config = ServerConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()?
        .with_client_cert_verifier(verifier)
        .with_single_cert(identity.cert_chain.clone(), identity.key.clone_key())?;
    config.alpn_protocols = vec![b"http/1.1".to_vec()];
    Ok(Arc::new(config))
}

pub fn acceptor(identity: &ServerIdentity) -> crate::Result<tokio_rustls::TlsAcceptor> {
    Ok(tokio_rustls::TlsAcceptor::from(server_config(identity)?))
}

/// iOS AirDrop 서버 인증서(Apple 기기 인증서)를 수용하는 클라이언트 검증기.
#[derive(Debug)]
pub struct AppleServerCertVerifier {
    algorithms: WebPkiSupportedAlgorithms,
}

impl AppleServerCertVerifier {
    pub fn new(provider: &CryptoProvider) -> Self {
        Self { algorithms: provider.signature_verification_algorithms }
    }
}

impl ServerCertVerifier for AppleServerCertVerifier {
    fn verify_server_cert(
        &self,
        end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _server_name: &ServerName<'_>,
        _ocsp_response: &[u8],
        _now: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        ParsedCertificate::try_from(end_entity)?;
        Ok(ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls12_signature(message, cert, dss, &self.algorithms)
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        rustls::crypto::verify_tls13_signature(message, cert, dss, &self.algorithms)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.algorithms.supported_schemes()
    }
}

/// AirDrop TLS 클라이언트 설정 (TLS 1.2/1.3, 자체 서명 클라이언트 인증서 제시 + Apple 서버 인증서 수용).
pub fn client_config(identity: &ServerIdentity) -> crate::Result<Arc<ClientConfig>> {
    let provider = crypto_provider();
    let verifier = Arc::new(AppleServerCertVerifier::new(&provider));
    let mut config = ClientConfig::builder_with_provider(provider)
        .with_safe_default_protocol_versions()?
        .dangerous()
        .with_custom_certificate_verifier(verifier)
        .with_client_auth_cert(identity.cert_chain.clone(), identity.key.clone_key())?;
    config.alpn_protocols = vec![b"http/1.1".to_vec()];
    Ok(Arc::new(config))
}

pub fn connector(identity: &ServerIdentity) -> crate::Result<tokio_rustls::TlsConnector> {
    Ok(tokio_rustls::TlsConnector::from(client_config(identity)?))
}

/// IPv6 주소에 대해 TLS 클라이언트 핸드셰이크를 수행한다.
pub async fn connect_ip<S>(
    connector: &tokio_rustls::TlsConnector,
    ip: std::net::Ipv6Addr,
    stream: S,
) -> std::io::Result<tokio_rustls::client::TlsStream<S>>
where
    S: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin,
{
    connector.connect(ServerName::IpAddress(ip.into()), stream).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn malformed_leaf_is_rejected_by_both_verifiers() {
        let provider = crypto_provider();
        let client = AppleClientCertVerifier::new(&provider, false);
        let server = AppleServerCertVerifier::new(&provider);
        let name = ServerName::try_from("pc.local").unwrap();
        let id = generate_self_signed("pc").unwrap();
        let mut trailing = id.cert_chain[0].as_ref().to_vec();
        trailing.push(0);
        for bytes in [&[][..], &[0x30; 32], &trailing] {
            let der = CertificateDer::from(bytes);
            assert!(client.verify_client_cert(&der, &[], UnixTime::now()).is_err());
            assert!(server.verify_server_cert(&der, &[], &name, &[], UnixTime::now()).is_err());
        }
    }

    #[test]
    fn generated_certificate_has_bounded_validity_and_a_fresh_identity() {
        let issued = Duration::from_secs(1_800_000_000);
        let clock = UNIX_EPOCH + issued;
        let id = generate_self_signed_at("pc", clock).unwrap();
        let second = generate_self_signed_at("pc", clock).unwrap();
        let leaf = ParsedCertificate::try_from(&id.cert_chain[0]).unwrap();
        let second_leaf = ParsedCertificate::try_from(&second.cert_chain[0]).unwrap();
        assert_ne!(leaf.subject_public_key_info(), second_leaf.subject_public_key_info());
        let mut roots = rustls::RootCertStore::empty();
        roots.add(id.cert_chain[0].clone()).unwrap();
        let skew = Duration::from_secs(300);
        let life = Duration::from_secs(365 * 86400);
        let tick = Duration::from_secs(1);
        for (time, valid) in [
            (issued - skew - tick, false), (issued - skew, true), (issued + life, true), (issued + life + tick, false),
        ] {
            let result = rustls::client::verify_server_cert_signed_by_trust_anchor(
                &leaf, &roots, &[], UnixTime::since_unix_epoch(time), crypto_provider().signature_verification_algorithms.all,
            );
            assert_eq!(result.is_ok(), valid, "{time:?}: {result:?}");
        }
        // 9999년의 마지막 초에 발급하면 만료일을 표현할 수 없다.
        for invalid in [UNIX_EPOCH - tick, UNIX_EPOCH + Duration::from_secs(253_402_300_799)] {
            assert!(matches!(generate_self_signed_at("pc", invalid), Err(crate::Error::Tls(rustls::Error::FailedToGetCurrentTime))));
        }
    }

    fn hex(bytes: &[u8]) -> String {
        bytes.iter().map(|b| format!("{b:02x}")).collect()
    }

    /// NIST FIPS 180-4 SHA-256 테스트 벡터 (`"abc"`, 빈 입력).
    #[test]
    fn sha256_matches_nist_vectors() {
        assert_eq!(
            hex(&sha256(b"abc").unwrap()),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        assert_eq!(
            hex(&sha256(b"").unwrap()),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
    }
}
