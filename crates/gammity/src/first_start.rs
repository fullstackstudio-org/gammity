//! The default account of a config without users.
//!
//! There is no anonymous access to the API or the dashboard. When `gammity run` starts with a
//! config that has no `users`, it writes the account `admin` with the password `gammity`
//! (argon2id) and `must_change_password: true` into the config file itself, so the file stays
//! the single source of truth for users: the first login must choose a new password before
//! the dashboard can be used.
//!
//! A read-only config (`--read-only-config` or `settings.config_writable: false`) gets no
//! default account: the forced password change could never be stored there, so the known
//! password would stay valid for good. The operator adds a user to the file instead
//! (`gammity hash-password`); until then only API tokens work, from localhost.
//!
//! On every start a warning names each account that still has the default password, and a
//! louder one says so when the dashboard or API listens on an address other machines can reach
//! (the default listener binds all interfaces): whoever reaches it first can sign in with the
//! known password and choose the new one.

use std::net::SocketAddr;

use argon2::Argon2;
use argon2::password_hash::{PasswordHasher, PasswordVerifier, phc::PasswordHash};
use gammity_api::auth::{DEFAULT_PASSWORD, DEFAULT_USER};
use gammity_config::model::{Config, ListenerRole, Role, User};
use gammity_config::{ConfigStore, MutationMeta, VersionSource};

/// What [`ensure_default_admin`] did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FirstStart {
    /// The config has users: nothing to do.
    HasUsers,
    /// The default account was written to the config.
    Created,
    /// The config has no users and cannot be written.
    ReadOnly,
    /// Writing the default account failed.
    Failed(String),
}

/// The default account, with a fresh argon2id hash of [`DEFAULT_PASSWORD`].
///
/// # Errors
/// When hashing fails.
pub fn default_admin() -> Result<User, String> {
    let hash = Argon2::default()
        .hash_password(DEFAULT_PASSWORD.as_bytes())
        .map_err(|e| e.to_string())?
        .to_string();
    Ok(User {
        name: DEFAULT_USER.to_owned(),
        password_hash: hash,
        role: Role::Admin,
        enabled: true,
        allow: Vec::new(),
        must_change_password: true,
        totp: None,
    })
}

/// Writes the default account into a config without users (see the module docs) and logs
/// what happened.
pub fn ensure_default_admin(store: &ConfigStore) -> FirstStart {
    if !store.config().users.is_empty() {
        return FirstStart::HasUsers;
    }
    if !store.is_writable() {
        tracing::warn!(
            "no users are configured and the configuration is read-only: nobody can log in to \
             the dashboard; add a user to the configuration file (create the hash with \
             `gammity hash-password`)"
        );
        return FirstStart::ReadOnly;
    }
    let user = match default_admin() {
        Ok(u) => u,
        Err(e) => return failed(e),
    };
    let meta = MutationMeta {
        actor: Some("gammity".to_owned()),
        source: VersionSource::Api,
        shared: gammity_config::SharedTag::default(),
    };
    let revision = store.revision().as_str().to_owned();
    let result = store.apply_mutation_as(&meta, &revision, move |config| {
        // Somebody may have added users in the meantime: then they are kept as they are.
        if config.users.is_empty() {
            config.users.push(user);
        }
        Ok(())
    });
    match result {
        Ok(_) => {
            tracing::warn!(
                user = DEFAULT_USER,
                "no users were configured: created the account '{DEFAULT_USER}' with the \
                 password '{DEFAULT_PASSWORD}'; log in to the dashboard and choose a new password"
            );
            FirstStart::Created
        }
        Err(e) => failed(e.to_string()),
    }
}

fn failed(error: String) -> FirstStart {
    tracing::error!(
        %error,
        "no users are configured and the default account could not be written: nobody can log \
         in to the dashboard"
    );
    FirstStart::Failed(error)
}

/// The enabled users flagged `must_change_password` whose password is still
/// [`DEFAULT_PASSWORD`].
#[must_use]
pub fn users_with_default_password(config: &Config) -> Vec<String> {
    config
        .users
        .iter()
        .filter(|u| u.enabled && u.must_change_password)
        .filter(|u| {
            PasswordHash::new(&u.password_hash).is_ok_and(|parsed| {
                Argon2::default()
                    .verify_password(DEFAULT_PASSWORD.as_bytes(), &parsed)
                    .is_ok()
            })
        })
        .map(|u| u.name.clone())
        .collect()
}

