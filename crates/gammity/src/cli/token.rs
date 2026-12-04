//! `gammity token create` (API tokens) and the signed viewer tokens: `gammity token sign`,
//! `gammity token keygen` and `gammity token rotate` (see `docs/viewer-tokens.md`).

use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, anyhow, bail};
use gammity::docs;
use gammity::term::{self, Level, Style};
use gammity_api::auth::signed;
use gammity_api::dto::SignTokenRequest;
use gammity_config::MutationError;
use gammity_config::model::{ApiToken, AuthBackend, Config, Role, SignedAuthBackend, SigningAlg};

/// The role as it is written in the config.
fn role_name(role: Role) -> String {
    serde_json::to_value(role)
        .ok()
        .and_then(|v| v.as_str().map(str::to_owned))
        .unwrap_or_default()
}

/// What the role may do, in a few words.
const fn role_summary(role: Role) -> &'static str {
    match role {
        Role::Admin => "full access",
        Role::Operator => "read access and stream actions, no config changes",
        Role::Observer => "read-only, secrets hidden",
        Role::Stream => "stream delivery only, no API",
    }
}

/// What goes to stderr: the token and what to do with the entry that goes to stdout.
fn render(style: Style, name: &str, role: Role, token: &str) -> String {
    let mut out = term::title(style, "gammity token create");
    out.push_str(&term::line(
        style,
        Level::Ok,
        &format!(
            "Token '{name}' created, role {} ({})",
            role_name(role),
            role_summary(role)
        ),
    ));
    out.push('\n');
    out.push_str(&format!(
        "  {}: {}\n",
        style.bold("Token (shown only once, store it now)"),
        token
    ));
    out.push_str(&format!(
        "\n  Add this entry to `api_tokens` in the configuration file (printed on stdout below):\n  {}\n\n",
        docs::line(style, docs::API_AUTH)
    ));
    out
}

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
    eprint!("{}", render(Style::detect_stderr(), name, role, &token));
    println!("{}", serde_json::to_string_pretty(&entry)?);
    Ok(())
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

/// The signed backend `id` of `config`, or its only one when `id` is `None`.
fn pick_backend<'a>(config: &'a Config, id: Option<&str>) -> Result<&'a SignedAuthBackend> {
    let signed: Vec<&SignedAuthBackend> = config
        .auth
        .backends
        .iter()
        .filter_map(|b| match b {
            AuthBackend::Signed(s) => Some(s),
            _ => None,
        })
        .collect();
    match id {
        Some(id) => signed
            .into_iter()
            .find(|s| s.id == id)
            .ok_or_else(|| anyhow!("there is no signed access backend '{id}'")),
        None => match signed.as_slice() {
            [only] => Ok(only),
            [] => bail!(
                "the config has no signed access backend; add one in the dashboard (Settings > \
                 Access) or with a `keys` entry from `gammity token keygen`"
            ),
            _ => bail!("the config has several signed access backends; name one with --backend"),
        },
    }
}

/// What `gammity token sign` signs.
#[derive(Debug, Clone)]
pub struct SignOptions {
    /// The config file.
    pub config: PathBuf,
    /// The signed backend (default: the only one).
    pub backend: Option<String>,
    /// The request: viewer, streams, lifetime, address, limit, token id.
    pub request: SignTokenRequest,
}

/// Signs a viewer token with the signing key of a signed backend of the config and prints it
/// on stdout (the expiry and key on stderr).
pub fn sign(o: &SignOptions) -> Result<()> {
    let loaded = gammity_config::load_file(&o.config).map_err(|e| {
        super::print_config_error(&e);
        anyhow!("{}: configuration is invalid", o.config.display())
    })?;
    let backend = pick_backend(&loaded.config, o.backend.as_deref())?;
    let token = signed::sign_for(backend, &o.request, now()).map_err(|e| anyhow!(e))?;
    eprintln!(
        "Signed with key {} of backend '{}'; token id {}, expires at {} (Unix time).",
        token.kid, backend.id, token.jti, token.expires
    );
    println!("{}", token.token);
    Ok(())
}

