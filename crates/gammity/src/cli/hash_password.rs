//! `gammity hash-password`: create an argon2id hash for the `users` section.

use std::io::{BufRead, IsTerminal};

use anyhow::{Result, anyhow, bail};
use argon2::{Argon2, password_hash::PasswordHasher};

/// Hash a password with argon2id (OWASP defaults: m=19456, t=2, p=1) and a random salt.
/// The result is a PHC string such as `$argon2id$v=19$m=19456,t=2,p=1$...`.
pub fn hash(password: &str) -> Result<String> {
    if password.is_empty() {
        bail!("een leeg wachtwoord is niet toegestaan");
    }
    let hash = Argon2::default()
        .hash_password(password.as_bytes())
        .map_err(|e| anyhow!("hashen mislukt: {e}"))?;
    Ok(hash.to_string())
}

/// Read the password from stdin (one line) when piped, or prompt twice on a terminal, then
/// print the hash to stdout.
pub fn run() -> Result<()> {
    let password = if std::io::stdin().is_terminal() {
        let first = rpassword::prompt_password("Wachtwoord: ")?;
        let second = rpassword::prompt_password("Herhaal wachtwoord: ")?;
        if first != second {
            bail!("de wachtwoorden zijn niet gelijk");
        }
        first
    } else {
        let mut line = String::new();
        std::io::stdin().lock().read_line(&mut line)?;
        line.trim_end_matches(['\n', '\r']).to_owned()
    };
    println!("{}", hash(&password)?);
    Ok(())
}

#[cfg(test)]
mod tests {
    use argon2::password_hash::{PasswordVerifier, phc::PasswordHash};

    use super::*;

    #[test]
    fn hash_is_argon2id_and_verifies() {
        let text = hash("correct horse battery").unwrap();
        assert!(
            text.starts_with("$argon2id$v=19$m=19456,t=2,p=1$"),
            "{text}"
        );
        let parsed = PasswordHash::new(&text).unwrap();
        assert!(
            Argon2::default()
                .verify_password(b"correct horse battery", &parsed)
                .is_ok()
        );
        assert!(
            Argon2::default()
                .verify_password(b"wrong", &parsed)
                .is_err()
        );
    }

    #[test]
    fn same_password_gets_different_salts() {
        assert_ne!(hash("same").unwrap(), hash("same").unwrap());
    }

    #[test]
    fn empty_password_is_refused() {
        assert!(hash("").is_err());
    }
}