/// Warns about every account that still has the default password (unless `created`: the
/// account was just written and [`ensure_default_admin`] said so), and about listeners that
/// expose the login to other machines while such an account exists.
pub fn warn_default_passwords(config: &Config, created: bool) {
    let users = users_with_default_password(config);
    if !created {
        for user in &users {
            tracing::warn!(
                %user,
                "the account still has the default password '{DEFAULT_PASSWORD}': log in to the \
                 dashboard and change it"
            );
        }
    }
    if let Some(message) = exposure_warning(&users, &exposed_listeners(config)) {
        tracing::warn!("{message}");
    }
}

/// The addresses of the listeners with the api or ui role that are not bound to loopback,
/// so other machines may reach the login (the default listener when none is configured).
#[must_use]
pub fn exposed_listeners(config: &Config) -> Vec<SocketAddr> {
    crate::http::effective(&config.http.listeners)
        .iter()
        .filter(|l| {
            l.roles
                .iter()
                .any(|r| matches!(r, ListenerRole::Api | ListenerRole::Ui))
        })
        .filter(|l| !l.bind.ip().is_loopback())
        .map(|l| l.bind)
        .collect()
}

/// The warning for accounts with the default password behind reachable listeners, if any.
#[must_use]
pub fn exposure_warning(users: &[String], exposed: &[SocketAddr]) -> Option<String> {
    if users.is_empty() || exposed.is_empty() {
        return None;
    }
    let addresses = exposed
        .iter()
        .map(ToString::to_string)
        .collect::<Vec<_>>()
        .join(", ");
    Some(format!(
        "SECURITY: the dashboard listens on {addresses}, reachable from other machines, while \
         {} still {} the default password '{DEFAULT_PASSWORD}': anyone who reaches it can sign in \
         and choose the new password. Log in now and change it, or bind the listener to \
         127.0.0.1 (http.listeners) until you have.",
        users.join(", "),
        if users.len() == 1 { "has" } else { "have" },
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn config(listeners: &str) -> Config {
        let text = format!(r#"{{ "version": 1, "http": {{ "listeners": {listeners} }} }}"#);
        gammity_config::load_str(&text).unwrap().config
    }

    #[test]
    fn default_listener_is_exposed() {
        let c = gammity_config::load_str(r#"{ "version": 1 }"#)
            .unwrap()
            .config;
        let exposed = exposed_listeners(&c);
        assert_eq!(exposed, ["0.0.0.0:8000".parse::<SocketAddr>().unwrap()]);
    }

    #[test]
    fn loopback_and_play_only_listeners_are_not_exposed() {
        let c = config(
            r#"[{ "bind": "127.0.0.1:8000" }, { "bind": "[::1]:8001" },
                { "bind": "0.0.0.0:8002", "roles": ["play"] }]"#,
        );
        assert!(exposed_listeners(&c).is_empty());
        let c =
            config(r#"[{ "bind": "127.0.0.1:8000" }, { "bind": "[::]:8001", "roles": ["ui"] }]"#);
        assert_eq!(
            exposed_listeners(&c),
            ["[::]:8001".parse::<SocketAddr>().unwrap()]
        );
    }

    #[test]
    fn warning_needs_both_a_default_password_and_an_exposed_listener() {
        let exposed: Vec<SocketAddr> = vec!["0.0.0.0:8000".parse().unwrap()];
        assert!(exposure_warning(&[], &exposed).is_none());
        assert!(exposure_warning(&["admin".to_owned()], &[]).is_none());
        let message = exposure_warning(&["admin".to_owned()], &exposed).unwrap();
        assert!(message.contains("0.0.0.0:8000"), "{message}");
        assert!(
            message.contains("admin still has the default password"),
            "{message}"
        );
    }

    #[test]
    fn fresh_default_admin_counts_as_default_password() {
        let mut c = gammity_config::load_str(r#"{ "version": 1 }"#)
            .unwrap()
            .config;
        c.users.push(default_admin().unwrap());
        assert_eq!(users_with_default_password(&c), ["admin"]);
        let message = exposure_warning(&users_with_default_password(&c), &exposed_listeners(&c));
        assert!(message.is_some());
    }
}
