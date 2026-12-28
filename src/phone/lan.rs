// SPDX-License-Identifier: GPL-3.0-or-later
//! Pinned TLS 1.3 for Android on the LAN. The phone's IP is a route, not
//! its identity. No system CAs, hostname fallback or cleartext fallback.
use crate::{manager::digest, transport::Identity};
use anyhow::{Result, ensure};
use rustls::{
    CertificateError, ClientConfig, ClientConnection, DigitallySignedStruct, Error,
    ProtocolVersion, RootCertStore, SignatureScheme, StreamOwned,
    client::{
        ResolvesClientCert, Resumption,
        danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier},
        verify_server_cert_signed_by_trust_anchor,
    },
    crypto::{WebPkiSupportedAlgorithms, ring, verify_tls13_signature},
    pki_types::{CertificateDer, ServerName, UnixTime},
    server::ParsedCertificate,
    sign::CertifiedKey,
};
use std::{
    io::{self, ErrorKind, Read, Write},
    net::{Ipv4Addr, SocketAddr, TcpStream},
    path::Path,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

const PORT: u16 = 42811;
const READ_POLL: Duration = Duration::from_millis(4);
const WRITE_TIMEOUT: Duration = Duration::from_millis(80);
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(4);

#[derive(Debug)]
struct PhonePin {
    fingerprint: String,
    algorithms: WebPkiSupportedAlgorithms,
}

impl PhonePin {
    fn new(fingerprint: &str, algorithms: WebPkiSupportedAlgorithms) -> Result<Self> {
        ensure!(
            matches!(fingerprint.len(), 32 | 64)
                && fingerprint.bytes().all(|b| b.is_ascii_hexdigit()),
            "phone_invalid_fingerprint"
        );
        Ok(Self {
            fingerprint: fingerprint.to_ascii_lowercase(),
            algorithms,
        })
    }
}

impl ServerCertVerifier for PhonePin {
    fn verify_server_cert(
        &self,
        leaf: &CertificateDer<'_>,
        intermediates: &[CertificateDer<'_>],
        _name: &ServerName<'_>,
        _ocsp: &[u8],
        now: UnixTime,
    ) -> Result<ServerCertVerified, Error> {
        if !intermediates.is_empty() || !digest(leaf.as_ref()).starts_with(&self.fingerprint) {
            return Err(Error::InvalidCertificate(
                CertificateError::ApplicationVerificationFailure,
            ));
        }
        // AndroidKeyStore issues a self-signed leaf without the Wi-Fi IP in
        // its SAN. Match the pinned DER first, then check validity, purpose
        // and the chain with that one certificate as the only trust anchor.
        let mut roots = RootCertStore::empty();
        roots.add(leaf.clone())?;
        verify_server_cert_signed_by_trust_anchor(
            &ParsedCertificate::try_from(leaf)?,
            &roots,
            &[],
            now,
            self.algorithms.all,
        )?;
        Ok(ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        _: &[u8],
        _: &CertificateDer<'_>,
        _: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, Error> {
        Err(Error::General("phone_requires_tls13".into()))
    }

    fn verify_tls13_signature(
        &self,
        msg: &[u8],
        leaf: &CertificateDer<'_>,
        signature: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, Error> {
        if signature.scheme != SignatureScheme::ECDSA_NISTP256_SHA256 {
            return Err(Error::InvalidCertificate(CertificateError::BadSignature));
        }
        verify_tls13_signature(msg, leaf, signature, &self.algorithms)
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        vec![SignatureScheme::ECDSA_NISTP256_SHA256]
    }
}

// A server that never requests a client certificate can otherwise complete
// a TLS handshake even when the client has configured an identity.
#[derive(Debug)]
struct ClientAuth {
    key: Arc<CertifiedKey>,
    requested: AtomicBool,
}

impl ResolvesClientCert for ClientAuth {
    fn resolve(&self, _: &[&[u8]], schemes: &[SignatureScheme]) -> Option<Arc<CertifiedKey>> {
        self.key.key.choose_scheme(schemes)?;
        self.requested.store(true, Ordering::Relaxed);
        Some(self.key.clone())
    }

    fn has_certs(&self) -> bool {
        true
    }
}

// A single complete_io() can perform many socket reads. Sharing an absolute
// deadline across those reads also bounds a slow, fragmented handshake.
struct Socket {
    stream: TcpStream,
    deadline: Instant,
}

impl Socket {
    fn remaining(&self) -> io::Result<Duration> {
        let left = self.deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Err(ErrorKind::TimedOut.into());
        }
        Ok(left)
    }
}

impl Read for Socket {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.stream.set_read_timeout(Some(self.remaining()?))?;
        self.stream.read(buf)
    }
}

impl Write for Socket {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.stream.set_write_timeout(Some(self.remaining()?))?;
        self.stream.write(buf)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.stream.flush()
    }
}

pub(super) struct Lan(StreamOwned<ClientConnection, Socket>);

impl Lan {
    pub(super) fn open(addr: Ipv4Addr, fingerprint: &str, cert: &Path, key: &Path) -> Result<Self> {
        ensure!(addr.is_private(), "phone_private_lan_required");
        let local = Identity::load(cert, key)?;
        let address = SocketAddr::from((addr, PORT));
        Self::connect(address, fingerprint, local, HANDSHAKE_TIMEOUT)
    }

    fn connect(
        address: SocketAddr,
        fingerprint: &str,
        local: Identity,
        timeout: Duration,
    ) -> Result<Self> {
        let provider = Arc::new(ring::default_provider());
        let pin = PhonePin::new(fingerprint, provider.signature_verification_algorithms)?;
        let (certificate, key) = local.into_parts();
        let auth = Arc::new(ClientAuth {
            key: Arc::new(CertifiedKey::from_der(vec![certificate], key, &provider)?),
            requested: AtomicBool::new(false),
        });
        let mut config = ClientConfig::builder_with_provider(provider)
            .with_protocol_versions(&[&rustls::version::TLS13])?
            .dangerous()
            .with_custom_certificate_verifier(Arc::new(pin))
            .with_client_cert_resolver(auth.clone());
        config.resumption = Resumption::disabled();
        let mut conn =
            ClientConnection::new(Arc::new(config), ServerName::IpAddress(address.ip().into()))?;
        let deadline = Instant::now() + timeout;
        let stream = TcpStream::connect_timeout(&address, timeout.min(Duration::from_secs(1)))?;
        stream.set_nodelay(true)?;
        let mut socket = Socket { stream, deadline };
        if let Err(error) = conn.complete_io(&mut socket) {
            if matches!(
                error
                    .get_ref()
                    .and_then(|cause| cause.downcast_ref::<Error>()),
                Some(Error::InvalidCertificate(
                    CertificateError::ApplicationVerificationFailure
                ))
            ) {
                anyhow::bail!("phone_identity_changed");
            }
            return Err(error.into());
        }
        ensure!(
            !conn.is_handshaking()
                && conn.protocol_version() == Some(ProtocolVersion::TLSv1_3)
                && auth.requested.load(Ordering::Relaxed),
            "phone_mutual_tls_required"
        );
        Ok(Self(StreamOwned::new(conn, socket)))
    }

    pub(super) fn read(&mut self, buf: &mut [u8]) -> Result<usize> {
        ensure!(!buf.is_empty(), "phone_empty_buffer");
        self.0.sock.deadline = Instant::now() + READ_POLL;
        match self.0.read(buf) {
            Ok(0) => anyhow::bail!("phone_disconnected"),
            Err(e) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) => Ok(0),
            other => Ok(other?),
        }
    }

    pub(super) fn write(&mut self, data: &[u8]) -> Result<()> {
        self.0.sock.deadline = Instant::now() + WRITE_TIMEOUT;
        self.0.write_all(data)?;
        self.0.flush()?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rustls::{
        ServerConfig, ServerConnection, pki_types::PrivatePkcs8KeyDer, server::WebPkiClientVerifier,
    };
    use std::{net::TcpListener, thread};

    // The phone certificate intentionally has no DNS name or IP SAN.
    fn identity() -> Identity {
        let key = rcgen::KeyPair::generate().unwrap();
        let cert = rcgen::CertificateParams::default()
            .self_signed(&key)
            .unwrap();
        Identity::from_der(
            cert.der().clone(),
            PrivatePkcs8KeyDer::from(key.serialize_der()).into(),
        )
    }

    fn server(
        phone: Identity,
        trusted_pc: Option<&Identity>,
    ) -> (SocketAddr, thread::JoinHandle<Result<()>>) {
        let provider = Arc::new(ring::default_provider());
        let config = ServerConfig::builder_with_provider(provider.clone())
            .with_protocol_versions(&[&rustls::version::TLS13])
            .unwrap();
        let builder = if let Some(pc) = trusted_pc {
            let mut roots = RootCertStore::empty();
            roots.add(pc.certificate.clone()).unwrap();
            let verifier = WebPkiClientVerifier::builder_with_provider(Arc::new(roots), provider)
                .build()
                .unwrap();
            config.with_client_cert_verifier(verifier)
        } else {
            config.with_no_client_auth()
        };
        let (cert, key) = phone.into_parts();
        let config = builder.with_single_cert(vec![cert], key).unwrap();
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let addr = listener.local_addr().unwrap();
        let task = thread::spawn(move || {
            let (mut socket, _) = listener.accept()?;
            socket.set_read_timeout(Some(Duration::from_secs(2)))?;
            socket.set_write_timeout(Some(Duration::from_secs(2)))?;
            let mut conn = ServerConnection::new(Arc::new(config))?;
            conn.complete_io(&mut socket)?;
            let mut tls = StreamOwned::new(conn, socket);
            let mut message = [0; 4];
            tls.read_exact(&mut message)?;
            ensure!(&message == b"ping");
            tls.write_all(b"pong")?;
            tls.conn.send_close_notify();
            tls.flush()?;
            Ok(())
        });
        (addr, task)
    }

    #[test]
    fn both_pin_lengths_allow_authenticated_bidirectional_io() -> Result<()> {
        for len in [32, 64] {
            let (phone, pc) = (identity(), identity());
            let fingerprint = digest(&phone.certificate)[..len].to_ascii_uppercase();
            let (addr, task) = server(phone, Some(&pc));
            let mut lan = Lan::connect(addr, &fingerprint, pc, HANDSHAKE_TIMEOUT)?;
            let mut buf = [0; 2];
            let start = Instant::now();
            assert_eq!(lan.read(&mut buf)?, 0);
            assert!(start.elapsed() < Duration::from_secs(1));
            lan.write(b"ping")?;
            let mut received = Vec::new();
            let deadline = Instant::now() + Duration::from_secs(2);
            while let Ok(n) = lan.read(&mut buf) {
                assert!(Instant::now() < deadline, "closed peer was not detected");
                received.extend_from_slice(&buf[..n]);
            }
            assert_eq!(received, b"pong");
            task.join().unwrap()?;
        }
        Ok(())
    }

    #[test]
    fn rejects_changed_pin_and_server_without_client_authentication() {
        for mutual in [true, false] {
            let (phone, pc) = (identity(), identity());
            let mut pin = digest(&phone.certificate);
            if mutual {
                let changed = if pin.ends_with('0') { "1" } else { "0" };
                pin.replace_range(63.., changed);
            }
            let (addr, task) = server(phone, mutual.then_some(&pc));
            let err = Lan::connect(addr, &pin, pc, HANDSHAKE_TIMEOUT)
                .err()
                .unwrap();
            assert_eq!(
                err.to_string(),
                if mutual {
                    "phone_identity_changed"
                } else {
                    "phone_mutual_tls_required"
                }
            );
            assert!(task.join().unwrap().is_err());
        }
    }

    #[test]
    fn phone_can_reject_the_wrong_computer_before_accepting_input() {
        let phone = identity();
        let pin = digest(&phone.certificate);
        let (addr, task) = server(phone, Some(&identity()));
        // TLS 1.3 clients can finish locally before receiving a server's alert.
        if let Ok(mut lan) = Lan::connect(addr, &pin, identity(), HANDSHAKE_TIMEOUT) {
            let deadline = Instant::now() + Duration::from_secs(2);
            while let Ok(n) = lan.read(&mut [0; 32]) {
                assert_eq!(n, 0);
                assert!(Instant::now() < deadline);
            }
        }
        assert!(task.join().unwrap().is_err());
    }

    #[test]
    fn invalid_pins_and_non_private_addresses_fail_locally() {
        for pin in [
            "",
            &"0".repeat(31),
            &"0".repeat(33),
            &"z".repeat(32),
            &"a".repeat(65),
        ] {
            assert!(
                PhonePin::new(
                    pin,
                    ring::default_provider().signature_verification_algorithms
                )
                .is_err()
            );
        }
        for ip in [
            Ipv4Addr::UNSPECIFIED,
            Ipv4Addr::LOCALHOST,
            Ipv4Addr::BROADCAST,
            Ipv4Addr::new(192, 0, 2, 1),
        ] {
            let err = Lan::open(ip, &"0".repeat(32), Path::new(""), Path::new(""))
                .err()
                .unwrap();
            assert_eq!(err.to_string(), "phone_private_lan_required");
        }
    }

    #[test]
    fn even_a_pinned_leaf_must_be_valid_and_used_without_an_extra_chain() -> Result<()> {
        let leaf = identity().certificate;
        let pin = PhonePin::new(
            &digest(&leaf),
            ring::default_provider().signature_verification_algorithms,
        )?;
        let route = ServerName::IpAddress(Ipv4Addr::new(192, 168, 1, 10).into());
        let before_validity = UnixTime::since_unix_epoch(Duration::ZERO);
        assert!(
            pin.verify_server_cert(&leaf, &[], &route, &[], before_validity)
                .is_err()
        );
        assert!(
            pin.verify_server_cert(
                &leaf,
                &[identity().certificate],
                &route,
                &[],
                UnixTime::now()
            )
            .is_err()
        );
        Ok(())
    }

    #[test]
    fn handshake_timeout_is_bounded() {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let start = Instant::now();
        let err = Lan::connect(
            listener.local_addr().unwrap(),
            &"0".repeat(32),
            identity(),
            Duration::from_millis(80),
        )
        .err()
        .unwrap();
        assert!(matches!(
            err.downcast_ref::<io::Error>().map(io::Error::kind),
            Some(ErrorKind::TimedOut | ErrorKind::WouldBlock)
        ));
        assert!(start.elapsed() < Duration::from_secs(2));
    }
}
