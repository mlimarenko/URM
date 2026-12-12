//! Test-only HTTPS receiver: a generated CA, a local TLS listener that answers
//! for `glitchtip.piping.space`, and the HTTP request it received.
//!
//! Compiled out of every non-test build. The fixture exists so a TLS client is
//! exercised by a real handshake — certificate chain, hostname and SNI — never
//! by a mocked transport: the test CA and the DNS answer live only here, and
//! nothing is sent to the live `GlitchTip` installation.

use std::{
    io,
    net::{Ipv4Addr, SocketAddr},
    thread,
    time::Duration,
};

use rcgen::{
    BasicConstraints, CertificateParams, DistinguishedName, DnType, ExtendedKeyUsagePurpose, IsCa,
    Issuer, KeyPair, KeyUsagePurpose,
};
use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer};
use tokio::{
    io::{AsyncReadExt as _, AsyncWriteExt as _},
    net::{TcpListener, TcpStream},
    sync::{mpsc, oneshot},
    time::timeout,
};
use tokio_rustls::TlsAcceptor;

type BoxError = Box<dyn std::error::Error + Send + Sync>;

/// The hostname the fixture certificate is issued for. It is the product's one
/// public allowlisted host, so the DSN validation and the certificate agree.
pub(crate) const FIXTURE_HOST: &str = "glitchtip.piping.space";

const REQUEST_TIMEOUT: Duration = Duration::from_secs(5);
const SHUTDOWN_TIMEOUT: Duration = Duration::from_millis(250);

/// One HTTP request the fixture received, after the TLS handshake.
#[derive(Debug)]
pub(crate) struct Captured {
    pub(crate) request_line: String,
    pub(crate) headers: Vec<(String, String)>,
    pub(crate) body: Vec<u8>,
}

impl Captured {
    pub(crate) fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(key, _)| key.eq_ignore_ascii_case(name))
            .map(|(_, value)| value.as_str())
    }
}

pub(crate) struct HttpsFixture {
    pub(crate) addr: SocketAddr,
    pub(crate) ca: CertificateDer<'static>,
    requests: mpsc::UnboundedReceiver<Captured>,
    rejections: mpsc::UnboundedReceiver<()>,
    shutdown: Option<oneshot::Sender<()>>,
}

impl HttpsFixture {
    /// Binds a loopback listener and starts the TLS receiver on its own thread,
    /// so both async and blocking clients can be pointed at it.
    pub(crate) fn start() -> Self {
        Self::start_for(FIXTURE_HOST)
    }

    /// The same receiver with the leaf certificate issued for `host`. A test
    /// that passes another name proves hostname verification, not just trust.
    pub(crate) fn start_for(host: &str) -> Self {
        let listener = std::net::TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
            .expect("the fixture binds a loopback port");
        listener.set_nonblocking(true).expect("the fixture listener is nonblocking");
        let addr = listener.local_addr().expect("the fixture listener has an address");
        let (ca, cert, key) = certificate(host);
        let config = tokio_rustls::rustls::ServerConfig::builder()
            .with_no_client_auth()
            .with_single_cert(vec![cert], key)
            .expect("the fixture serves a valid chain");
        let acceptor = TlsAcceptor::from(std::sync::Arc::new(config));
        let (sender, requests) = mpsc::unbounded_channel();
        let (rejected, rejections) = mpsc::unbounded_channel();
        let (shutdown, stopped) = oneshot::channel();

        thread::Builder::new()
            .name("tls-fixture".to_owned())
            .spawn(move || {
                let runtime = tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                    .expect("the fixture runtime builds");
                runtime.block_on(serve(listener, acceptor, sender, rejected, stopped));
            })
            .expect("the fixture thread starts");

        Self { addr, ca, requests, rejections, shutdown: Some(shutdown) }
    }

    /// The next request the fixture received. Panics when none arrives inside
    /// [`REQUEST_TIMEOUT`], so a silent failure cannot pass as success.
    pub(crate) async fn next_request(&mut self) -> Captured {
        timeout(REQUEST_TIMEOUT, self.requests.recv())
            .await
            .expect("a request arrives at the fixture")
            .expect("the fixture is still running")
    }

    /// `true` when no request arrived within [`SHUTDOWN_TIMEOUT`] — used to
    /// prove a rejected connection never reaches the receiver.
    pub(crate) async fn no_request(&mut self) -> bool {
        timeout(SHUTDOWN_TIMEOUT, self.requests.recv()).await.is_err()
    }

    /// Waits for a connection whose TLS handshake the server refused: the
    /// client reached the fixture and verification rejected it. Deterministic,
    /// unlike waiting for silence.
    pub(crate) async fn next_rejected_handshake(&mut self) {
        timeout(REQUEST_TIMEOUT, self.rejections.recv())
            .await
            .expect("a handshake is rejected")
            .expect("the fixture is still running");
    }

    /// The request already queued, without waiting — checked after a rejected
    /// handshake so a refused connection cannot hide a delivered envelope.
    pub(crate) fn queued_request(&mut self) -> Option<Captured> {
        self.requests.try_recv().ok()
    }
}

impl Drop for HttpsFixture {
    fn drop(&mut self) {
        if let Some(shutdown) = self.shutdown.take() {
            let _ = shutdown.send(());
        }
    }
}

