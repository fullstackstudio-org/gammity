//! `gammity token create` (API tokens) and `gammity token sign` (signed play URLs).

use std::io::{BufRead, IsTerminal};
use std::net::IpAddr;
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{Result, anyhow, bail};
use gammity_api::auth::token_format::{Signing, sign_query};
use gammity_config::model::{ApiToken, Role, TokenFormat};

/// Creates a random API token, prints it once on stderr and prints the `api_tokens[]` entry
/// (with only the SHA-256 hash) as JSON on stdout.
pub fn create(name: &str, role: Role) -> Result<()> {
    if name.is_empty() {
        bail!("the token name must not be empty");
    }
    let (token, hash) =
        gammity_api::auth::new_api_token().ok_or_else(|| anyhow!("no random bytes available"))?;
    let entry = ApiToken {
        name: name.to_owned(),
        token_hash: hash,
        role,
    };
    eprintln!("Token (shown only once, store it now): {token}");
    eprintln!("Add this entry to `api_tokens` in the configuration file:");
    println!("{}", serde_json::to_string_pretty(&entry)?);
    Ok(())
}

/// The query string (`token=...&expires=...`, or the shape of `format`) that admits a client
/// to `stream` for `ttl_s` seconds under a `require: "token"` policy. The secret is read from
/// the `GAMMITY_TOKEN_SECRET` environment variable or, when unset, from stdin (one line).
pub fn sign(
    stream: &str,
    ttl_s: u64,
    ip: Option<IpAddr>,
    format: TokenFormat,
    path: Option<&str>,
) -> Result<()> {
    let secret = match std::env::var("GAMMITY_TOKEN_SECRET") {
        Ok(s) if !s.is_empty() => s,
        _ => {
            let stdin = std::io::stdin();
            let secret = if stdin.is_terminal() {
                rpassword::prompt_password("Token secret: ")?
            } else {
                let mut line = String::new();
                stdin.lock().read_line(&mut line)?;
                line.trim_end_matches(['\n', '\r']).to_owned()
            };
            if secret.is_empty() {
                bail!("no token secret given (GAMMITY_TOKEN_SECRET or stdin)");
            }
            secret
        }
    };
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|_| anyhow!("system clock is before 1970"))?
        .as_secs();
    let default_path = format!("/play/{stream}");
    let salt = gammity_api::auth::crypto::random_hex(8)
        .ok_or_else(|| anyhow!("no random bytes available"))?;
    println!(
        "{}",
        sign_query(
            format,
            &Signing {
                secret: secret.as_bytes(),
                stream,
                path: path.unwrap_or(&default_path),
                expires: now + ttl_s,
                start: now.saturating_sub(10),
                ip,
                salt: &salt,
            },
        )
    );
    Ok(())
}

#[cfg(test)]
fn query(secret: &str, stream: &str, expires: u64, ip: Option<IpAddr>) -> String {
    sign_query(
        TokenFormat::Gammity,
        &Signing {
            secret: secret.as_bytes(),
            stream,
            path: "",
            expires,
            start: 0,
            ip,
            salt: "",
        },
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn query_has_token_and_expiry() {
        let q = query("secret", "s1", 1234, None);
        assert!(q.starts_with("token="), "{q}");
        assert!(q.ends_with("&expires=1234"), "{q}");
        assert_eq!(q.len(), "token=".len() + 64 + "&expires=1234".len());
    }
}
