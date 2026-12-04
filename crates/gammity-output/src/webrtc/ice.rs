//! The STUN and TURN servers a viewer gets (`webrtc.ice_servers`), as the `Link` headers of
//! the WHEP answer (RFC 9725 section 4.6, which the WHEP draft follows):
//!
//! ```text
//! Link: <turn:turn.example.net:3478?transport=udp>; rel="ice-server"; username="1767225600:viewer"; credential="..."; credential-type="password"
//! ```
//!
//! A TURN server with fixed credentials hands out its `username` and `password` as they
//! are. One with a shared `secret` gets credentials of its own for every viewer, as the TURN
//! REST API (draft-uberti-behave-turn-rest, coturn's `use-auth-secret`, eturnal) defines
//! them: the user name is `<expiry>:<name>` with the Unix time the credentials expire, the
//! password `base64(HMAC-SHA1(secret, username))`. The TURN server checks both without
//! talking to gammity.
//!
//! gammity is ICE-lite and offers its own candidates in the answer; the servers are for the
//! viewer's side, so the viewer must know them before it makes its offer. The embedded
//! player asks for them with an `OPTIONS` request on the endpoint (outside a CORS
//! preflight), which answers with the same `Link` headers.

use std::time::{Duration, SystemTime, UNIX_EPOCH};

use hmac::{Hmac, KeyInit, Mac};
use sha1::Sha1;

/// The name in the TURN user name when the viewer has none.
const ANONYMOUS: &str = "viewer";
/// Longest name taken from the viewer's user.
const MAX_NAME: usize = 64;

/// One STUN or TURN server, with its secrets resolved.
#[derive(Clone, PartialEq, Eq)]
pub struct IceServerConfig {
    /// `stun:`, `turn:` or `turns:` URLs (checked by the config validation).
    pub urls: Vec<String>,
    /// Fixed credentials: user name and password.
    pub fixed: Option<(String, String)>,
    /// The shared secret for short-lived credentials.
    pub secret: Option<String>,
    /// How long short-lived credentials stay valid.
    pub ttl: Duration,
}

impl std::fmt::Debug for IceServerConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("IceServerConfig")
            .field("urls", &self.urls)
            .field("fixed", &self.fixed.as_ref().map(|(user, _)| user))
            .field("secret", &self.secret.as_ref().map(|_| "***"))
            .field("ttl", &self.ttl)
            .finish()
    }
}

/// One ICE server URL as a viewer gets it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IceLink {
    /// The URL.
    pub url: String,
    /// The TURN credentials (user name, password), if any.
    pub credentials: Option<(String, String)>,
}

impl IceLink {
    /// The value of the `Link` header (RFC 9725 section 4.6).
    #[must_use]
    pub fn header(&self) -> String {
        match &self.credentials {
            Some((user, pass)) => format!(
                "<{}>; rel=\"ice-server\"; username=\"{}\"; credential=\"{}\"; credential-type=\"password\"",
                self.url,
                quoted(user),
                quoted(pass)
            ),
            None => format!("<{}>; rel=\"ice-server\"", self.url),
        }
    }
}

/// The content of a quoted string (RFC 9110 5.6.4): backslash and quote escaped, control
/// characters left out.
fn quoted(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars().filter(|c| !c.is_control()) {
        if c == '"' || c == '\\' {
            out.push('\\');
        }
        out.push(c);
    }
    out
}

/// The name part of a short-lived TURN user name: the viewer's user, letters, digits, `.`,
/// `_`, `-` and `@` only (it goes into a header and into the TURN server's log).
fn turn_name(user: Option<&str>) -> String {
    let name: String = user
        .unwrap_or_default()
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-' | '@'))
        .take(MAX_NAME)
        .collect();
    if name.is_empty() {
        ANONYMOUS.to_owned()
    } else {
        name
    }
}

