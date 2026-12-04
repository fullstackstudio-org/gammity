//! E-mail exporter: alerts as plain-text mail over SMTP, through `lettre` (rustls on the
//! `ring` provider, the platform certificate verifier, no OpenSSL).
//!
//! A message holds every event that arrived within a few seconds of the first one (the sink
//! combines them, see `SinkConfig::batching`): the subject is the one of the first event, the
//! body has one line per event. The connection is opened for each message and closed after it.
//! Header values that come from events (the subject) never contain a line break, so an event
//! cannot inject headers.

use std::time::{Duration, SystemTime};

use gammity_config::model::{EmailExporter, EmailTls};
use lettre::message::header::{ContentType, HeaderName, HeaderValue};
use lettre::message::{Mailbox, Message};
use lettre::transport::smtp::authentication::{Credentials, Mechanism};
use lettre::transport::smtp::client::{Certificate, Tls, TlsParameters};
use lettre::transport::smtp::extension::ClientId;
use lettre::{AsyncSmtpTransport, AsyncTransport, Tokio1Executor};

use super::events::AlertEvent;
use super::sink::{Context, Delivery, DeliveryError, mask};
use super::template::{Escape, Template};

/// Events that follow each other within this time share one message.
pub(super) const COMBINE_WINDOW: Duration = Duration::from_secs(10);
/// Longest subject, in characters.
const SUBJECT_MAX: usize = 200;

/// Delivers events as mail.
pub(crate) struct Email {
    transport: AsyncSmtpTransport<Tokio1Executor>,
    from: Mailbox,
    to: Vec<Mailbox>,
    subject: Option<Template>,
    line: Option<Template>,
    ctx: Context,
    /// What must not show up in an error message.
    secrets: Vec<String>,
}

impl std::fmt::Debug for Email {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Email")
            .field("from", &self.from)
            .finish_non_exhaustive()
    }
}

fn parse_template(source: Option<&str>, what: &str) -> Result<Option<Template>, String> {
    source
        .map(Template::parse)
        .transpose()
        .map_err(|e| format!("{what}: {e}"))
}

/// The name to greet the server with: this host's name when it is a valid domain name.
fn hello_name(ctx: &Context) -> ClientId {
    let name = ctx
        .host()
        .filter(|h| {
            !h.is_empty()
                && h.len() <= 253
                && h.chars()
                    .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '.')
        })
        .unwrap_or("localhost");
    ClientId::Domain(name.to_owned())
}

impl Email {
    /// The delivery of `cfg`.
    ///
    /// # Errors
    ///
    /// The password cannot be resolved, an address or a template is bad, or the TLS
    /// parameters cannot be built.
    pub(super) fn new(cfg: &EmailExporter, ctx: Context) -> Result<Self, String> {
        Self::with_roots(cfg, ctx, Vec::new())
    }

    /// The delivery of `cfg` that also trusts `roots` (tests use a self-signed certificate).
    pub(super) fn with_roots(
        cfg: &EmailExporter,
        ctx: Context,
        roots: Vec<Certificate>,
    ) -> Result<Self, String> {
        let mailbox = |address: &str, what: &str| {
            address
                .parse::<Mailbox>()
                .map_err(|e| format!("{what} {address:?}: {e}"))
        };
        let from = mailbox(&cfg.from, "from")?;
        let to = cfg
            .to
            .iter()
            .map(|a| mailbox(a, "to"))
            .collect::<Result<Vec<_>, _>>()?;
        let mut secrets = Vec::new();

        let mut builder = AsyncSmtpTransport::<Tokio1Executor>::builder_dangerous(cfg.host.clone())
            .port(cfg.port())
            .hello_name(hello_name(&ctx))
            .timeout(Some(Duration::from_secs(u64::from(cfg.timeout_s))));
        if cfg.tls != EmailTls::None {
            let mut params = TlsParameters::builder(cfg.host.clone());
            for root in roots {
                params = params.add_root_certificate(root);
            }
            let params = params.build_rustls().map_err(|e| format!("tls: {e}"))?;
            builder = builder.tls(match cfg.tls {
                // `Required`: a server that does not offer STARTTLS is an error, never a
                // silent fall back to clear text.
                EmailTls::Starttls => Tls::Required(params),
                EmailTls::Tls | EmailTls::None => Tls::Wrapper(params),
            });
        }
        if let (Some(user), Some(password)) = (&cfg.username, &cfg.password) {
            let password = password
                .resolve()
                .map_err(|e| format!("password: {e}"))?
                .into_owned();
            secrets.push(password.clone());
            builder = builder
                .credentials(Credentials::new(user.clone(), password))
                .authentication(vec![Mechanism::Plain, Mechanism::Login]);
        }
        Ok(Self {
            transport: builder.build(),
            from,
            to,
            subject: parse_template(cfg.subject.as_deref(), "subject")?,
            line: parse_template(cfg.template.as_deref(), "template")?,
            ctx,
            secrets,
        })
    }

