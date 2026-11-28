//! Password verification with argon2id, off the runtime threads.

use std::sync::{Arc, LazyLock};

use argon2::Argon2;
use argon2::password_hash::{PasswordVerifier, phc::PasswordHash};
use tokio::sync::Semaphore;

/// A valid argon2id hash (of a random, discarded password) that is verified when the user
/// name is unknown, so an unknown name costs as much time as a wrong password.
const DUMMY_HASH: &str = "$argon2id$v=19$m=19456,t=2,p=1$d0ZwXkR2fwK3m8bHB6UJxg$DxdZ98jucdLps3iiwYEbI8dfqu3rYpg/94DrKVP2D5M";

/// At most this many verifications run at once; each needs about 19 MiB.
const MAX_PARALLEL: usize = 4;

static PERMITS: LazyLock<Arc<Semaphore>> = LazyLock::new(|| Arc::new(Semaphore::new(MAX_PARALLEL)));

/// Verifies `password` against the PHC string `hash` on the blocking pool. With `hash` `None`
/// a dummy hash is verified and the result is always false. A malformed hash never matches.
pub async fn verify(password: String, hash: Option<String>) -> bool {
    let Ok(_permit) = PERMITS.clone().acquire_owned().await else {
        return false;
    };
    let known = hash.is_some();
    let hash = hash.unwrap_or_else(|| DUMMY_HASH.to_owned());
    let result = tokio::task::spawn_blocking(move || {
        PasswordHash::new(&hash).is_ok_and(|parsed| {
            Argon2::default()
                .verify_password(password.as_bytes(), &parsed)
                .is_ok()
        })
    })
    .await
    .unwrap_or(false);
    known && result
}

/// Hashes `password` with argon2id (OWASP defaults, random salt, same as
/// `gammity hash-password`) on the blocking pool; the PHC string, or `None` when hashing
/// failed. Shares the concurrency limit with [`verify`].
pub async fn hash(password: String) -> Option<String> {
    use argon2::password_hash::PasswordHasher;
    let _permit = PERMITS.clone().acquire_owned().await.ok()?;
    tokio::task::spawn_blocking(move || {
        Argon2::default()
            .hash_password(password.as_bytes())
            .ok()
            .map(|h| h.to_string())
    })
    .await
    .ok()
    .flatten()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn unknown_user_never_matches_and_garbage_hash_is_rejected() {
        assert!(!verify("x".into(), None).await);
        assert!(!verify("x".into(), Some("not a hash".into())).await);
    }

    #[tokio::test]
    async fn hash_produces_a_verifiable_argon2id_hash() {
        let h = hash("secret words".into()).await.expect("hash");
        assert!(h.starts_with("$argon2id$v=19$m=19456,t=2,p=1$"), "{h}");
        assert!(verify("secret words".into(), Some(h.clone())).await);
        assert!(!verify("other".into(), Some(h)).await);
    }
}
