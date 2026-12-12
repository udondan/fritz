//! HTTPS with a fresh self-signed certificate, like the devices use.

use std::io;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex, PoisonError};

use rustls::ServerConfig;
use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer};
use tokio::net::{TcpListener, TcpStream};
use tokio_rustls::TlsAcceptor;
use tokio_rustls::server::TlsStream;
use tr064::Fingerprint;

/// The certificate the simulator serves. A device can get a new one, like
/// after a firmware update: new connections then see it.
#[derive(Clone)]
pub(crate) struct Certificate(Arc<Mutex<(TlsAcceptor, Fingerprint)>>);

impl std::fmt::Debug for Certificate {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_tuple("Certificate")
            .field(&self.fingerprint())
            .finish()
    }
}

impl Certificate {
    /// A new self-signed certificate.
    pub(crate) fn new() -> Self {
        Self(Arc::new(Mutex::new(generate())))
    }

    /// Replaces the certificate with a new one.
    pub(crate) fn renew(&self) {
        *self.0.lock().unwrap_or_else(PoisonError::into_inner) = generate();
    }

    /// The fingerprint of the certificate served now.
    pub(crate) fn fingerprint(&self) -> Fingerprint {
        self.0.lock().unwrap_or_else(PoisonError::into_inner).1
    }

    fn acceptor(&self) -> TlsAcceptor {
        self.0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .0
            .clone()
    }
}

/// A new self-signed certificate, ready to accept connections with.
fn generate() -> (TlsAcceptor, Fingerprint) {
    let certified = rcgen::generate_simple_self_signed(["fritz-sim".to_owned()])
        .expect("a key pair can be generated");
    let der: CertificateDer<'static> = certified.cert.der().clone();
    let fingerprint = Fingerprint::of(&der);
    let key = PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(
        certified.signing_key.serialize_der(),
    ));
    let config = ServerConfig::builder_with_provider(Arc::new(
        rustls::crypto::aws_lc_rs::default_provider(),
    ))
    .with_safe_default_protocol_versions()
    .expect("aws-lc-rs supports the default protocol versions")
    .with_no_client_auth()
    .with_single_cert(vec![der], key)
    .expect("the generated certificate is valid");
    (TlsAcceptor::from(Arc::new(config)), fingerprint)
}

/// A listener that completes the TLS handshake of each connection. Failed
/// handshakes, like those of clients that reject the certificate, are
/// skipped.
pub(crate) struct TlsListener {
    tcp: TcpListener,
    certificate: Certificate,
}

impl TlsListener {
    /// Serves `certificate` on `tcp`.
    pub(crate) fn new(tcp: TcpListener, certificate: Certificate) -> Self {
        Self { tcp, certificate }
    }
}

impl axum::serve::Listener for TlsListener {
    type Io = TlsStream<TcpStream>;
    type Addr = SocketAddr;

    async fn accept(&mut self) -> (Self::Io, Self::Addr) {
        loop {
            let (tcp, addr) = axum::serve::Listener::accept(&mut self.tcp).await;
            if let Ok(tls) = self.certificate.acceptor().accept(tcp).await {
                return (tls, addr);
            }
        }
    }

    fn local_addr(&self) -> io::Result<Self::Addr> {
        self.tcp.local_addr()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn reports_the_local_address() {
        let tcp = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = tcp.local_addr().unwrap();
        let listener = TlsListener::new(tcp, Certificate::new());
        let local = axum::serve::Listener::local_addr(&listener).unwrap();
        assert_eq!(local, address);
    }

    #[test]
    fn renews_the_certificate() {
        let certificate = Certificate::new();
        let old = certificate.fingerprint();
        certificate.renew();
        assert_ne!(certificate.fingerprint(), old);
        assert!(format!("{certificate:?}").starts_with("Certificate("));
    }
}
