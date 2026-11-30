//! Test support: a fake SMTP server on loopback with `STARTTLS` and implicit TLS (a self-signed
//! certificate for `localhost`), `AUTH PLAIN` and `AUTH LOGIN`, refusable recipients and
//! scripted temporary failures. It records every conversation. Nothing here leaves the machine.

use std::net::SocketAddr;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncWrite, AsyncWriteExt, BufReader};
use tokio::net::{TcpListener, TcpStream};
use tokio_rustls::TlsAcceptor;

/// What the fake server does.
#[derive(Debug, Clone)]
pub(super) struct SmtpOptions {
    /// Offer `STARTTLS`.
    pub starttls: bool,
    /// Speak TLS from the first byte.
    pub implicit_tls: bool,
    /// Require this login (offered, and `MAIL` is refused without it).
    pub auth: Option<(String, String)>,
    /// The mechanisms of the `AUTH` line.
    pub mechanisms: String,
    /// Recipients that get a `550`.
    pub reject_rcpt: Vec<String>,
    /// The first this many `DATA` commands end in a `451`.
    pub data_failures: usize,
}

impl Default for SmtpOptions {
    fn default() -> Self {
        Self {
            starttls: false,
            implicit_tls: false,
            auth: None,
            mechanisms: "PLAIN LOGIN".to_owned(),
            reject_rcpt: Vec::new(),
            data_failures: 0,
        }
    }
}

/// One connection, as the server saw it.
#[derive(Debug, Clone, Default)]
pub(super) struct Session {
    /// The argument of the last `EHLO`.
    pub ehlo: String,
    /// Whether the connection was encrypted when the mail came in.
    pub tls: bool,
    /// The mechanism and the login the client used.
    pub auth: Option<(String, String, String)>,
    /// The envelope sender.
    pub from: String,
    /// The accepted envelope recipients.
    pub rcpts: Vec<String>,
    /// The message after `DATA`, headers and body (`CRLF` line ends), when it was accepted.
    pub data: Option<String>,
    /// Every command line the client sent.
    pub commands: Vec<String>,
}

impl Session {
    /// The headers of the accepted message, unfolded, and its body.
    pub(super) fn message(&self) -> (Vec<(String, String)>, String) {
        let data = self.data.clone().unwrap_or_default();
        let (head, body) = data.split_once("\r\n\r\n").unwrap_or((&data, ""));
        let mut headers: Vec<(String, String)> = Vec::new();
        for line in head.split("\r\n") {
            if line.starts_with(' ') || line.starts_with('\t') {
                if let Some((_, v)) = headers.last_mut() {
                    v.push(' ');
                    v.push_str(line.trim());
                }
            } else if let Some((n, v)) = line.split_once(':') {
                headers.push((n.trim().to_ascii_lowercase(), v.trim().to_owned()));
            }
        }
        (headers, body.to_owned())
    }
}

/// The certificate of the fake server and the config to serve it.
pub(super) struct TestCert {
    /// The certificate, DER, for the client to trust.
    pub der: Vec<u8>,
    acceptor: TlsAcceptor,
}

impl TestCert {
    /// A self-signed certificate for `localhost`.
    pub(super) fn new() -> Self {
        let generated = rcgen::generate_simple_self_signed(vec!["localhost".to_owned()]).unwrap();
        let der = generated.cert.der().to_vec();
        let key = rustls::pki_types::PrivateKeyDer::try_from(generated.signing_key.serialize_der())
            .unwrap();
        let config = rustls::ServerConfig::builder_with_provider(Arc::new(
            rustls::crypto::ring::default_provider(),
        ))
        .with_safe_default_protocol_versions()
        .unwrap()
        .with_no_client_auth()
        .with_single_cert(
            vec![rustls::pki_types::CertificateDer::from(der.clone())],
            key,
        )
        .unwrap();
        Self {
            der,
            acceptor: TlsAcceptor::from(Arc::new(config)),
        }
    }
}

/// A running fake SMTP server.
#[derive(Debug, Clone)]
pub(super) struct FakeSmtp {
    pub addr: SocketAddr,
    sessions: Arc<Mutex<Vec<Session>>>,
}

