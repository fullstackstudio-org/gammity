//! The HTTP-01 challenge route (answers of the built-in client from memory, see
//! [`crate::letsencrypt`], and certbot's webroot files), and Let's Encrypt with certbot (an
//! external program, the alternative): the parts of `gammity tls letsencrypt` that the
//! dashboard shares (the certbot command line, the deploy hook, the DNS check).
//!
//! certbot's webroot plugin writes `<webroot>/.well-known/acme-challenge/<token>`; gammity
//! serves that directory (`<data_dir>/acme-webroot`) on every listener on port 80 and on
//! listeners with the `acme` role ([`serves_challenge`]). certbot needs root, which the
//! hardened service does not have (`NoNewPrivileges`, `ProtectSystem=strict`): the dashboard
//! prepares and checks, and shows the command an administrator runs as root.

use std::net::{IpAddr, SocketAddr, ToSocketAddrs};
use std::path::{Path, PathBuf};

use axum::Router;
use axum::extract::{Path as UrlPath, State};
use axum::http::{StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use gammity_config::model::{Config, Listener, ListenerRole};
use serde::Serialize;

use crate::ApiState;

/// The path prefix of the challenge.
pub const CHALLENGE_PREFIX: &str = "/.well-known/acme-challenge/";

/// The directory certbot's webroot plugin writes to: `<data_dir>/acme-webroot`.
#[must_use]
pub fn webroot(config: &Config, config_path: &Path) -> PathBuf {
    gammity_config::history::data_dir(config, config_path).join("acme-webroot")
}

/// Where uploaded and copied certificates live: `<data_dir>/tls/<name>`.
#[must_use]
pub fn tls_dir(config: &Config, config_path: &Path, name: &str) -> PathBuf {
    gammity_config::history::data_dir(config, config_path)
        .join("tls")
        .join(name)
}

/// Whether `listener` serves the challenge: port 80, or the `acme` role.
#[must_use]
pub fn serves_challenge(listener: &Listener) -> bool {
    listener.bind.port() == 80 || listener.roles.contains(&ListenerRole::Acme)
}

/// The first listener of `config` that serves the challenge.
#[must_use]
pub fn challenge_listener(config: &Config) -> Option<&Listener> {
    config.http.listeners.iter().find(|l| serves_challenge(l))
}

/// The router of the challenge files (merged into the router of a listener that serves it).
pub fn challenge_router(api: ApiState) -> Router {
    Router::new()
        .route("/.well-known/acme-challenge/{token}", get(challenge))
        .with_state(api)
}

/// Whether `token` is a valid ACME token (base64url, RFC 8555 section 8.3).
#[must_use]
pub fn valid_token(token: &str) -> bool {
    !token.is_empty()
        && token.len() <= 256
        && token
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

async fn challenge(State(api): State<ApiState>, UrlPath(token): UrlPath<String>) -> Response {
    if !valid_token(&token) {
        return StatusCode::NOT_FOUND.into_response();
    }
    // The built-in client's answers live in memory; certbot's are files in the webroot.
    if let Some(answer) = api.letsencrypt().challenges().get(&token) {
        return (
            [
                (header::CONTENT_TYPE, "text/plain"),
                (header::CACHE_CONTROL, "no-store"),
            ],
            answer,
        )
            .into_response();
    }
    let path = webroot(&api.config().config(), api.config().path())
        .join(".well-known")
        .join("acme-challenge")
        .join(&token);
    match tokio::fs::read(&path).await {
        Ok(body) if body.len() <= 4096 => (
            [
                (header::CONTENT_TYPE, "text/plain"),
                (header::CACHE_CONTROL, "no-store"),
            ],
            body,
        )
            .into_response(),
        _ => StatusCode::NOT_FOUND.into_response(),
    }
}

/// How certbot proves control of the domains.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(tag = "method", rename_all = "snake_case")]
pub enum Challenge {
    /// gammity serves the files certbot writes into `webroot` (a listener on port 80 runs).
    Webroot {
        /// The directory.
        webroot: String,
    },
    /// certbot binds port 80 itself (nothing listens there).
    Standalone,
}

/// One `certbot certonly` run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CertbotRun {
    /// The domains; the first names the certificate (`--cert-name`).
    pub domains: Vec<String>,
    /// The account e-mail.
    pub email: String,
    /// Use the staging CA (test certificates, high rate limits).
    pub staging: bool,
    /// How the domains are proven.
    pub challenge: Challenge,
    /// The command certbot runs after each issue and renewal (`--deploy-hook`).
    pub deploy_hook: String,
}

impl CertbotRun {
    /// The arguments after `certbot`.
    #[must_use]
    pub fn args(&self) -> Vec<String> {
        let mut args: Vec<String> = [
            "certonly",
            "--non-interactive",
            "--agree-tos",
            "--keep-until-expiring",
        ]
        .iter()
        .map(|s| (*s).to_owned())
        .collect();
        args.push("--email".to_owned());
        args.push(self.email.clone());
        args.push("--cert-name".to_owned());
        args.push(self.cert_name().to_owned());
        for d in &self.domains {
            args.push("-d".to_owned());
            args.push(d.clone());
        }
        match &self.challenge {
            Challenge::Webroot { webroot } => {
                args.push("--webroot".to_owned());
                args.push("-w".to_owned());
                args.push(webroot.clone());
            }
            Challenge::Standalone => args.push("--standalone".to_owned()),
        }
        if self.staging {
            args.push("--staging".to_owned());
        }
        args.push("--deploy-hook".to_owned());
        args.push(self.deploy_hook.clone());
        args
    }

    /// The name of the certificate (its directory under `/etc/letsencrypt/live`).
    #[must_use]
    pub fn cert_name(&self) -> &str {
        self.domains.first().map_or("", String::as_str)
    }
}

/// The `--deploy-hook` that copies a new certificate where the service can read it:
/// `<gammity> tls deploy-hook -c <config> --name <name>` (certbot passes the certificate's
/// directory in `RENEWED_LINEAGE`).
#[must_use]
pub fn deploy_hook(gammity: &Path, config: &Path, name: &str) -> String {
    format!(
        "{} tls deploy-hook -c {} --name {}",
        shell_quote(&gammity.display().to_string()),
        shell_quote(&config.display().to_string()),
        shell_quote(name)
    )
}

/// The command an administrator runs as root for the dashboard's Let's Encrypt request.
#[must_use]
pub fn root_command(
    gammity: &Path,
    config: &Path,
    domains: &[String],
    email: &str,
    listener: Option<SocketAddr>,
    staging: bool,
) -> String {
    let mut cmd = format!(
        "sudo {} tls letsencrypt -c {} --domain {} --email {}",
        shell_quote(&gammity.display().to_string()),
        shell_quote(&config.display().to_string()),
        shell_quote(&domains.join(",")),
        shell_quote(email)
    );
    if let Some(l) = listener {
        cmd.push_str(&format!(" --listener {l}"));
    }
    if staging {
        cmd.push_str(" --staging");
    }
    cmd
}

/// Quotes `s` for a POSIX shell when it needs it.
#[must_use]
pub fn shell_quote(s: &str) -> String {
    if !s.is_empty()
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"-_./:,@=+".contains(&b))
    {
        s.to_owned()
    } else {
        format!("'{}'", s.replace('\'', r"'\''"))
    }
}

