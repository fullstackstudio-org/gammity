//! A one-off connection test of a push output: "can this output reach its destination?"
//! without running the output (`POST /api/v1/outputs/test`).
//!
//! - RTMP(S) push: TCP connect, TLS (for `rtmps://`) and the RTMP handshake. The stream key is
//!   never sent and nothing is published: a test must not take over a live broadcast.
//! - SRT caller: the real SRT handshake with the configured passphrase and stream id, closed
//!   at once.
//! - HTTP push: one `HEAD` request without credentials, for the connection, the TLS
//!   certificate and the server's reaction. No data is uploaded.
//!
//! The answers never contain the stream key, the passphrase or any other secret.

use std::net::IpAddr;
use std::time::{Duration, Instant};

use gammity_config::model::{Output, RtmpOutputMode, SrtMode};
use gammity_rtmp::RtmpUrl;
use gammity_rtmp::handshake::{ClientHandshake, HandshakeStatus};
use gammity_srt::{SrtEndpoint, SrtOptions};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;

/// What a connection test found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConnectTest {
    /// The destination can be reached and answers.
    pub ok: bool,
    /// One sentence.
    pub summary: String,
    /// Facts: `(label, value)`.
    pub details: Vec<(String, String)>,
    /// How long it took.
    pub elapsed: Duration,
}

impl ConnectTest {
    fn new(ok: bool, summary: impl Into<String>, started: Instant) -> Self {
        Self {
            ok,
            summary: summary.into(),
            details: Vec::new(),
            elapsed: started.elapsed(),
        }
    }

    fn with(mut self, label: &str, value: impl Into<String>) -> Self {
        self.details.push((label.to_owned(), value.into()));
        self
    }
}

/// Longest any step of a test may take.
const STEP: Duration = Duration::from_secs(10);

/// Tests `output`; `None` when it is not a push output (UDP, HLS, an SRT listener, ... have
/// nothing to connect to).
pub async fn test_connect(output: &Output) -> Option<ConnectTest> {
    match output {
        Output::Rtmp(o) if o.mode == RtmpOutputMode::Push => Some(rtmp(&o.url).await),
        Output::Srt(o) if o.mode == SrtMode::Caller => Some(srt(o).await),
        Output::HttpPush(o) => Some(http(&o.url).await),
        _ => None,
    }
}

trait Io: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + Send {}
impl<T: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin + Send> Io for T {}

async fn rtmp(url: &str) -> ConnectTest {
    let started = Instant::now();
    let url = match RtmpUrl::parse(url) {
        Ok(u) => u,
        Err(e) => {
            return ConnectTest::new(false, format!("the RTMP url is not valid: {e}"), started);
        }
    };
    let server = format!(
        "{}://{}:{}",
        if url.tls { "rtmps" } else { "rtmp" },
        url.host,
        url.port
    );
    let result = tokio::time::timeout(STEP * 2, async {
        let tcp = TcpStream::connect((url.host.as_str(), url.port))
            .await
            .map_err(|e| format!("cannot connect: {e}"))?;
        let _ = tcp.set_nodelay(true);
        let connected = started.elapsed();
        let mut io: Box<dyn Io> = if url.tls {
            use rustls_platform_verifier::ConfigVerifierExt as _;
            crate::push::install_crypto_provider();
            let config = rustls::ClientConfig::with_platform_verifier()
                .map_err(|e| format!("TLS setup: {e}"))?;
            let name = rustls::pki_types::ServerName::try_from(url.host.clone())
                .map_err(|_| format!("invalid TLS server name {:?}", url.host))?;
            let connector = tokio_rustls::TlsConnector::from(std::sync::Arc::new(config));
            let tls = connector
                .connect(name, tcp)
                .await
                .map_err(|e| format!("TLS handshake failed: {e}"))?;
            Box::new(tls)
        } else {
            Box::new(tcp)
        };
        let mut seed = [0u8; 8];
        let _ = getrandom::fill(&mut seed);
        let mut handshake = ClientHandshake::new(0, u64::from_le_bytes(seed));
        let mut out = Vec::new();
        handshake
            .start(&mut out)
            .map_err(|e| format!("RTMP: {e}"))?;
        io.write_all(&out)
            .await
            .map_err(|e| format!("write failed: {e}"))?;
        let mut buf = vec![0u8; 4096];
        loop {
            let n = io
                .read(&mut buf)
                .await
                .map_err(|e| format!("read failed: {e}"))?;
            if n == 0 {
                return Err("the server closed the connection during the handshake".to_owned());
            }
            let mut reply = Vec::new();
            match handshake
                .push(&buf[..n], &mut reply)
                .map_err(|e| format!("RTMP handshake failed: {e}"))?
            {
                HandshakeStatus::InProgress => {}
                HandshakeStatus::Done { .. } => {
                    if !reply.is_empty() {
                        let _ = io.write_all(&reply).await;
                    }
                    return Ok(connected);
                }
            }
        }
    })
    .await;
    match result {
        Ok(Ok(connected)) => {
            ConnectTest::new(true, "The RTMP server answered the handshake", started)
                .with("Server", server)
                .with("Connect time", format!("{} ms", connected.as_millis()))
                .with("Stream key", "not sent: nothing was published")
        }
        Ok(Err(e)) => ConnectTest::new(false, e, started).with("Server", server),
        Err(_) => ConnectTest::new(false, "no answer in time", started).with("Server", server),
    }
}