async fn serve(
    listener: std::net::TcpListener,
    acceptor: TlsAcceptor,
    requests: mpsc::UnboundedSender<Captured>,
    rejected: mpsc::UnboundedSender<()>,
    mut stopped: oneshot::Receiver<()>,
) {
    let listener = TcpListener::from_std(listener).expect("the fixture listener joins the runtime");
    loop {
        tokio::select! {
            _ = &mut stopped => break,
            accepted = listener.accept() => {
                let Ok((stream, _)) = accepted else { continue };
                let acceptor = acceptor.clone();
                let requests = requests.clone();
                let rejected = rejected.clone();
                tokio::spawn(async move {
                    let Ok(mut tls) = acceptor.accept(stream).await else {
                        let _ = rejected.send(());
                        return;
                    };
                    if let Ok(captured) = read_request(&mut tls).await {
                        let _ = requests.send(captured);
                    }
                    let _ = tls
                        .write_all(b"HTTP/1.1 200 OK\r\ncontent-length: 0\r\n\r\n")
                        .await;
                    let _ = tls.shutdown().await;
                });
            }
        }
    }
}

/// Reads one HTTP/1.1 request: the head and exactly `Content-Length` body bytes.
async fn read_request(
    stream: &mut tokio_rustls::server::TlsStream<TcpStream>,
) -> io::Result<Captured> {
    let mut buffer = Vec::new();
    let mut chunk = [0u8; 1024];
    loop {
        let read = stream.read(&mut chunk).await?;
        if read == 0 {
            break;
        }
        buffer.extend_from_slice(&chunk[..read]);
        if let Some(head) = head_end(&buffer) {
            let head_text = String::from_utf8_lossy(&buffer[..head]);
            let length = content_length(&head_text);
            if buffer.len() >= head + 4 + length {
                break;
            }
        }
    }
    let head = head_end(&buffer).ok_or_else(|| io::Error::from(io::ErrorKind::InvalidData))?;
    let head_text = String::from_utf8_lossy(&buffer[..head]).into_owned();
    let mut lines = head_text.split("\r\n");
    let request_line = lines.next().unwrap_or_default().to_owned();
    let headers = lines
        .filter(|line| !line.is_empty())
        .filter_map(|line| line.split_once(':'))
        .map(|(key, value)| (key.trim().to_owned(), value.trim().to_owned()))
        .collect();
    let body =
        buffer.get(head + 4..head + 4 + content_length(&head_text)).unwrap_or_default().to_vec();
    Ok(Captured { request_line, headers, body })
}

fn head_end(buffer: &[u8]) -> Option<usize> {
    buffer.windows(4).position(|window| window == b"\r\n\r\n")
}

fn content_length(head: &str) -> usize {
    head.split("\r\n")
        .filter_map(|line| line.split_once(':'))
        .find(|(key, _)| key.trim().eq_ignore_ascii_case("content-length"))
        .and_then(|(_, value)| value.trim().parse().ok())
        .unwrap_or(0)
}

/// A test CA and a leaf certificate for `host`, generated in memory: no key
/// material is stored in the repository, and nothing outlives the test. The
/// leaf also carries `127.0.0.1`, so a blocking client can dial the loopback
/// address by IP without pretending to be another host.
fn certificate(
    host: &str,
) -> (CertificateDer<'static>, CertificateDer<'static>, PrivateKeyDer<'static>) {
    let ca_key = KeyPair::generate().expect("the fixture CA key generates");
    let mut ca_params =
        CertificateParams::new(Vec::new()).expect("the fixture CA parameters build");
    ca_params.distinguished_name = distinguished_name("URM test CA");
    ca_params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
    ca_params.key_usages = vec![
        KeyUsagePurpose::KeyCertSign,
        KeyUsagePurpose::CrlSign,
        KeyUsagePurpose::DigitalSignature,
    ];
    let ca_cert = ca_params.self_signed(&ca_key).expect("the fixture CA signs itself");

    let leaf_key = KeyPair::generate().expect("the fixture leaf key generates");
    let mut leaf_params =
        CertificateParams::new(vec![host.to_owned(), Ipv4Addr::LOCALHOST.to_string()])
            .expect("the fixture leaf parameters build");
    leaf_params.distinguished_name = distinguished_name(host);
    leaf_params.extended_key_usages = vec![ExtendedKeyUsagePurpose::ServerAuth];
    let leaf = leaf_params
        .signed_by(&leaf_key, &Issuer::new(ca_params, ca_key))
        .expect("the fixture CA signs the leaf");

    let key = PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(leaf_key.serialize_der()));
    (ca_cert.der().clone(), leaf.der().clone(), key)
}

fn distinguished_name(common_name: &str) -> DistinguishedName {
    let mut name = DistinguishedName::new();
    name.push(DnType::CommonName, common_name);
    name
}

/// Resolves exactly [`FIXTURE_HOST`] to the fixture listener, so the DSN keeps
/// its production hostname and no query reaches the network.
#[derive(Clone, Copy)]
pub(crate) struct FixtureResolver {
    pub(crate) addr: SocketAddr,
}

impl reqwest::dns::Resolve for FixtureResolver {
    fn resolve(&self, name: reqwest::dns::Name) -> reqwest::dns::Resolving {
        let mapped = (name.as_str() == FIXTURE_HOST).then_some(self.addr);
        Box::pin(async move {
            let addr = mapped.ok_or_else(|| -> BoxError {
                "the fixture resolves only its own host".to_owned().into()
            })?;
            let addresses: reqwest::dns::Addrs = Box::new([addr].into_iter());
            Ok(addresses)
        })
    }
}