/// Prints a new key (a `keys[]` entry of a signed backend) as JSON on stdout.
pub fn keygen(alg: SigningAlg, kid: Option<&str>) -> Result<()> {
    let mut key = signed::new_key(alg, &[], now()).map_err(|e| anyhow!(e))?;
    if let Some(kid) = kid {
        if !gammity_config::validate::valid_kid(kid) {
            bail!("the key id must be 1 to 64 letters, digits, `.`, `_` or `-`");
        }
        kid.clone_into(&mut key.kid);
    }
    let style = Style::detect_stderr();
    eprint!("{}", term::title(style, "gammity token keygen"));
    eprint!(
        "{}",
        term::line(style, Level::Ok, &format!("Key '{}' created", key.kid))
    );
    eprintln!(
        "\n  Add this entry to `keys` of a signed backend in `auth.backends` (printed on stdout \
         below). It holds the secret: keep it out of version control.\n  {}\n",
        docs::line(style, docs::VIEWER_TOKENS)
    );
    println!("{}", serde_json::to_string_pretty(&key)?);
    Ok(())
}

/// Rotates the keys of a signed backend in the config file: a new key signs from now on and
/// the keys in use keep checking tokens for `overlap_s` seconds.
pub fn rotate(
    config: &Path,
    backend: Option<&str>,
    alg: Option<SigningAlg>,
    overlap_s: u64,
) -> Result<()> {
    if overlap_s > signed::MAX_SECONDS {
        bail!("the overlap must be at most 31536000 seconds (a year)");
    }
    let loaded = gammity_config::load_file(config).map_err(|e| {
        super::print_config_error(&e);
        anyhow!("{}: configuration is invalid", config.display())
    })?;
    let id = pick_backend(&loaded.config, backend)?.id.clone();
    let target = id.clone();
    let new_kid = std::sync::Arc::new(std::sync::Mutex::new(String::new()));
    let out = std::sync::Arc::clone(&new_kid);
    super::user::edit(config, move |c| {
        let b = c
            .auth
            .backends
            .iter_mut()
            .find_map(|b| match b {
                AuthBackend::Signed(s) if s.id == target => Some(s),
                _ => None,
            })
            .ok_or_else(|| {
                MutationError::rejected(404, "backend_not_found", "the backend is gone")
            })?;
        let kid = signed::rotate(b, alg, overlap_s, now())
            .map_err(|e| MutationError::rejected(500, "internal", e))?;
        *out.lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = kid;
        Ok(())
    })
    .context("rotating the keys failed")?;
    let kid = new_kid
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
        .clone();
    let style = Style::detect();
    print!("{}", term::title(style, "gammity token rotate"));
    print!(
        "{}",
        term::line(
            style,
            Level::Ok,
            &format!(
                "Backend '{id}' signs with the new key '{kid}'; the previous keys check tokens \
                 for {overlap_s} more seconds"
            )
        )
    );
    println!("\n  {}", docs::line(style, docs::VIEWER_TOKENS));
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_report_names_the_role_and_keeps_the_token_line() {
        let text = render(Style::plain(), "dash", Role::Observer, "tok123");
        assert!(
            text.contains("[ok] Token 'dash' created, role observer (read-only"),
            "{text}"
        );
        assert!(
            text.contains("Token (shown only once, store it now): tok123\n"),
            "{text}"
        );
        assert!(
            text.contains("Docs: https://gammity.com/docs/api#authentication"),
            "{text}"
        );
        assert!(!text.contains('\x1b'));
    }

    #[test]
    fn role_names_are_the_config_values() {
        assert_eq!(role_name(Role::Admin), "admin");
        assert_eq!(role_name(Role::Stream), "stream");
    }
}
