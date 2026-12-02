//! `gammity init <file>`: write a minimal valid starter configuration.

use std::{
    fs::OpenOptions,
    io::{ErrorKind, Write},
    net::SocketAddr,
    os::unix::fs::OpenOptionsExt,
    path::Path,
};

use anyhow::{Context, Result, anyhow, bail};
use gammity_config::model::{Config, Listener, ListenerRole, Role, User};

use super::hash_password;

const PASSWORD_LEN: usize = 20;
const ALPHABET: &[u8] = b"ABCDEFGHJKLMNPQRSTUVWXYZabcdefghijkmnopqrstuvwxyz23456789";

/// Generate a random password from an unambiguous alphabet, without modulo bias.
pub(crate) fn generate_password() -> Result<String> {
    // Reject bytes at or above the largest multiple of the alphabet size.
    let limit = 256 - (256 % ALPHABET.len());
    let mut password = String::with_capacity(PASSWORD_LEN);
    let mut buf = [0u8; 64];
    while password.len() < PASSWORD_LEN {
        getrandom::fill(&mut buf).map_err(|e| anyhow!("no random bytes available: {e}"))?;
        for &byte in &buf {
            if usize::from(byte) < limit && password.len() < PASSWORD_LEN {
                password.push(char::from(ALPHABET[usize::from(byte) % ALPHABET.len()]));
            }
        }
    }
    Ok(password)
}

/// The starter config: one listener on `bind` for API, dashboard and playback, and one admin
/// user.
pub(crate) fn starter_config(password_hash: String, bind: SocketAddr) -> Result<Config> {
    let mut config = Config::default();
    config.http.listeners.push(Listener {
        bind,
        roles: vec![ListenerRole::Api, ListenerRole::Ui, ListenerRole::Play],
        tls: None,
    });
    config.users.push(User {
        name: "admin".to_owned(),
        password_hash,
        role: Role::Admin,
        enabled: true,
        allow: Vec::new(),
        must_change_password: false,
        totp: None,
    });
    Ok(config)
}

/// The address `gammity init` listens on (all interfaces, like a config without listeners).
fn default_bind() -> Result<SocketAddr> {
    gammity::http::DEFAULT_BIND
        .parse()
        .context("invalid default bind address")
}

/// Write the file (mode 0600) and print the generated admin password once.
/// Refuses to overwrite an existing file.
pub fn run(path: &Path) -> Result<()> {
    let password = generate_password()?;
    let config = starter_config(hash_password::hash(&password)?, default_bind()?)?;
    let issues = gammity_config::validate(&config);
    if gammity_config::has_errors(&issues) {
        bail!("internal error: the starter configuration is invalid: {issues:?}");
    }

    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)
        .map_err(|e| match e.kind() {
            ErrorKind::AlreadyExists => {
                anyhow!("{} already exists, nothing was overwritten", path.display())
            }
            _ => anyhow!(e).context(format!("cannot create {}", path.display())),
        })?;
    file.write_all(config.to_canonical_json().as_bytes())
        .with_context(|| format!("cannot write to {}", path.display()))?;
    file.sync_all()?;

    println!("Configuration written to {}", path.display());
    println!("User: admin");
    println!("Password: {password}");
    println!("This password is shown only once; save it now.");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn password_has_expected_shape() {
        let a = generate_password().unwrap();
        let b = generate_password().unwrap();
        assert_eq!(a.len(), PASSWORD_LEN);
        assert!(a.bytes().all(|c| ALPHABET.contains(&c)));
        assert_ne!(a, b);
    }

    #[test]
    fn starter_config_is_valid_and_roundtrips() {
        let hash = hash_password::hash("test-password").unwrap();
        let config = starter_config(hash, default_bind().unwrap()).unwrap();
        assert!(!gammity_config::has_errors(&gammity_config::validate(
            &config
        )));
        let text = config.to_canonical_json();
        let loaded = gammity_config::load_str(&text).unwrap();
        assert_eq!(loaded.config, config);
    }

    #[test]
    fn starter_config_listens_on_all_interfaces() {
        let hash = hash_password::hash("test-password").unwrap();
        let config = starter_config(hash, default_bind().unwrap()).unwrap();
        let binds: Vec<String> = config
            .http
            .listeners
            .iter()
            .map(|l| l.bind.to_string())
            .collect();
        assert_eq!(binds, ["0.0.0.0:8000"]);
    }

    #[test]
    fn refuses_to_overwrite() {
        let dir = std::env::temp_dir().join(format!("gammity-init-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("gammity.json");
        run(&path).unwrap();
        let written = std::fs::read_to_string(&path).unwrap();
        assert!(gammity_config::load_str(&written).is_ok());

        let err = run(&path).unwrap_err().to_string();
        assert!(err.contains("already exists"), "{err}");
        assert_eq!(std::fs::read_to_string(&path).unwrap(), written);

        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(&path).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