/// Whether `name` is a plausible DNS name for a certificate (`*.` allowed in front).
#[must_use]
pub fn valid_domain(name: &str) -> bool {
    let name = name.strip_prefix("*.").unwrap_or(name);
    if name.is_empty() || name.len() > 253 || !name.contains('.') {
        return false;
    }
    name.split('.').all(|label| {
        !label.is_empty()
            && label.len() <= 63
            && !label.starts_with('-')
            && !label.ends_with('-')
            && label
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-')
    })
}

/// Splits `--domain a,b c` into names, lowercased, without duplicates.
#[must_use]
pub fn parse_domains(raw: &[String]) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for part in raw.iter().flat_map(|r| r.split([',', ' '])) {
        let d = part.trim().trim_end_matches('.').to_ascii_lowercase();
        if !d.is_empty() && !out.contains(&d) {
            out.push(d);
        }
    }
    out
}

/// Where `certbot` is, looking through `path` (the `PATH` variable).
#[must_use]
pub fn find_certbot(path: Option<&std::ffi::OsStr>) -> Option<PathBuf> {
    let path = path?;
    std::env::split_paths(path)
        .map(|dir| dir.join("certbot"))
        .find(|p| is_executable(p))
}

fn is_executable(path: &Path) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::metadata(path).is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
    }
    #[cfg(not(unix))]
    {
        path.is_file()
    }
}