async fn srt(o: &gammity_config::model::SrtOutput) -> ConnectTest {
    let started = Instant::now();
    let endpoint = match SrtEndpoint::new(o.mode, o.host.as_deref(), o.port) {
        Ok(e) => e,
        Err(e) => return ConnectTest::new(false, e.to_string(), started),
    };
    let Some(remote) = endpoint.remote() else {
        return ConnectTest::new(false, "an SRT caller needs a host", started);
    };
    let mut opts = match SrtOptions::from_output(o) {
        Ok(o) => o,
        Err(e) => return ConnectTest::new(false, e.to_string(), started),
    };
    opts.local_ip = match &o.interface {
        Some(iface) => match iface.parse::<IpAddr>() {
            Ok(ip) => Some(ip),
            Err(_) => match crate::net::interface_ipv4(iface) {
                Ok(ip) => Some(IpAddr::V4(ip)),
                Err(e) => return ConnectTest::new(false, e.to_string(), started),
            },
        },
        None => None,
    };
    match gammity_srt::connect(&remote, &opts).await {
        Ok(connection) => {
            let t = ConnectTest::new(true, "The SRT handshake succeeded", started)
                .with("Server", remote)
                .with(
                    "Handshake time",
                    format!("{} ms", started.elapsed().as_millis()),
                )
                .with(
                    "Encrypted",
                    if opts.passphrase.is_some() {
                        "yes"
                    } else {
                        "no"
                    },
                );
            connection.close().await;
            t
        }
        Err(e) => ConnectTest::new(false, e.to_string(), started).with("Server", remote),
    }
}

async fn http(url: &str) -> ConnectTest {
    let started = Instant::now();
    let parsed = match reqwest::Url::parse(url) {
        Ok(u) if matches!(u.scheme(), "http" | "https") => u,
        _ => return ConnectTest::new(false, "the url is not an http(s) address", started),
    };
    let shown = {
        let mut u = parsed.clone();
        let _ = u.set_username("");
        let _ = u.set_password(None);
        u.set_query(None);
        u.set_fragment(None);
        u.to_string()
    };
    crate::push::install_crypto_provider();
    let client = match reqwest::Client::builder()
        .user_agent(concat!("gammity/", env!("CARGO_PKG_VERSION")))
        .connect_timeout(STEP)
        .timeout(STEP * 2)
        .redirect(reqwest::redirect::Policy::none())
        .build()
    {
        Ok(c) => c,
        Err(e) => {
            return ConnectTest::new(
                false,
                format!("cannot build the HTTP client: {}", e.without_url()),
                started,
            );
        }
    };
    // The query may hold a key: it is sent (the server may need it to answer) but not shown.
    match client.head(parsed).send().await {
        Ok(response) => {
            let status = response.status();
            // Whatever the status: the server is there. A refusal of the credentials is
            // expected, none were sent.
            let note = if status.is_success() || status.is_redirection() {
                "The server answered".to_owned()
            } else if status.as_u16() == 401 || status.as_u16() == 403 {
                format!(
                    "The server is reachable and wants credentials (HTTP {status}); none were sent"
                )
            } else if status.as_u16() == 405 {
                "The server is reachable (HEAD is not allowed, the upload uses another method)"
                    .to_owned()
            } else {
                format!("The server answered HTTP {status}")
            };
            ConnectTest::new(true, note, started)
                .with("Address", shown)
                .with("HTTP status", status.as_u16().to_string())
                .with("Credentials", "not sent: nothing was uploaded")
        }
        Err(e) => {
            let e = e.without_url();
            let why = if e.is_timeout() {
                "timed out".to_owned()
            } else if e.is_connect() {
                format!("cannot connect: {e}")
            } else {
                e.to_string()
            };
            ConnectTest::new(false, why, started).with("Address", shown)
        }
    }
}
