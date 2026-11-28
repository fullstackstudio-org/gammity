//! Syslog output (RFC 5424) over UDP or a datagram Unix socket.
//!
//! Every log line becomes one datagram: `<PRI>1 TIMESTAMP HOSTNAME APP-NAME PROCID - - MSG`.
//! Sending never blocks and never fails the caller: the sockets are non-blocking and a
//! datagram that cannot be sent is dropped. A Unix socket is reconnected when the receiver
//! restarted.

use std::net::{ToSocketAddrs, UdpSocket};
use std::os::unix::net::UnixDatagram;
use std::sync::{Mutex, PoisonError};
use std::time::SystemTime;

use gammity_config::model::{Syslog, SyslogTarget};
use tracing::Level;

/// Longest message sent, in bytes (a datagram of that size is accepted everywhere).
const MAX_MSG: usize = 8000;

#[derive(Debug)]
enum Socket {
    Udp(UdpSocket),
    Unix { socket: UnixDatagram, path: String },
}

/// A connection to a syslog receiver.
#[derive(Debug)]
pub struct SyslogSink {
    socket: Mutex<Socket>,
    facility: u8,
    app_name: String,
    hostname: String,
    pid: u32,
}

impl SyslogSink {
    /// Connects according to `config`. The error is a message for people.
    pub fn connect(config: &Syslog) -> Result<Self, String> {
        let socket = match config.target()? {
            SyslogTarget::Udp(addr) => {
                let target = addr
                    .to_socket_addrs()
                    .map_err(|e| format!("cannot resolve {addr}: {e}"))?
                    .next()
                    .ok_or_else(|| format!("{addr} has no address"))?;
                let bind = if target.is_ipv4() {
                    "0.0.0.0:0"
                } else {
                    "[::]:0"
                };
                let socket = UdpSocket::bind(bind).map_err(|e| format!("cannot bind: {e}"))?;
                socket
                    .connect(target)
                    .map_err(|e| format!("cannot connect to {target}: {e}"))?;
                socket
                    .set_nonblocking(true)
                    .map_err(|e| format!("cannot set non-blocking: {e}"))?;
                Socket::Udp(socket)
            }
            SyslogTarget::Unix(path) => Socket::Unix {
                socket: connect_unix(&path)
                    .map_err(|e| format!("cannot connect to {path}: {e}"))?,
                path,
            },
        };
        Ok(Self {
            socket: Mutex::new(socket),
            facility: config.facility.code(),
            app_name: config.app_name.clone(),
            hostname: hostname(),
            pid: std::process::id(),
        })
    }

    /// Sends one log line (formatted text or JSON, trailing newline allowed).
    pub fn send(&self, level: Level, line: &[u8]) {
        let message = frame(
            self.facility,
            level,
            SystemTime::now(),
            &self.hostname,
            &self.app_name,
            self.pid,
            line,
        );
        let mut socket = self.socket.lock().unwrap_or_else(PoisonError::into_inner);
        match &mut *socket {
            Socket::Udp(s) => {
                let _ = s.send(&message);
            }
            Socket::Unix { socket, path } => {
                if socket.send(&message).is_err() {
                    // The receiver may have restarted: connect again once.
                    if let Ok(fresh) = connect_unix(path) {
                        let _ = fresh.send(&message);
                        *socket = fresh;
                    }
                }
            }
        }
    }
}

fn connect_unix(path: &str) -> std::io::Result<UnixDatagram> {
    let socket = UnixDatagram::unbound()?;
    socket.connect(path)?;
    socket.set_nonblocking(true)?;
    Ok(socket)
}

fn hostname() -> String {
    let raw = std::fs::read_to_string("/proc/sys/kernel/hostname")
        .ok()
        .or_else(|| std::env::var("HOSTNAME").ok())
        .unwrap_or_default();
    let name: String = raw
        .trim()
        .chars()
        .filter(char::is_ascii_graphic)
        .take(255)
        .collect();
    if name.is_empty() {
        "-".to_owned()
    } else {
        name
    }
}

/// Syslog severity of a tracing level.
fn severity(level: Level) -> u8 {
    if level == Level::ERROR {
        3
    } else if level == Level::WARN {
        4
    } else if level == Level::INFO {
        6
    } else {
        7
    }
}

/// The RFC 5424 message for one log line.
fn frame(
    facility: u8,
    level: Level,
    now: SystemTime,
    hostname: &str,
    app_name: &str,
    pid: u32,
    line: &[u8],
) -> Vec<u8> {
    let text = String::from_utf8_lossy(line);
    let mut text = text.trim_end_matches(['\n', '\r']);
    if text.len() > MAX_MSG {
        let mut end = MAX_MSG;
        while !text.is_char_boundary(end) {
            end -= 1;
        }
        text = &text[..end];
    }
    format!(
        "<{}>1 {} {hostname} {app_name} {pid} - - {text}",
        u16::from(facility) * 8 + u16::from(severity(level)),
        gammity_api::monitoring::rfc3339_utc(now),
    )
    .into_bytes()
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use std::time::{Duration, UNIX_EPOCH};

    #[test]
    fn frames_follow_rfc_5424() {
        let m = frame(
            3,
            Level::WARN,
            UNIX_EPOCH,
            "host1",
            "gammity",
            42,
            b"hello world\n",
        );
        assert_eq!(
            String::from_utf8(m).unwrap(),
            "<28>1 1970-01-01T00:00:00.000Z host1 gammity 42 - - hello world"
        );
        let m = frame(23, Level::DEBUG, UNIX_EPOCH, "-", "g", 1, b"x");
        assert!(String::from_utf8(m).unwrap().starts_with("<191>1 "));
    }

    #[test]
    fn long_messages_are_cut_at_a_character_boundary() {
        let line = "é".repeat(MAX_MSG);
        let m = frame(1, Level::INFO, UNIX_EPOCH, "h", "a", 1, line.as_bytes());
        let text = String::from_utf8(m).unwrap();
        assert!(text.len() < MAX_MSG + 80);
    }

    #[test]
    fn sends_to_a_unix_datagram_socket() {
        use gammity_config::model::SyslogFacility;
        let dir = std::env::temp_dir().join(format!("gammity-syslog-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("log.sock");
        let _ = std::fs::remove_file(&path);
        let receiver = UnixDatagram::bind(&path).unwrap();
        receiver
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        let sink = SyslogSink::connect(&Syslog {
            address: format!("unix://{}", path.display()),
            facility: SyslogFacility::Local0,
            app_name: "gammity".to_owned(),
        })
        .unwrap();
        sink.send(Level::ERROR, b"disk on fire\n");
        let mut buf = [0u8; 512];
        let n = receiver.recv(&mut buf).unwrap();
        let text = std::str::from_utf8(&buf[..n]).unwrap();
        assert!(text.starts_with("<131>1 "), "local0.err is 16*8+3: {text}");
        assert!(text.ends_with(" - - disk on fire"), "{text}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_bad_address_is_refused() {
        use gammity_config::model::SyslogFacility;
        let result = SyslogSink::connect(&Syslog {
            address: "nonsense".to_owned(),
            facility: SyslogFacility::default(),
            app_name: "gammity".to_owned(),
        });
        assert!(result.is_err());
    }
}
