//! The e-mail exporter against a fake SMTP server on loopback: plain, `STARTTLS` and implicit
//! TLS (with a self-signed test certificate), `AUTH PLAIN` and `LOGIN`, the envelope, the
//! headers and the body, combined events, retries and refused recipients. No test ever
//! reaches a real mail server; every address ends in example.com.

#![allow(clippy::unwrap_used, clippy::needless_pass_by_value)]

use std::time::Duration;

use gammity_config::model::{EmailExporter, Exporter};
use lettre::transport::smtp::client::Certificate;
use serde_json::{Value, json};

use super::deliver_test;
use super::email::Email;
use super::events::AlertEvent;
use super::pipeline_tests::{Rig, ctx, exporter, settle, switch};
use super::sink::{Delivery, SinkConfig};
use super::testing_smtp::{FakeSmtp, Session, SmtpOptions, TestCert};

/// The exporter definition for the fake server on `port`; `extra` overrides keys.
fn config(port: u16, tls: &str, extra: Value) -> EmailExporter {
    let mut value = json!({
        "type": "email", "id": "mail", "host": "localhost", "port": port, "tls": tls,
        "from": "gammity@example.com", "to": ["ops@example.com", "oncall@example.com"],
        "retries": 1
    });
    for (k, v) in extra.as_object().unwrap() {
        value[k] = v.clone();
    }
    let Exporter::Email(cfg) = exporter(value) else {
        panic!("not an e-mail exporter");
    };
    cfg
}

fn email(cfg: &EmailExporter, cert: Option<&TestCert>) -> Email {
    let roots = cert
        .map(|c| vec![Certificate::from_der(c.der.clone()).unwrap()])
        .unwrap_or_default();
    Email::with_roots(cfg, ctx(), roots).unwrap()
}

fn header<'a>(headers: &'a [(String, String)], name: &str) -> Option<&'a str> {
    headers
        .iter()
        .find(|(n, _)| n == name)
        .map(|(_, v)| v.as_str())
}

