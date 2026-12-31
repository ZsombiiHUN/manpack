// SPDX-License-Identifier: MPL-2.0
//! TLS 1.3 (RFC 9846) inside QUIC (RFC 9001), without certificate authorities: servers use a self-signed certificate
//! and clients remember its fingerprint per address, like SSH.
//!
//! Both ends are always Manpack, so there is nothing to negotiate down to: no older version, no session tickets, no
//! early data, and only a key exchange that a future quantum computer cannot undo.

use quinn::crypto::rustls::{QuicClientConfig, QuicServerConfig};
use rustls::client::Resumption;
use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::crypto::aws_lc_rs::{cipher_suite, default_provider, kx_group};
use rustls::crypto::{CryptoProvider, verify_tls13_signature};
use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer, ServerName, UnixTime};
use rustls::server::NoServerSessionStorage;
use rustls::{DigitallySignedStruct, SignatureScheme};
use sha2::{Digest, Sha256};
use std::error::Error;
use std::sync::Arc;
use std::time::Duration;

const ALPN: &[u8] = b"manpack";

pub fn hex(bytes: &[u8]) -> String {
    bytes.iter().fold(String::with_capacity(2 * bytes.len()), |text, b| text + &format!("{b:02x}"))
}

/// None if this is not what [`hex`] makes.
pub fn unhex(text: &str) -> Option<Vec<u8>> {
    let (pairs, rest) = text.as_bytes().as_chunks::<2>();
    // Reading a number would accept a plus sign
    if !rest.is_empty() || !text.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    pairs.iter().map(|pair| u8::from_str_radix(std::str::from_utf8(pair).ok()?, 16).ok()).collect()
}

pub fn fingerprint(certificate: &[u8]) -> String {
    hex(&Sha256::digest(certificate))
}

/// The fingerprint of the server we are connected to.
pub fn peer_fingerprint(connection: &quinn::Connection) -> Option<String> {
    let chain = connection.peer_identity()?.downcast::<Vec<CertificateDer<'static>>>().ok()?;
    Some(fingerprint(chain.first()?))
}

/// A value both ends of this one TLS session share, and nobody in between can reproduce: `tls-exporter`, RFC 9266.
pub fn session_binding(connection: &quinn::Connection) -> Option<[u8; 32]> {
    let mut out = [0; 32];
    connection.export_keying_material(&mut out, b"EXPORTER-Channel-Binding", b"").ok()?;
    Some(out)
}

fn transport() -> Arc<quinn::TransportConfig> {
    let mut transport = quinn::TransportConfig::default();
    transport.keep_alive_interval(Some(Duration::from_secs(3)));
    transport.max_idle_timeout(Some(Duration::from_secs(12).try_into().expect("valid timeout")));
    // Old voice is worthless: keep little of it when the network cannot follow.
    transport.datagram_send_buffer_size(64 * 1024);
    transport.datagram_receive_buffer_size(Some(256 * 1024));
    transport.congestion_controller_factory(Arc::new(crate::congestion::VoiceCongestion));
    // Jittery lines reorder voice by a few packets; that is no loss
    transport.packet_threshold(10);
    transport.max_concurrent_uni_streams(0u32.into());
    transport.max_concurrent_bidi_streams(1u32.into());
    Arc::new(transport)
}

fn provider() -> Arc<CryptoProvider> {
    Arc::new(CryptoProvider {
        // QUIC needs the last one for its first packets (RFC 9001, section 5.2)
        cipher_suites: vec![
            cipher_suite::TLS13_AES_256_GCM_SHA384,
            cipher_suite::TLS13_CHACHA20_POLY1305_SHA256,
            cipher_suite::TLS13_AES_128_GCM_SHA256,
        ],
        kx_groups: vec![kx_group::X25519MLKEM768],
        ..default_provider()
    })
}

/// Creates a certificate: `(certificate DER, private key PKCS#8 DER)`.
pub fn generate_certificate() -> Result<(Vec<u8>, Vec<u8>), Box<dyn Error + Send + Sync>> {
    let made = rcgen::generate_simple_self_signed(vec!["manpack".to_owned()])?;
    Ok((made.cert.der().to_vec(), made.signing_key.serialize_der()))
}

pub fn server_config(cert: Vec<u8>, key: Vec<u8>) -> Result<quinn::ServerConfig, Box<dyn Error + Send + Sync>> {
    let mut tls = rustls::ServerConfig::builder_with_provider(provider())
        .with_protocol_versions(&[&rustls::version::TLS13])?
        .with_no_client_auth()
        .with_single_cert(vec![CertificateDer::from(cert)], PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(key)))?;
    tls.alpn_protocols = vec![ALPN.to_vec()];
    tls.send_tls13_tickets = 0;
    tls.session_storage = Arc::new(NoServerSessionStorage {});
    let mut config = quinn::ServerConfig::with_crypto(Arc::new(QuicServerConfig::try_from(tls)?));
    config.transport_config(transport());
    Ok(config)
}

/// Accepts any certificate; the caller must check [`peer_fingerprint`] before trusting the server.
pub fn client_config() -> Result<quinn::ClientConfig, Box<dyn Error + Send + Sync>> {
    let provider = provider();
    let mut tls = rustls::ClientConfig::builder_with_provider(provider.clone())
        .with_protocol_versions(&[&rustls::version::TLS13])?
        .dangerous()
        .with_custom_certificate_verifier(Arc::new(FingerprintLater(provider)))
        .with_no_client_auth();
    tls.alpn_protocols = vec![ALPN.to_vec()];
    tls.resumption = Resumption::disabled();
    let mut config = quinn::ClientConfig::new(Arc::new(QuicClientConfig::try_from(tls)?));
    config.transport_config(transport());
    Ok(config)
}

#[derive(Debug)]
struct FingerprintLater(Arc<CryptoProvider>);

impl ServerCertVerifier for FingerprintLater {
    fn verify_server_cert(
        &self,
        _: &CertificateDer<'_>,
        _: &[CertificateDer<'_>],
        _: &ServerName<'_>,
        _: &[u8],
        _: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        Ok(ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        _: &[u8],
        _: &CertificateDer<'_>,
        _: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        Err(rustls::Error::General("TLS 1.2 is not in use".into()))
    }

    // The server must still prove that it holds the certificate's key.
    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        verify_tls13_signature(message, cert, dss, &self.0.signature_verification_algorithms)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.0.signature_verification_algorithms.supported_schemes()
    }
}