    /// The subject of a message that starts with `first`: one line, at most [`SUBJECT_MAX`]
    /// characters, with `(+N more)` when events were combined.
    fn subject_of(&self, first: &AlertEvent, events: usize) -> String {
        let fields = self.ctx.fields(first);
        let rendered = match &self.subject {
            Some(t) => t.render(&fields, Escape::None),
            None if fields.stream.is_empty() => format!("[gammity] {}", fields.event),
            None => format!("[gammity] {}: {}", fields.event, fields.stream),
        };
        let mut subject: String = rendered
            .chars()
            .map(|c| if c.is_control() { ' ' } else { c })
            .collect::<String>()
            .trim()
            .chars()
            .take(SUBJECT_MAX)
            .collect();
        if events > 1 {
            subject.push_str(&format!(" (+{} more)", events - 1));
        }
        subject
    }

    /// The body: a line per event.
    fn body_of(&self, batch: &[AlertEvent]) -> String {
        let mut body = String::new();
        for event in batch {
            let fields = self.ctx.fields(event);
            let line = match &self.line {
                Some(t) => t.render(&fields, Escape::None),
                None => fields.describe_with_extra(),
            };
            body.push_str(line.trim_end());
            body.push('\n');
        }
        body
    }

    /// The message for `batch`.
    fn message(&self, batch: &[AlertEvent]) -> Result<Message, String> {
        let mut builder = Message::builder()
            .from(self.from.clone())
            .date(SystemTime::now())
            .message_id(Some(message_id(self.from.email.domain())))
            .subject(self.subject_of(&batch[0], batch.len()))
            .header(ContentType::TEXT_PLAIN);
        for to in &self.to {
            builder = builder.to(to.clone());
        }
        // Tells auto-responders (vacation notices) to leave the message alone.
        builder = builder.raw_header(HeaderValue::new(
            HeaderName::new_from_ascii_str("Auto-Submitted"),
            "auto-generated".to_owned(),
        ));
        // A MIME message (it has a Content-Type) says so.
        builder = builder.raw_header(HeaderValue::new(
            HeaderName::new_from_ascii_str("MIME-Version"),
            "1.0".to_owned(),
        ));
        builder
            .body(self.body_of(batch))
            .map_err(|e| format!("cannot build the message: {e}"))
    }
}

/// A `Message-ID` that is unique for this process and moment: `<time.random@domain>`.
fn message_id(domain: &str) -> String {
    let mut random = [0u8; 8];
    // A weak id is no problem; the time keeps it unique.
    let _ = getrandom::fill(&mut random);
    let random: String = random.iter().map(|b| format!("{b:02x}")).collect();
    let millis = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .map_or(0, |d| d.as_millis());
    format!("<{millis}.{random}@{domain}>")
}

impl Delivery for Email {
    async fn deliver(&self, batch: &[AlertEvent]) -> Result<(), DeliveryError> {
        let message = self.message(batch).map_err(DeliveryError::permanent)?;
        match self.transport.send(message).await {
            Ok(_) => Ok(()),
            Err(e) => {
                let text = mask(&e.to_string(), &self.secrets);
                // A refused recipient or login (5xx) will be refused again; a busy server
                // (4xx), a timeout or a connection error may pass.
                if e.is_permanent() {
                    Err(DeliveryError::permanent(text))
                } else {
                    Err(DeliveryError::transient(text))
                }
            }
        }
    }
}
