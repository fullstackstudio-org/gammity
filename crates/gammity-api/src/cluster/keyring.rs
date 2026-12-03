//! The cluster key ring: the secrets an automatic rotation made (see [`super::rotation`]),
//! kept in gammity's own state, `<data_dir>/cluster/keyring.json` (mode 0600, written
//! atomically), never in the config file.
//!
//! `cluster.secret` in the config is the *bootstrap* secret: the one a cluster starts with
//! (typed, generated, or handed over by a join code). The ring remembers the SHA-256 of the
//! bootstrap it grew from. Precedence:
//!
//! - No ring: the config's secrets are used as written (`secret`, and the deprecated
//!   `previous_secret` / `next_secret` of a rotation by hand).
//! - A ring whose bootstrap is the config's secret: the ring wins (`current` signs,
//!   `previous` is accepted until its grace period ends, `next` is accepted). The config's
//!   `previous_secret` / `next_secret` fill a slot the ring leaves empty.
//! - A ring whose bootstrap is *not* the config's secret: the operator changed
//!   `cluster.secret` (by hand or through a re-join). That is an override: the ring is dropped
//!   and the config's secret starts a fresh epoch, so a manual change always works.
//!
//! Each secret has an *epoch*: 0 for the config's secret, otherwise the Unix ms at which the
//! rotating node generated it. Epochs only grow, which is how a node that was away recognises
//! a newer key at another node and fetches it.

use std::fmt;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, PoisonError};

use serde::{Deserialize, Serialize};
use zeroize::Zeroizing;

use crate::auth::crypto::{ct_eq, sha256_hex};
use crate::peer::auth::Secrets;

/// Serde for a secret held in a [`Zeroizing`] string.
mod zs {
    use serde::{Deserialize, Deserializer, Serializer};
    use zeroize::Zeroizing;

    pub fn serialize<S: Serializer>(v: &Zeroizing<String>, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(v)
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(d: D) -> Result<Zeroizing<String>, D::Error> {
        String::deserialize(d).map(Zeroizing::new)
    }
}

/// A secret with its epoch.
#[derive(Clone, Serialize, Deserialize)]
pub struct Held {
    /// The secret (256 random bits, URL-safe base64).
    #[serde(with = "zs")]
    pub secret: Zeroizing<String>,
    /// Its epoch.
    pub epoch: u64,
}

/// The secret before the last rotation, accepted until `until_ms`.
#[derive(Clone, Serialize, Deserialize)]
pub struct Retiring {
    /// The secret.
    #[serde(with = "zs")]
    pub secret: Zeroizing<String>,
    /// Its epoch.
    pub epoch: u64,
    /// Unix ms after which it is dropped (the end of the grace period).
    pub until_ms: u64,
}

impl fmt::Debug for Held {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Held(epoch {}, ***)", self.epoch)
    }
}

impl fmt::Debug for Retiring {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "Retiring(epoch {}, until {}, ***)",
            self.epoch, self.until_ms
        )
    }
}

/// The content of `keyring.json`.
#[derive(Clone, Serialize, Deserialize)]
pub struct KeyFile {
    /// SHA-256 (hex) of the resolved `cluster.secret` this ring grew from.
    pub bootstrap: String,
    /// The secret this node signs with.
    pub current: Held,
    /// The secret before the last rotation (accepted during the grace period).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub previous: Option<Retiring>,
    /// The secret of a rotation under way (accepted, not used for signing yet).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub next: Option<Held>,
}

impl fmt::Debug for KeyFile {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("KeyFile")
            .field("epoch", &self.current.epoch)
            .field("previous", &self.previous.as_ref().map(|p| p.epoch))
            .field("next", &self.next.as_ref().map(|n| n.epoch))
            .finish_non_exhaustive()
    }
}

/// The SHA-256 of a secret, hex.
#[must_use]
pub fn hash(secret: &str) -> String {
    sha256_hex(secret.as_bytes())
}

fn same_hash(secret: &str, h: &str) -> bool {
    ct_eq(hash(secret).as_bytes(), h.as_bytes())
}

/// Why a step on the ring was refused (safe to show and log: never a secret).
pub type StepError = String;

impl KeyFile {
    /// A ring that starts from the config's secret (epoch 0).
    #[must_use]
    pub fn bootstrap(config_secret: &str) -> Self {
        Self {
            bootstrap: hash(config_secret),
            current: Held {
                secret: Zeroizing::new(config_secret.to_owned()),
                epoch: 0,
            },
            previous: None,
            next: None,
        }
    }

    /// Whether this ring grew from the config secret `config_secret`.
    #[must_use]
    pub fn grew_from(&self, config_secret: &str) -> bool {
        same_hash(config_secret, &self.bootstrap)
    }

