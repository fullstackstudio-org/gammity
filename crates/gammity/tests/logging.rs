//! Logging destinations end to end: JSON and text lines in a rotating file and as RFC 5424
//! datagrams to a local UDP socket, switched at runtime. One test only: the global
//! subscriber can be installed once per process.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::net::UdpSocket;
use std::time::Duration;

use gammity::logging::LogControl;
use gammity_config::model::{LogFile, LogFormat, LogLevel, Logging, Syslog, SyslogFacility};

fn recv(socket: &UdpSocket) -> String {
    let mut buf = vec![0u8; 16 * 1024];
    let n = socket.recv(&mut buf).expect("syslog datagram");
    String::from_utf8(buf[..n].to_vec()).unwrap()
}

#[test]
fn file_and_syslog_follow_the_config() {
    let dir = std::env::temp_dir().join(format!("gammity-logging-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let path = dir.join("logs/gammity.log");
    let syslog_socket = UdpSocket::bind("127.0.0.1:0").unwrap();
    syslog_socket
        .set_read_timeout(Some(Duration::from_secs(5)))
        .unwrap();
    let port = syslog_socket.local_addr().unwrap().port();

    let mut logging = Logging {
        level: LogLevel::Info,
        format: LogFormat::Json,
        stdout: false,
        file: Some(LogFile {
            path: path.display().to_string(),
            max_size_mb: 1,
            keep: 2,
            ..LogFile::default()
        }),
        syslog: Some(Syslog {
            address: format!("udp://127.0.0.1:{port}"),
            facility: SyslogFacility::Local3,
            app_name: "gammity-test".to_owned(),
        }),
        ..Logging::default()
    };
    let control = LogControl::init(&logging, &gammity_api::LogBuffer::new(10));

    // JSON: one object per line in the file, one RFC 5424 datagram with the same text.
    tracing::info!(stream = "news", "hello json");
    let datagram = recv(&syslog_socket);
    assert!(
        datagram.starts_with("<158>1 "),
        "local3.info is 19*8+6: {datagram}"
    );
    assert!(datagram.contains(" gammity-test "), "{datagram}");
    assert!(datagram.contains("hello json"), "{datagram}");
    let text = std::fs::read_to_string(&path).unwrap();
    let line = text
        .lines()
        .find(|l| l.contains("hello json"))
        .expect("the event is in the file");
    let value: serde_json::Value = serde_json::from_str(line).expect("a JSON line");
    assert_eq!(value["level"], "INFO");
    assert_eq!(value["message"], "hello json");
    assert_eq!(value["stream"], "news");

    // Back to text at runtime, and another facility.
    logging.format = LogFormat::Text;
    logging.level = LogLevel::Warn;
    logging.syslog = Some(Syslog {
        address: format!("udp://127.0.0.1:{port}"),
        facility: SyslogFacility::Daemon,
        app_name: "gammity-test".to_owned(),
    });
    control.apply(&logging);
    // `apply` itself logs at info (dropped now: the level is warn) and may warn.
    tracing::info!("not logged at warn level");
    tracing::warn!("hello text");
    let mut found = None;
    for _ in 0..5 {
        let d = recv(&syslog_socket);
        if d.contains("hello text") {
            found = Some(d);
            break;
        }
    }
    let datagram = found.expect("a datagram with the text event");
    assert!(
        datagram.starts_with("<28>1 "),
        "daemon.warning is 3*8+4: {datagram}"
    );
    let text = std::fs::read_to_string(&path).unwrap();
    assert!(!text.contains("not logged at warn level"));
    let line = text
        .lines()
        .find(|l| l.contains("hello text"))
        .expect("the text event is in the file");
    assert!(
        serde_json::from_str::<serde_json::Value>(line).is_err(),
        "text format now: {line}"
    );
    assert!(line.contains("WARN"), "{line}");
    let _ = std::fs::remove_dir_all(&dir);
}