/// How to install certbot.
pub const INSTALL_HINT: &str = "certbot is not installed: install it with `apt install certbot` \
     (Debian, Ubuntu) or `snap install --classic certbot && ln -s /snap/bin/certbot /usr/bin/certbot`, \
     then run this again";

/// What DNS says about one domain.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct DnsCheck {
    /// The domain.
    pub domain: String,
    /// Its A and AAAA addresses.
    pub addresses: Vec<String>,
    /// The addresses of this host among them.
    pub local: Vec<String>,
    /// For people: whether this looks right.
    pub verdict: String,
    /// Whether this looks right (an address of this host, or a public address that may be a
    /// NAT in front of it).
    pub ok: bool,
}

/// The addresses of this host's interfaces (loopback excluded).
#[must_use]
pub fn host_addresses() -> Vec<IpAddr> {
    gammity_input::list_interfaces()
        .unwrap_or_default()
        .into_iter()
        .filter(|i| !i.loopback)
        .flat_map(|i| {
            i.ipv4
                .into_iter()
                .map(IpAddr::V4)
                .chain(i.ipv6.into_iter().map(IpAddr::V6))
        })
        .collect()
}

/// Resolves `domains` (A and AAAA through the system resolver; no other network access) and
/// compares the answers with `host` (this host's addresses). Blocking.
#[must_use]
pub fn dns_check(domains: &[String], host: &[IpAddr]) -> Vec<DnsCheck> {
    domains
        .iter()
        .map(|domain| {
            let lookup = domain.trim_start_matches("*.");
            let resolved: Result<Vec<IpAddr>, String> = (lookup, 80)
                .to_socket_addrs()
                .map(|it| {
                    let mut v: Vec<IpAddr> = it.map(|a| a.ip()).collect();
                    v.sort();
                    v.dedup();
                    v
                })
                .map_err(|e| e.to_string());
            judge(domain, resolved, host)
        })
        .collect()
}

/// The verdict for one domain.
#[must_use]
pub fn judge(domain: &str, resolved: Result<Vec<IpAddr>, String>, host: &[IpAddr]) -> DnsCheck {
    match resolved {
        Err(e) => DnsCheck {
            domain: domain.to_owned(),
            addresses: Vec::new(),
            local: Vec::new(),
            verdict: format!("does not resolve ({e}): add an A or AAAA record for this host"),
            ok: false,
        },
        Ok(addrs) if addrs.is_empty() => DnsCheck {
            domain: domain.to_owned(),
            addresses: Vec::new(),
            local: Vec::new(),
            verdict: "has no A or AAAA record: add one for this host".to_owned(),
            ok: false,
        },
        Ok(addrs) => {
            let local: Vec<String> = addrs
                .iter()
                .filter(|a| host.contains(a))
                .map(ToString::to_string)
                .collect();
            let public_host = host.iter().any(|a| is_public(*a));
            let (ok, verdict) = if !local.is_empty() {
                (true, format!("points at this host ({})", local.join(", ")))
            } else if !public_host && addrs.iter().any(|a| is_public(*a)) {
                (
                    true,
                    "points at a public address that is not on this host: fine if it is a NAT or \
                     port forward of port 80 to this host"
                        .to_owned(),
                )
            } else {
                (
                    false,
                    "points at another host: Let's Encrypt would ask that host, not this one"
                        .to_owned(),
                )
            };
            DnsCheck {
                domain: domain.to_owned(),
                addresses: addrs.iter().map(ToString::to_string).collect(),
                local,
                verdict,
                ok,
            }
        }
    }
}

fn is_public(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => {
            !(v4.is_private()
                || v4.is_loopback()
                || v4.is_link_local()
                || v4.is_unspecified()
                || v4.octets()[0] == 100 && (v4.octets()[1] & 0xc0) == 64)
        }
        IpAddr::V6(v6) => {
            let seg = v6.segments()[0];
            !(v6.is_loopback()
                || v6.is_unspecified()
                || (seg & 0xfe00) == 0xfc00
                || (seg & 0xffc0) == 0xfe80)
        }
    }
}