fn decode_base64(text: &str) -> Vec<u8> {
    let mut bits = 0u32;
    let mut count = 0;
    let mut out = Vec::new();
    for c in text.bytes() {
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
    out
}

fn decode_quoted_printable(text: &str) -> Vec<u8> {
    let text = text.replace("=\r\n", "");
    let bytes = text.as_bytes();
    let mut out = Vec::new();
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'=' && i + 2 < bytes.len() {
            let hex = std::str::from_utf8(&bytes[i + 1..i + 3]).unwrap();
            out.push(u8::from_str_radix(hex, 16).unwrap());
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    out
}

/// The text of the body, whatever transfer encoding the message chose.
fn body_text(session: &Session) -> String {
    let (headers, body) = session.message();
    let bytes = match header(&headers, "content-transfer-encoding") {
        Some("base64") => decode_base64(&body),
        Some("quoted-printable") => decode_quoted_printable(&body),
        _ => body.into_bytes(),
    };
    String::from_utf8(bytes)
        .unwrap()
        .replace("\r\n", "\n")
        .trim_end()
        .to_owned()
}

#[tokio::test]
async fn a_message_has_an_envelope_headers_and_a_body() {
    let fake = FakeSmtp::start(SmtpOptions::default(), None).await;
    let delivery = email(&config(fake.port(), "none", json!({})), None);
    delivery.deliver(&[switch("news")]).await.unwrap();

    let session = &fake.wait_for(1).await[0];
    assert!(!session.tls);
    assert!(session.ehlo.contains("edge1"), "{}", session.ehlo);
    assert_eq!(session.from, "gammity@example.com");
    assert_eq!(session.rcpts, ["ops@example.com", "oncall@example.com"]);
    assert!(session.auth.is_none());
    let (headers, _) = session.message();
    assert_eq!(header(&headers, "from"), Some("gammity@example.com"));
    assert_eq!(
        header(&headers, "to"),
        Some("ops@example.com, oncall@example.com")
    );
    assert_eq!(
        header(&headers, "subject"),
        Some("[gammity] input_switch: news")
    );
    assert_eq!(header(&headers, "mime-version"), Some("1.0"));
    for single in ["mime-version", "date", "message-id", "from", "subject"] {
        assert_eq!(
            headers.iter().filter(|(n, _)| n == single).count(),
            1,
            "{single}: {headers:?}"
        );
    }
    assert!(
        header(&headers, "content-type")
            .unwrap()
            .starts_with("text/plain; charset=utf-8")
    );
    assert_eq!(header(&headers, "auto-submitted"), Some("auto-generated"));
    // A Date with a numeric zone, and a Message-ID in the domain of the sender.
    let date = header(&headers, "date").unwrap();
    assert!(date.contains(", ") && date.ends_with("+0000"), "{date}");
    let id = header(&headers, "message-id").unwrap();
    assert!(id.starts_with('<') && id.ends_with("@example.com>"), "{id}");
    assert_eq!(
        body_text(session),
        "[edge1] News HD (news): input_switch, input backup (from main) - no data for 5 s"
    );
}

#[tokio::test]
async fn message_ids_are_unique() {
    let fake = FakeSmtp::start(SmtpOptions::default(), None).await;
    let delivery = email(&config(fake.port(), "none", json!({})), None);
    delivery.deliver(&[switch("a")]).await.unwrap();
    delivery.deliver(&[switch("a")]).await.unwrap();
    let ids: Vec<String> = fake
        .wait_for(2)
        .await
        .iter()
        .map(|s| header(&s.message().0, "message-id").unwrap().to_owned())
        .collect();
    assert_ne!(ids[0], ids[1]);
}

#[tokio::test]
async fn starttls_encrypts_and_authenticates_with_plain() {
    let cert = TestCert::new();
    let fake = FakeSmtp::start(
        SmtpOptions {
            starttls: true,
            auth: Some(("alerts".into(), "s3cret-pw".into())),
            ..SmtpOptions::default()
        },
        Some(&cert),
    )
    .await;
    let cfg = config(
        fake.port(),
        "starttls",
        json!({ "username": "alerts", "password": "s3cret-pw" }),
    );
    email(&cfg, Some(&cert))
        .deliver(&[switch("news")])
        .await
        .unwrap();
    let session = &fake.wait_for(1).await[0];
    assert!(session.tls, "the message must travel over TLS");
    assert_eq!(
        session.auth,
        Some(("PLAIN".into(), "alerts".into(), "s3cret-pw".into()))
    );
    assert!(session.commands.iter().any(|c| c == "STARTTLS"));
    assert_eq!(session.rcpts.len(), 2);
    assert!(session.data.is_some());
}

#[tokio::test]
async fn auth_login_is_used_when_plain_is_not_offered() {
    let cert = TestCert::new();
    let fake = FakeSmtp::start(
        SmtpOptions {
            implicit_tls: true,
            auth: Some(("alerts".into(), "s3cret-pw".into())),
            mechanisms: "LOGIN".into(),
            ..SmtpOptions::default()
        },
        Some(&cert),
    )
    .await;
    // Implicit TLS: the connection is encrypted from the first byte.
    let cfg = config(
        fake.port(),
        "tls",
        json!({ "username": "alerts", "password": "s3cret-pw" }),
    );
    email(&cfg, Some(&cert))
        .deliver(&[switch("news")])
        .await
        .unwrap();
    let session = &fake.wait_for(1).await[0];
    assert!(session.tls);
    assert_eq!(
        session.auth,
        Some(("LOGIN".into(), "alerts".into(), "s3cret-pw".into()))
    );
    assert!(session.data.is_some());
}

#[tokio::test]
async fn a_wrong_password_is_reported_and_masked_and_not_retried() {
    let fake = FakeSmtp::start(
        SmtpOptions {
            auth: Some(("alerts".into(), "right".into())),
            ..SmtpOptions::default()
        },
        None,
    )
    .await;
    let cfg = config(
        fake.port(),
        "none",
        json!({ "username": "alerts", "password": "wrong-pw-1" }),
    );
    let delivery = email(&cfg, None);
    let outcome = deliver_test(&delivery, 5).await;
    assert!(!outcome.ok);
    let error = outcome.error.unwrap();
    assert!(
        error.contains("535") || error.to_lowercase().contains("credentials"),
        "{error}"
    );
    assert!(!error.contains("wrong-pw-1"));
    // Through a sink the permanent failure is not retried.
    let rig = Rig::run(SinkConfig::new("mail", "email", &cfg.routing()), delivery);
    rig.bus.publish(switch("news"));
    settle().await;
    settle().await;
    assert_eq!(
        fake.sessions().len(),
        2,
        "one test attempt and one sink attempt"
    );
    assert_eq!(rig.stats.snapshot().failed, 1);
}

#[tokio::test]
async fn starttls_is_required_not_optional() {
    // The server does not offer STARTTLS: the mail must not go out in clear text.
    let cert = TestCert::new();
    let fake = FakeSmtp::start(SmtpOptions::default(), Some(&cert)).await;
    let cfg = config(fake.port(), "starttls", json!({}));
    let outcome = deliver_test(&email(&cfg, Some(&cert)), 5).await;
    assert!(!outcome.ok);
    let sessions = fake.wait_for(1).await;
    assert!(sessions.iter().all(|s| s.data.is_none()));
}

#[tokio::test]
async fn certificates_and_host_names_are_verified() {
    let cert = TestCert::new();
    let options = SmtpOptions {
        starttls: true,
        ..SmtpOptions::default()
    };
    // An untrusted certificate is refused.
    let fake = FakeSmtp::start(options.clone(), Some(&cert)).await;
    let cfg = config(fake.port(), "starttls", json!({}));
    let outcome = deliver_test(&email(&cfg, None), 5).await;
    assert!(!outcome.ok, "a self-signed certificate must not be trusted");
    // A trusted certificate for another name is refused too.
    let cfg = config(fake.port(), "starttls", json!({ "host": "127.0.0.1" }));
    let outcome = deliver_test(&email(&cfg, Some(&cert)), 5).await;
    assert!(!outcome.ok, "the host name must match the certificate");
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert!(fake.sessions().iter().all(|s| s.data.is_none()));
}

#[tokio::test]
async fn events_in_the_window_become_one_message() {
    let fake = FakeSmtp::start(SmtpOptions::default(), None).await;
    let cfg = config(fake.port(), "none", json!({}));
    let sink =
        SinkConfig::new("mail", "email", &cfg.routing()).batching(Duration::from_millis(300));
    let rig = Rig::run(sink, email(&cfg, None));
    rig.bus.publish(switch("news"));
    let mut down = AlertEvent::new(gammity_config::model::WebhookEvent::InputDown, "news");
    down.input = Some("main".into());
    rig.bus.publish(down);
    rig.bus.publish(switch("sport"));
    let sessions = fake.wait_for(1).await;
    settle().await;
    assert_eq!(fake.sessions().len(), 1, "one message for three events");
    let session = &sessions[0];
    let (headers, _) = session.message();
    assert_eq!(
        header(&headers, "subject"),
        Some("[gammity] input_switch: news (+2 more)")
    );
    let body = body_text(session);
    let lines: Vec<&str> = body.lines().collect();
    assert_eq!(lines.len(), 3, "{body}");
    assert!(lines[0].contains("News HD (news): input_switch"));
    assert!(lines[1].contains("input_down, input main"));
    assert!(lines[2].contains("sport: input_switch"));
    assert_eq!(rig.stats.snapshot().sent, 3);
}

#[tokio::test]
async fn subject_and_line_templates_are_used() {
    let fake = FakeSmtp::start(SmtpOptions::default(), None).await;
    let cfg = config(
        fake.port(),
        "none",
        json!({
            "subject": "ALERT {{stream_name}}: {{event}}",
            "template": "{{time}} {{stream}} {{event}} {{url}}"
        }),
    );
    email(&cfg, None).deliver(&[switch("news")]).await.unwrap();
    let session = &fake.wait_for(1).await[0];
    let (headers, _) = session.message();
    assert_eq!(
        header(&headers, "subject"),
        Some("ALERT News HD: input_switch")
    );
    assert_eq!(
        body_text(session),
        "2026-11-28T11:34:56.789Z news input_switch https://gammity.example.net/#/streams/news"
    );
}

#[tokio::test]
async fn non_ascii_text_is_encoded_in_headers_and_body() {
    let fake = FakeSmtp::start(SmtpOptions::default(), None).await;
    let cfg = config(
        fake.port(),
        "none",
        json!({ "subject": "Storing: {{reason}}" }),
    );
    let mut event = switch("news");
    event.reason = Some("Beeld bevroren \u{2014} t\u{e9}l\u{e9}vision \u{1F4FA}".into());
    email(&cfg, None).deliver(&[event]).await.unwrap();
    let session = &fake.wait_for(1).await[0];
    let data = session.data.clone().unwrap();
    let head = data.split("\r\n\r\n").next().unwrap();
    assert!(head.is_ascii(), "headers must be ASCII: {head}");
    assert!(head.to_lowercase().contains("=?utf-8?"), "{head}");
    assert!(
        body_text(session).contains("Beeld bevroren \u{2014} t\u{e9}l\u{e9}vision \u{1F4FA}"),
        "{}",
        body_text(session)
    );
}

#[tokio::test]
async fn an_event_cannot_inject_headers() {
    let fake = FakeSmtp::start(SmtpOptions::default(), None).await;
    let cfg = config(
        fake.port(),
        "none",
        json!({ "subject": "Alert {{reason}}" }),
    );
    let mut event = switch("news");
    event.reason = Some("x\r\nBcc: evil@example.com\r\n\r\nspoofed".into());
    email(&cfg, None).deliver(&[event]).await.unwrap();
    let session = &fake.wait_for(1).await[0];
    let (headers, _) = session.message();
    assert!(header(&headers, "bcc").is_none(), "{headers:?}");
    assert_eq!(session.rcpts, ["ops@example.com", "oncall@example.com"]);
    assert!(header(&headers, "subject").unwrap().starts_with("Alert x"));
}

#[tokio::test]
async fn a_temporary_failure_is_retried_through_the_sink() {
    let fake = FakeSmtp::start(
        SmtpOptions {
            data_failures: 1,
            ..SmtpOptions::default()
        },
        None,
    )
    .await;
    let cfg = config(fake.port(), "none", json!({}));
    let rig = Rig::run(
        SinkConfig::new("mail", "email", &cfg.routing()),
        email(&cfg, None),
    );
    rig.bus.publish(switch("news"));
    // The first DATA is answered with 451; the retry follows after the first backoff.
    let sessions = fake.wait_for(2).await;
    assert!(sessions[0].data.is_none());
    assert!(sessions[1].data.is_some());
    settle().await;
    let snap = rig.stats.snapshot();
    assert_eq!((snap.sent, snap.failed), (1, 0));
    assert!(snap.last_error.unwrap().1.contains("451"));
}

#[tokio::test]
async fn a_refused_recipient_fails_for_good() {
    let fake = FakeSmtp::start(
        SmtpOptions {
            reject_rcpt: vec!["oncall@example.com".into()],
            ..SmtpOptions::default()
        },
        None,
    )
    .await;
    let cfg = config(fake.port(), "none", json!({}));
    let rig = Rig::run(
        SinkConfig::new("mail", "email", &cfg.routing()),
        email(&cfg, None),
    );
    rig.bus.publish(switch("news"));
    fake.wait_for(1).await;
    settle().await;
    settle().await;
    assert_eq!(
        fake.sessions().len(),
        1,
        "a refused recipient is not retried"
    );
    assert!(fake.sessions()[0].data.is_none());
    let snap = rig.stats.snapshot();
    assert_eq!((snap.sent, snap.failed), (0, 1));
    assert!(snap.last_error.unwrap().1.contains("550"));
}

#[tokio::test]
async fn the_test_message_goes_out_as_mail() {
    let fake = FakeSmtp::start(SmtpOptions::default(), None).await;
    let cfg = config(fake.port(), "none", json!({}));
    let outcome = deliver_test(&email(&cfg, None), 5).await;
    assert!(outcome.ok, "{outcome:?}");
    let session = &fake.wait_for(1).await[0];
    let (headers, _) = session.message();
    assert_eq!(header(&headers, "subject"), Some("[gammity] test"));
    assert!(body_text(session).contains("gammity test message"));
}

#[tokio::test]
async fn an_unresolvable_password_does_not_build() {
    let cfg = config(
        587,
        "starttls",
        json!({ "username": "u", "password": "${env:GAMMITY_TEST_NOT_SET_9c2}" }),
    );
    let err = Email::new(&cfg, ctx()).unwrap_err();
    assert!(err.contains("GAMMITY_TEST_NOT_SET_9c2"), "{err}");
}