    /// Step 1 of a rotation: accept `secret` of `epoch` as the next secret. Idempotent;
    /// `Ok(true)` when the ring changed.
    pub fn offer(&mut self, epoch: u64, secret: &str) -> Result<bool, StepError> {
        if self.current.epoch == epoch {
            return if same_hash(secret, &hash(&self.current.secret)) {
                Ok(false)
            } else {
                Err("another key of this epoch is in use here".to_owned())
            };
        }
        if self.current.epoch > epoch {
            return Err("this node already uses a newer key".to_owned());
        }
        if let Some(next) = &self.next {
            if next.epoch == epoch {
                return if same_hash(secret, &hash(&next.secret)) {
                    Ok(false)
                } else {
                    Err("another key of this epoch was offered before".to_owned())
                };
            }
            if next.epoch > epoch {
                return Err("a newer rotation is under way here".to_owned());
            }
        }
        // A newer offer replaces an older one that never switched (a rotation that was lost
        // with its controller).
        self.next = Some(Held {
            secret: Zeroizing::new(secret.to_owned()),
            epoch,
        });
        Ok(true)
    }

    /// Step 2 of a rotation: sign with the next secret of `epoch` (SHA-256 `h`); the old one
    /// stays accepted until `until_ms`, or is dropped at once when that is `None` (the old key
    /// may have leaked). Idempotent.
    pub fn switch(
        &mut self,
        epoch: u64,
        h: &str,
        until_ms: Option<u64>,
    ) -> Result<bool, StepError> {
        if self.current.epoch == epoch {
            return if same_hash(&self.current.secret, h) {
                Ok(false)
            } else {
                Err("another key of this epoch is in use here".to_owned())
            };
        }
        if self.current.epoch > epoch {
            return Err("this node already uses a newer key".to_owned());
        }
        match &self.next {
            Some(n) if n.epoch == epoch && same_hash(&n.secret, h) => {}
            _ => return Err("this node has not accepted the new key".to_owned()),
        }
        let Some(next) = self.next.take() else {
            return Err("this node has not accepted the new key".to_owned());
        };
        let old = std::mem::replace(&mut self.current, next);
        self.previous = until_ms.map(|until_ms| Retiring {
            secret: old.secret.clone(),
            epoch: old.epoch,
            until_ms,
        });
        Ok(true)
    }

    /// Catching up: a node that was away takes the newer `current` of another node, with that
    /// node's `previous` (the deadline of the grace period is the cluster's, not a new one).
    /// Refused unless `current` is newer than what this node signs with.
    pub fn install(
        &mut self,
        current: Held,
        previous: Option<Retiring>,
    ) -> Result<bool, StepError> {
        if current.epoch <= self.current.epoch {
            return Ok(false);
        }
        if self.next.as_ref().is_some_and(|n| n.epoch <= current.epoch) {
            self.next = None;
        }
        self.current = current;
        self.previous = previous.filter(|p| p.epoch < self.current.epoch);
        Ok(true)
    }

    /// Drops the previous secret once its grace period is over. `true` when it did.
    pub fn expire(&mut self, now_ms: u64) -> bool {
        if self.previous.as_ref().is_some_and(|p| p.until_ms <= now_ms) {
            self.previous = None;
            return true;
        }
        false
    }
}

/// The config's secrets, resolved (an `${env:NAME}` is read).
pub struct ConfigSecrets {
    /// `cluster.secret`.
    pub secret: Zeroizing<String>,
    /// `cluster.previous_secret` (deprecated).
    pub previous: Option<Zeroizing<String>>,
    /// `cluster.next_secret` (deprecated).
    pub next: Option<Zeroizing<String>>,
}

impl fmt::Debug for ConfigSecrets {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("ConfigSecrets(***)")
    }
}

/// The secrets in use: what signs, what is accepted, and their epochs.
pub struct Effective {
    /// Signs.
    pub current: Zeroizing<String>,
    /// Accepted (the grace period of the last rotation, or the config's `previous_secret`).
    pub previous: Option<Zeroizing<String>>,
    /// Accepted (a rotation under way, or the config's `next_secret`).
    pub next: Option<Zeroizing<String>>,
    /// The epoch of `current` (0: the config's secret).
    pub epoch: u64,
}

impl fmt::Debug for Effective {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Effective(epoch {}, ***)", self.epoch)
    }
}

impl Effective {
    /// The secrets as the key derivation takes them.
    #[must_use]
    pub fn secrets(&self) -> Secrets<'_> {
        Secrets {
            current: self.current.as_bytes(),
            previous: self.previous.as_ref().map(|p| p.as_bytes()),
            next: self.next.as_ref().map(|n| n.as_bytes()),
        }
    }

    /// The hashes of the three slots: equal fingerprints mean equal keys.
    #[must_use]
    pub fn fingerprint(&self) -> [String; 3] {
        let h = |s: Option<&Zeroizing<String>>| s.map(|s| hash(s)).unwrap_or_default();
        [
            hash(&self.current),
            h(self.previous.as_ref()),
            h(self.next.as_ref()),
        ]
    }
}

