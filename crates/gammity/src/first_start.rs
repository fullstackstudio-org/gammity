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
//! On every start a warning names each account that still has the default password.

use argon2::Argon2;
use argon2::password_hash::{PasswordHasher, PasswordVerifier, phc::PasswordHash};
use gammity_api::auth::{DEFAULT_PASSWORD, DEFAULT_USER};
use gammity_config::model::{Config, Role, User};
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

/// Warns about every account that still has the default password.
pub fn warn_default_passwords(config: &Config) {
    for user in users_with_default_password(config) {
        tracing::warn!(
            %user,
            "the account still has the default password '{DEFAULT_PASSWORD}': log in to the \
             dashboard and change it"
        );
    }
}