/// Short-lived TURN credentials (see the module docs) valid until `expiry` (Unix seconds).
#[must_use]
pub fn rest_credentials(secret: &str, expiry: u64, user: Option<&str>) -> (String, String) {
    let username = format!("{expiry}:{}", turn_name(user));
    let password = match <Hmac<Sha1> as KeyInit>::new_from_slice(secret.as_bytes()) {
        Ok(mut mac) => {
            mac.update(username.as_bytes());
            data_encoding::BASE64.encode(&mac.finalize().into_bytes())
        }
        // HMAC takes keys of any length; this does not happen.
        Err(_) => String::new(),
    };
    (username, password)
}

/// The links of `servers` for a viewer with user `user`, at time `now`.
#[must_use]
pub fn links_at(servers: &[IceServerConfig], user: Option<&str>, now: SystemTime) -> Vec<IceLink> {
    let unix = now.duration_since(UNIX_EPOCH).unwrap_or_default();
    let mut out = Vec::new();
    for server in servers {
        let credentials = match (&server.fixed, &server.secret) {
            (Some(fixed), _) => Some(fixed.clone()),
            (None, Some(secret)) => Some(rest_credentials(
                secret,
                (unix + server.ttl).as_secs(),
                user,
            )),
            (None, None) => None,
        };
        for url in &server.urls {
            // STUN needs no credentials.
            let turn = url.starts_with("turn:") || url.starts_with("turns:");
            out.push(IceLink {
                url: url.clone(),
                credentials: credentials.clone().filter(|_| turn),
            });
        }
    }
    out
}

/// The links of `servers` for a viewer with user `user`, now.
#[must_use]
pub fn links(servers: &[IceServerConfig], user: Option<&str>) -> Vec<IceLink> {
    links_at(servers, user, SystemTime::now())
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn short_lived_credentials_follow_the_turn_rest_api() {
        // Checked against openssl:
        // `echo -n 1514768400:ninefingers | openssl dgst -sha1 -hmac north -binary | base64`.
        let (user, pass) = rest_credentials("north", 1_514_768_400, Some("ninefingers"));
        assert_eq!(user, "1514768400:ninefingers");
        assert_eq!(pass, "3DjGZZu735fR09csGXBNUmYu1Jw=");
        // A viewer without a user, and one whose name would break the header.
        assert_eq!(rest_credentials("s", 10, None).0, "10:viewer");
        assert_eq!(rest_credentials("s", 10, Some("a\"b c\r\nd")).0, "10:abcd");
    }

    #[test]
    fn links_carry_credentials_for_turn_only() {
        let servers = [
            IceServerConfig {
                urls: vec!["stun:stun.example.net".into()],
                fixed: None,
                secret: None,
                ttl: Duration::from_secs(60),
            },
            IceServerConfig {
                urls: vec![
                    "turn:turn.example.net:3478?transport=udp".into(),
                    "stun:turn.example.net:3478".into(),
                ],
                fixed: None,
                secret: Some("north".into()),
                ttl: Duration::from_secs(3600),
            },
            IceServerConfig {
                urls: vec!["turns:relay.example.net:443?transport=tcp".into()],
                fixed: Some(("fixed".into(), "pa\"ss".into())),
                secret: None,
                ttl: Duration::from_secs(60),
            },
        ];
        let now = UNIX_EPOCH + Duration::from_secs(1_000_000);
        let links = links_at(&servers, Some("alice"), now);
        assert_eq!(links.len(), 4);
        assert_eq!(
            links[0].header(),
            "<stun:stun.example.net>; rel=\"ice-server\""
        );
        let (user, pass) = links[1].credentials.clone().unwrap();
        assert_eq!(user, "1003600:alice");
        assert_eq!(pass, rest_credentials("north", 1_003_600, Some("alice")).1);
        assert!(links[2].credentials.is_none(), "no credentials for STUN");
        assert_eq!(
            links[3].header(),
            "<turns:relay.example.net:443?transport=tcp>; rel=\"ice-server\"; username=\"fixed\"; credential=\"pa\\\"ss\"; credential-type=\"password\""
        );
        // The secret never shows in debug output.
        assert!(!format!("{:?}", servers[1]).contains("north"));
    }
}