/// What the ring and the config give together at `now_ms`. The second value is `true` when
/// the ring is overridden by a changed config secret (the caller drops it).
#[must_use]
pub fn effective(config: &ConfigSecrets, ring: Option<&KeyFile>, now_ms: u64) -> (Effective, bool) {
    let from_config = || Effective {
        current: config.secret.clone(),
        previous: config.previous.clone(),
        next: config.next.clone(),
        epoch: 0,
    };
    let Some(ring) = ring else {
        return (from_config(), false);
    };
    if !ring.grew_from(&config.secret) {
        return (from_config(), true);
    }
    let previous = ring
        .previous
        .as_ref()
        .filter(|p| p.until_ms > now_ms)
        .map(|p| p.secret.clone())
        .or_else(|| config.previous.clone());
    let next = ring
        .next
        .as_ref()
        .map(|n| n.secret.clone())
        .or_else(|| config.next.clone());
    (
        Effective {
            current: ring.current.secret.clone(),
            previous,
            next,
            epoch: ring.current.epoch,
        },
        false,
    )
}

/// The ring of this node, in memory and in `keyring.json`.
pub struct Keyring {
    path: PathBuf,
    file: Mutex<Option<KeyFile>>,
}

impl fmt::Debug for Keyring {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Keyring({})", self.path.display())
    }
}

impl Keyring {
    /// The ring kept under `data_dir` (none when the file is absent or unreadable; an
    /// unreadable file is logged and left for the operator to look at).
    #[must_use]
    pub fn load(data_dir: &Path) -> Self {
        let path = data_dir.join("cluster").join("keyring.json");
        let file = match std::fs::read(&path) {
            Ok(bytes) => match serde_json::from_slice::<KeyFile>(&bytes) {
                Ok(f) => Some(f),
                Err(e) => {
                    tracing::error!(file = %path.display(), "the cluster key ring cannot be read, the config's cluster.secret is used: {e}");
                    None
                }
            },
            Err(_) => None,
        };
        Self {
            path,
            file: Mutex::new(file),
        }
    }

