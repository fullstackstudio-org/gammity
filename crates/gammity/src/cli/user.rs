//! `gammity user reset-password <name>` and `gammity user reset-2fa <name>`: local fixes for
//! lock-outs, run on the server itself (by root or the service user, who can write the
//! config file).
//!
//! Both change the config file through the same mutation as the API (validated, written
//! atomically, a version in the config history); a running gammity reloads the file on its
//! own. A config that is read-only (`settings.config_writable: false`) is not touched: edit
//! the file by hand there.

use std::path::Path;

use anyhow::{Context, Result, anyhow, bail};
use argon2::Argon2;
use argon2::password_hash::PasswordHasher;
use gammity_config::model::{Config, Role};
use gammity_config::{ConfigStore, MutationError, MutationMeta, VersionSource};

use gammity::docs;
use gammity::term::{self, Level, Style};

use super::init::generate_password;

/// Applies `change` to the config file at `path`.
pub(super) fn edit(
    path: &Path,
    change: impl FnOnce(&mut Config) -> Result<(), MutationError>,
) -> Result<()> {
    let store = ConfigStore::open(path).map_err(|e| {
        super::print_config_error(&e);
        anyhow!("{}: configuration is invalid", path.display())
    })?;
    if !store.is_writable() {
        bail!(
            "{}: the configuration is read-only (settings.config_writable: false); edit the \
             file by hand",
            path.display()
        );
    }
    let meta = MutationMeta {
        actor: Some("cli".to_owned()),
        source: VersionSource::Api,
        shared: gammity_config::SharedTag::default(),
    };
    let revision = store.revision().as_str().to_owned();
    store
        .apply_mutation_as(&meta, &revision, change)
        .map(|_| ())
        .map_err(|e| anyhow!("{e}"))
}

fn not_found(name: &str) -> MutationError {
    MutationError::rejected(
        404,
        "user_not_found",
        format!("user '{name}' does not exist"),
    )
}

/// Gives `name` a new random password (printed once) that must be changed at the next
/// login. The new hash is computed before the file is read.
pub fn reset_password(config: &Path, name: &str) -> Result<()> {
    let password = generate_password()?;
    let hash = Argon2::default()
        .hash_password(password.as_bytes())
        .map_err(|e| anyhow!("hashing failed: {e}"))?
        .to_string();
    let target = name.to_owned();
    edit(config, move |c| {
        let user = c
            .users
            .iter_mut()
            .find(|u| u.name == target)
            .ok_or_else(|| not_found(&target))?;
        user.password_hash = hash;
        // Stream users have no dashboard to change it in.
        user.must_change_password = user.role != Role::Stream;
        Ok(())
    })
    .context("resetting the password failed")?;
    let style = Style::detect();
    print!("{}", term::title(style, "gammity user reset-password"));
    print!(
        "{}",
        term::line(
            style,
            Level::Ok,
            &format!("Password of '{name}' reset in {}", config.display())
        )
    );
    println!();
    println!("New password of '{name}': {password}");
    println!("It is shown only once; it must be changed at the next login.");
    println!("\n  {}", docs::line(style, docs::USERS));
    Ok(())
}

/// Removes the two-factor authentication of `name`; the next login needs the password only
/// (and sets it up again when `auth.require_2fa` asks for it).
pub fn reset_2fa(config: &Path, name: &str) -> Result<()> {
    let target = name.to_owned();
    edit(config, move |c| {
        c.users
            .iter_mut()
            .find(|u| u.name == target)
            .ok_or_else(|| not_found(&target))?
            .totp = None;
        Ok(())
    })
    .context("resetting two-factor authentication failed")?;
    let style = Style::detect();
    print!("{}", term::title(style, "gammity user reset-2fa"));
    print!(
        "{}",
        term::line(
            style,
            Level::Ok,
            &format!("Two-factor authentication of '{name}' is off")
        )
    );
    println!(
        "    {}",
        style.dim("The next login needs the password only.")
    );
    println!("\n  {}", docs::line(style, docs::USERS));
    Ok(())
}