/// Whether something answers on `addr` (TCP connect within `timeout`).
#[must_use]
pub fn port_open(addr: SocketAddr, timeout: std::time::Duration) -> bool {
    std::net::TcpStream::connect_timeout(&addr, timeout).is_ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn certbot_arguments_have_the_expected_shape() {
        let run = CertbotRun {
            domains: vec!["tv.example.com".into(), "www.example.com".into()],
            email: "ops@example.com".into(),
            staging: true,
            challenge: Challenge::Webroot {
                webroot: "/etc/gammity/data/acme-webroot".into(),
            },
            deploy_hook: deploy_hook(
                Path::new("/usr/local/bin/gammity"),
                Path::new("/etc/gammity/gammity.json"),
                "tv.example.com",
            ),
        };
        assert_eq!(
            run.args().join(" "),
            "certonly --non-interactive --agree-tos --keep-until-expiring --email ops@example.com \
             --cert-name tv.example.com -d tv.example.com -d www.example.com --webroot -w \
             /etc/gammity/data/acme-webroot --staging --deploy-hook /usr/local/bin/gammity tls \
             deploy-hook -c /etc/gammity/gammity.json --name tv.example.com"
        );
        let standalone = CertbotRun {
            challenge: Challenge::Standalone,
            staging: false,
            ..run
        };
        let args = standalone.args();
        assert!(args.contains(&"--standalone".to_owned()));
        assert!(!args.contains(&"--staging".to_owned()));
    }

    #[test]
    fn domains_tokens_and_quoting() {
        assert_eq!(
            parse_domains(&[
                "TV.example.com, www.example.com".into(),
                "tv.example.com.".into()
            ]),
            vec!["tv.example.com", "www.example.com"]
        );
        assert!(valid_domain("tv.example.com"));
        assert!(valid_domain("*.example.com"));
        assert!(!valid_domain("localhost"));
        assert!(!valid_domain("bad_name.example.com"));
        assert!(!valid_domain("-a.example.com"));
        assert!(valid_token("abc-DEF_123"));
        assert!(!valid_token("../etc/passwd"));
        assert!(!valid_token(""));
        assert_eq!(
            shell_quote("/etc/gammity/gammity.json"),
            "/etc/gammity/gammity.json"
        );
        assert_eq!(shell_quote("it's"), r"'it'\''s'");
    }

    #[test]
    fn dns_verdicts() {
        let host: Vec<IpAddr> = vec!["192.0.2.10".parse().unwrap(), "10.0.0.5".parse().unwrap()];
        let ok = judge(
            "a.example.com",
            Ok(vec!["192.0.2.10".parse().unwrap()]),
            &host,
        );
        assert!(ok.ok);
        assert_eq!(ok.local, vec!["192.0.2.10"]);
        let other = judge(
            "a.example.com",
            Ok(vec!["192.0.2.99".parse().unwrap()]),
            &host,
        );
        assert!(!other.ok, "{}", other.verdict);
        let behind_nat = judge(
            "a.example.com",
            Ok(vec!["203.0.113.7".parse().unwrap()]),
            &["10.0.0.5".parse().unwrap()],
        );
        assert!(behind_nat.ok, "{}", behind_nat.verdict);
        let missing = judge("a.example.com", Err("no such host".into()), &host);
        assert!(!missing.ok);
        assert!(missing.verdict.contains("does not resolve"));
    }

    #[test]
    fn port_80_and_acme_listeners_serve_the_challenge() {
        let l = |bind: &str, roles: Vec<ListenerRole>| Listener {
            bind: bind.parse().unwrap(),
            roles,
            tls: None,
        };
        assert!(serves_challenge(&l("0.0.0.0:80", vec![ListenerRole::Play])));
        assert!(serves_challenge(&l(
            "0.0.0.0:8080",
            vec![ListenerRole::Acme]
        )));
        assert!(!serves_challenge(&l(
            "0.0.0.0:8000",
            vec![ListenerRole::Api]
        )));
    }
}