    /// A copy of the ring.
    #[must_use]
    pub fn get(&self) -> Option<KeyFile> {
        self.file
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// Changes the ring with `f` (given the ring, or a fresh one from `config_secret` when
    /// there is none): written to disk first, then kept. `Ok(true)` when it changed.
    pub fn update(
        &self,
        config_secret: &str,
        f: impl FnOnce(&mut KeyFile) -> Result<bool, StepError>,
    ) -> Result<bool, StepError> {
        let mut guard = self.file.lock().unwrap_or_else(PoisonError::into_inner);
        let mut ring = match guard.as_ref() {
            Some(r) if r.grew_from(config_secret) => r.clone(),
            _ => KeyFile::bootstrap(config_secret),
        };
        if !f(&mut ring)? {
            return Ok(false);
        }
        let bytes = Zeroizing::new(serde_json::to_vec_pretty(&ring).map_err(|e| e.to_string())?);
        crate::pairing::store::write_private(&self.path, &bytes).map_err(|e| {
            format!(
                "the cluster key ring cannot be written ({}): {e}",
                self.path.display()
            )
        })?;
        *guard = Some(ring);
        Ok(true)
    }

    /// Drops the ring (the config's secret was changed: an override).
    pub fn clear(&self) {
        let mut guard = self.file.lock().unwrap_or_else(PoisonError::into_inner);
        if (guard.take().is_some() || self.path.exists())
            && let Err(e) = std::fs::remove_file(&self.path)
            && e.kind() != std::io::ErrorKind::NotFound
        {
            tracing::warn!(file = %self.path.display(), "cannot remove the old cluster key ring: {e}");
        }
    }

    /// The path of the file.
    #[must_use]
    pub fn path(&self) -> &Path {
        &self.path
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    const S0: &str = "bootstrap-secret-0123456789abcdef-0123";
    const S1: &str = "rotated-secret-one-0123456789abcdef-01";
    const S2: &str = "rotated-secret-two-0123456789abcdef-01";

    fn config(secret: &str) -> ConfigSecrets {
        ConfigSecrets {
            secret: Zeroizing::new(secret.to_owned()),
            previous: None,
            next: None,
        }
    }

    #[test]
    fn offer_and_switch_are_idempotent_and_ordered() {
        let mut r = KeyFile::bootstrap(S0);
        let h1 = hash(S1);
        assert!(r.switch(10, &h1, Some(100)).is_err(), "switch before offer");
        assert!(r.offer(10, S1).unwrap());
        assert!(!r.offer(10, S1).unwrap());
        assert!(r.offer(10, S2).is_err(), "another key for the same epoch");
        assert!(r.switch(10, &hash(S2), Some(100)).is_err(), "wrong hash");
        assert!(r.switch(10, &h1, Some(100)).unwrap());
        assert!(!r.switch(10, &h1, Some(100)).unwrap());
        assert_eq!(&*r.current.secret, S1);
        assert_eq!(r.current.epoch, 10);
        let p = r.previous.as_ref().unwrap();
        assert_eq!((p.secret.as_str(), p.epoch, p.until_ms), (S0, 0, 100));
        // A late offer of the same rotation after the switch is fine; an older one is not.
        assert!(!r.offer(10, S1).unwrap());
        assert!(r.offer(5, S2).is_err());
    }

    #[test]
    fn a_newer_offer_replaces_a_lost_one() {
        let mut r = KeyFile::bootstrap(S0);
        r.offer(10, S1).unwrap();
        assert!(r.offer(20, S2).unwrap());
        assert_eq!(r.next.as_ref().unwrap().epoch, 20);
        assert!(r.offer(10, S1).is_err(), "the older one is stale now");
    }

    #[test]
    fn revoking_drops_the_old_key_at_once() {
        let mut r = KeyFile::bootstrap(S0);
        r.offer(10, S1).unwrap();
        r.switch(10, &hash(S1), None).unwrap();
        assert!(r.previous.is_none());
    }

    #[test]
    fn the_grace_period_ends() {
        let mut r = KeyFile::bootstrap(S0);
        r.offer(10, S1).unwrap();
        r.switch(10, &hash(S1), Some(100)).unwrap();
        let (e, _) = effective(&config(S0), Some(&r), 99);
        assert!(e.previous.is_some());
        let (e, _) = effective(&config(S0), Some(&r), 100);
        assert!(
            e.previous.is_none(),
            "expired keys are not accepted even before expire()"
        );
        assert!(!r.expire(99));
        assert!(r.expire(100));
        assert!(r.previous.is_none());
    }

    #[test]
    fn catching_up_takes_only_newer_keys() {
        let mut r = KeyFile::bootstrap(S0);
        let current = Held {
            secret: Zeroizing::new(S1.to_owned()),
            epoch: 10,
        };
        let previous = Retiring {
            secret: Zeroizing::new(S0.to_owned()),
            epoch: 0,
            until_ms: 500,
        };
        assert!(r.install(current.clone(), Some(previous.clone())).unwrap());
        assert_eq!(r.current.epoch, 10);
        assert_eq!(r.previous.as_ref().unwrap().until_ms, 500);
        assert!(!r.install(current, Some(previous)).unwrap(), "not newer");
    }

    #[test]
    fn precedence_config_ring_and_override() {
        // No ring: the config.
        let (e, over) = effective(&config(S0), None, 0);
        assert_eq!((e.current.as_str(), e.epoch, over), (S0, 0, false));
        // A ring that grew from the config's secret wins.
        let mut r = KeyFile::bootstrap(S0);
        r.offer(10, S1).unwrap();
        r.switch(10, &hash(S1), Some(1000)).unwrap();
        let (e, over) = effective(&config(S0), Some(&r), 0);
        assert_eq!((e.current.as_str(), e.epoch, over), (S1, 10, false));
        assert_eq!(e.previous.as_deref().map(String::as_str), Some(S0));
        // A changed config secret is an override: a fresh epoch from the config.
        let (e, over) = effective(&config(S2), Some(&r), 0);
        assert_eq!((e.current.as_str(), e.epoch, over), (S2, 0, true));
    }

    #[test]
    fn the_file_is_private_and_survives_a_restart() {
        let dir = std::env::temp_dir().join(format!(
            "gammity-keyring-{}-{}",
            std::process::id(),
            crate::auth::crypto::random_hex(4).unwrap()
        ));
        let k = Keyring::load(&dir);
        assert!(k.get().is_none());
        k.update(S0, |r| r.offer(10, S1)).unwrap();
        let again = Keyring::load(&dir);
        assert_eq!(again.get().unwrap().next.unwrap().epoch, 10);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(again.path())
                .unwrap()
                .permissions()
                .mode();
            assert_eq!(mode & 0o777, 0o600);
        }
        // An update against another config secret starts from that one (override).
        again.update(S2, |r| r.offer(20, S1)).unwrap();
        assert!(again.get().unwrap().grew_from(S2));
        again.clear();
        assert!(Keyring::load(&dir).get().is_none());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
