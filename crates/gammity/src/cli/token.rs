//! `gammity token create` (API tokens).

use anyhow::{Result, anyhow, bail};
use gammity::docs;
use gammity::term::{self, Level, Style};
use gammity_config::model::{ApiToken, Role};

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