impl FakeSmtp {
    pub(super) async fn start(options: SmtpOptions, cert: Option<&TestCert>) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let sessions = Arc::new(Mutex::new(Vec::new()));
        let options = Arc::new(options);
        let failures = Arc::new(AtomicUsize::new(0));
        let acceptor = cert.map(|c| c.acceptor.clone());
        let store = Arc::clone(&sessions);
        tokio::spawn(async move {
            loop {
                let Ok((socket, _)) = listener.accept().await else {
                    return;
                };
                let (options, failures, acceptor, store) = (
                    Arc::clone(&options),
                    Arc::clone(&failures),
                    acceptor.clone(),
                    Arc::clone(&store),
                );
                tokio::spawn(async move {
                    let session = connection(socket, &options, &failures, acceptor).await;
                    store
                        .lock()
                        .unwrap_or_else(PoisonError::into_inner)
                        .push(session);
                });
            }
        });
        Self { addr, sessions }
    }

    pub(super) fn port(&self) -> u16 {
        self.addr.port()
    }

    /// The finished conversations so far.
    pub(super) fn sessions(&self) -> Vec<Session> {
        self.sessions
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// Waits until `n` conversations ended (at most 10 s) and returns all of them.
    pub(super) async fn wait_for(&self, n: usize) -> Vec<Session> {
        for _ in 0..1000 {
            let got = self.sessions();
            if got.len() >= n {
                return got;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!("expected {n} sessions, got {:?}", self.sessions());
    }
}

enum Outcome {
    Done,
    StartTls,
}

async fn connection(
    socket: TcpStream,
    options: &SmtpOptions,
    failures: &AtomicUsize,
    acceptor: Option<TlsAcceptor>,
) -> Session {
    let mut session = Session::default();
    if options.implicit_tls {
        let Some(acceptor) = acceptor else {
            return session;
        };
        let Ok(mut stream) = acceptor.accept(socket).await else {
            return session;
        };
        session.tls = true;
        converse(&mut stream, &mut session, options, failures, false, true).await;
        return session;
    }
    let mut socket = socket;
    let outcome = converse(
        &mut socket,
        &mut session,
        options,
        failures,
        options.starttls,
        true,
    )
    .await;
    if let (Outcome::StartTls, Some(acceptor)) = (outcome, acceptor)
        && let Ok(mut stream) = acceptor.accept(socket).await
    {
        session.tls = true;
        converse(&mut stream, &mut session, options, failures, false, false).await;
    }
    session
}

fn decode_base64(text: &str) -> String {
    let mut bits = 0u32;
    let mut count = 0;
    let mut out = Vec::new();
    for c in text.trim().bytes() {
        let v = match c {
            b'A'..=b'Z' => c - b'A',
            b'a'..=b'z' => c - b'a' + 26,
            b'0'..=b'9' => c - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            _ => continue,
        };
        bits = (bits << 6) | u32::from(v);
        count += 6;
        if count >= 8 {
            count -= 8;
            out.push(u8::try_from((bits >> count) & 0xff).unwrap());
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// The text between `<` and `>`.
fn address(argument: &str) -> String {
    let start = argument.find('<').map_or(0, |i| i + 1);
    let end = argument.find('>').unwrap_or(argument.len());
    argument[start..end].to_owned()
}

async fn converse<S: AsyncRead + AsyncWrite + Unpin>(
    stream: &mut S,
    session: &mut Session,
    options: &SmtpOptions,
    failures: &AtomicUsize,
    offer_starttls: bool,
    greet: bool,
) -> Outcome {
    let mut reader = BufReader::new(stream);
    async fn say<W: AsyncWrite + Unpin>(w: &mut W, text: &str) {
        let _ = w.write_all(text.as_bytes()).await;
    }
    async fn line<R: AsyncBufReadExt + Unpin>(r: &mut R) -> Option<String> {
        let mut l = String::new();
        match r.read_line(&mut l).await {
            Ok(0) | Err(_) => None,
            Ok(_) => Some(l.trim_end_matches(['\r', '\n']).to_owned()),
        }
    }
    if greet {
        say(reader.get_mut(), "220 fake.example.com ESMTP ready\r\n").await;
    }
    let mut authed = false;
    while let Some(command) = line(&mut reader).await {
        session.commands.push(command.clone());
        let upper = command.to_ascii_uppercase();
        let argument = command.split_once(' ').map_or("", |(_, a)| a).to_owned();
        if upper.starts_with("EHLO") || upper.starts_with("HELO") {
            session.ehlo = argument;
            let mut reply = String::from("250-fake.example.com\r\n");
            if offer_starttls {
                reply.push_str("250-STARTTLS\r\n");
            }
            if options.auth.is_some() && (session.tls || !options.starttls) {
                reply.push_str(&format!("250-AUTH {}\r\n", options.mechanisms));
            }
            reply.push_str("250 8BITMIME\r\n");
            say(reader.get_mut(), &reply).await;
        } else if upper == "STARTTLS" {
            say(reader.get_mut(), "220 ready to start TLS\r\n").await;
            return Outcome::StartTls;
        } else if upper.starts_with("AUTH ") {
            let mut words = argument.split_whitespace();
            let mechanism = words.next().unwrap_or("").to_ascii_uppercase();
            let (user, password) = match mechanism.as_str() {
                "PLAIN" => {
                    let blob = match words.next() {
                        Some(b) => b.to_owned(),
                        None => {
                            say(reader.get_mut(), "334 \r\n").await;
                            line(&mut reader).await.unwrap_or_default()
                        }
                    };
                    let decoded = decode_base64(&blob);
                    let mut parts = decoded.split('\0');
                    let _authzid = parts.next();
                    (
                        parts.next().unwrap_or("").to_owned(),
                        parts.next().unwrap_or("").to_owned(),
                    )
                }
                "LOGIN" => {
                    say(reader.get_mut(), "334 VXNlcm5hbWU6\r\n").await;
                    let user = decode_base64(&line(&mut reader).await.unwrap_or_default());
                    say(reader.get_mut(), "334 UGFzc3dvcmQ6\r\n").await;
                    let password = decode_base64(&line(&mut reader).await.unwrap_or_default());
                    (user, password)
                }
                _ => {
                    say(reader.get_mut(), "504 unknown mechanism\r\n").await;
                    continue;
                }
            };
            session.auth = Some((mechanism, user.clone(), password.clone()));
            if options.auth.as_ref() == Some(&(user, password)) {
                authed = true;
                say(reader.get_mut(), "235 2.7.0 welcome\r\n").await;
            } else {
                say(reader.get_mut(), "535 5.7.8 bad credentials\r\n").await;
            }
        } else if upper.starts_with("MAIL FROM") {
            if options.auth.is_some() && !authed {
                say(reader.get_mut(), "530 5.7.0 authentication required\r\n").await;
            } else {
                session.from = address(&argument);
                say(reader.get_mut(), "250 2.1.0 ok\r\n").await;
            }
        } else if upper.starts_with("RCPT TO") {
            let to = address(&argument);
            if options.reject_rcpt.contains(&to) {
                say(reader.get_mut(), "550 5.1.1 no such mailbox\r\n").await;
            } else {
                session.rcpts.push(to);
                say(reader.get_mut(), "250 2.1.5 ok\r\n").await;
            }
        } else if upper == "DATA" {
            if session.rcpts.is_empty() {
                say(reader.get_mut(), "503 5.5.1 no valid recipients\r\n").await;
                continue;
            }
            say(reader.get_mut(), "354 end with <CRLF>.<CRLF>\r\n").await;
            let mut data = String::new();
            while let Some(l) = line(&mut reader).await {
                if l == "." {
                    break;
                }
                data.push_str(
                    l.strip_prefix('.')
                        .filter(|_| l.starts_with(".."))
                        .unwrap_or(&l),
                );
                data.push_str("\r\n");
            }
            if failures.fetch_add(1, Ordering::SeqCst) < options.data_failures {
                say(reader.get_mut(), "451 4.3.0 try again later\r\n").await;
            } else {
                // The message ends with the last line break before the dot.
                session.data = Some(data.trim_end_matches("\r\n").to_owned());
                say(reader.get_mut(), "250 2.0.0 queued\r\n").await;
            }
        } else if upper == "QUIT" {
            say(reader.get_mut(), "221 2.0.0 bye\r\n").await;
            return Outcome::Done;
        } else if upper == "RSET" || upper == "NOOP" {
            say(reader.get_mut(), "250 ok\r\n").await;
        } else {
            say(reader.get_mut(), "502 5.5.2 not implemented\r\n").await;
        }
    }
    Outcome::Done
}
