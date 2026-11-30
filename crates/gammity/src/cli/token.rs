//! `gammity token create` (API tokens).

use anyhow::{Result, anyhow, bail};
use gammity_config::model::{ApiToken, Role};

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
