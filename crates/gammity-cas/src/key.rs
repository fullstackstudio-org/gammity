//! Key slots: where key providers (a fixed BISS key, a softcam) put control words and the
//! descramble stage reads them, without locks.

use std::fmt;
use std::sync::Arc;
use std::time::Instant;

use arc_swap::ArcSwapOption;
use gammity_core::stream::stages::{EcmStream, EmmStream, ProgramPlan};
use gammity_csa::KeyPair;

/// The keys of a slot at one moment.
pub struct KeyState {
    /// Even and odd key; a missing half means packets of that parity have no key.
    pub keys: KeyPair,
    /// Increases with every change of either half (the first keys have `seq` 1).
    pub seq: u64,
    /// When the keys were last changed.
    pub since: Instant,
    /// Where the keys come from: an opaque identity of the softcam connection and ECM PID
    /// that delivered them (`None`: a fixed key or an unknown source). A changed half from the
    /// source of an already verified key is trusted provisionally (lead decision 6).
    pub source: Option<u64>,
}

impl fmt::Debug for KeyState {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        // `KeyPair`'s own Debug shows no key bytes either.
        f.debug_struct("KeyState")
            .field("keys", &self.keys)
            .field("seq", &self.seq)
            .field("source", &self.source)
            .finish_non_exhaustive()
    }
}

/// One key slot (one per ECM stream, or one for a fixed BISS key). Writers replace the whole
/// [`KeyState`]; the stage loads it once per batch. Cloning shares the slot.
#[derive(Clone, Default)]
pub struct KeySlot(Arc<ArcSwapOption<KeyState>>);

impl fmt::Debug for KeySlot {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let seq = self.0.load().as_ref().map(|s| s.seq);
        f.debug_struct("KeySlot").field("seq", &seq).finish()
    }
}

impl KeySlot {
    /// An empty slot (no keys yet).
    pub fn new() -> Self {
        Self::default()
    }

    /// A slot holding `keys`.
    pub fn with_keys(keys: KeyPair) -> Self {
        let slot = Self::new();
        slot.set(keys);
        slot
    }

    /// Takes new keys (CAS-AD-5) from an unknown source. A half that is missing in `keys`
    /// keeps the current one; when neither half differs from what the slot holds, nothing
    /// changes (no new `seq`).
    pub fn set(&self, keys: KeyPair) {
        self.store(keys, None);
    }

    /// Like [`KeySlot::set`], with the identity of the source that delivered the keys (see
    /// [`KeyState::source`]). Keys that equal the current ones change nothing, also not the
    /// source.
    pub fn set_from(&self, keys: KeyPair, source: u64) {
        self.store(keys, Some(source));
    }

    #[allow(clippy::needless_pass_by_value)] // keys are moved in on every path but one
    fn store(&self, keys: KeyPair, source: Option<u64>) {
        let current = self.0.load_full();
        let (even, odd, seq) = match current.as_deref() {
            Some(cur) => {
                let KeyPair { even, odd } = keys;
                let even = even.or_else(|| cur.keys.even.clone());
                let odd = odd.or_else(|| cur.keys.odd.clone());
                if even == cur.keys.even && odd == cur.keys.odd {
                    return;
                }
                (even, odd, cur.seq + 1)
            }
            None => (keys.even, keys.odd, 1),
        };
        self.0.store(Some(Arc::new(KeyState {
            keys: KeyPair { even, odd },
            seq,
            since: Instant::now(),
            source,
        })));
    }

    /// Removes the keys (packets count as missing a key until new ones arrive).
    pub fn clear(&self) {
        self.0.store(None);
    }

    /// The current keys, if any. Lock-free (one atomic reference count).
    pub fn load(&self) -> Option<Arc<KeyState>> {
        self.0.load_full()
    }

    /// Whether both handles are the same slot.
    pub fn same(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}

/// Which key slot descrambles which packets, for one program plan.
#[derive(Debug, Clone, Default)]
pub struct KeyRouting {
    /// Slot for scrambled packets on a PID without an own entry (a BISS key: everything).
    pub default: Option<KeySlot>,
    /// Slots per input elementary-stream PID.
    pub per_pid: Vec<(u16, KeySlot)>,
}

/// Where the descramble stage gets its keys: a fixed BISS key, or a softcam.
///
/// Called from the packet path only when the program plan changes ([`KeyProvider::routing`]),
/// when the input goes on air ([`KeyProvider::on_activate`]), for a new ECM or EMM
/// ([`KeyProvider::on_ecm`], [`KeyProvider::on_emm`]) and when a key turns out to be wrong
/// ([`KeyProvider::on_bad_key`]). Implementations must never block: hand work to a task with
/// `try_send`.
pub trait KeyProvider: Send + Sync + fmt::Debug + 'static {
    /// The slots for the program described by `plan` (`None`, or a plan without CA data: the
    /// PMT, or its CA data, is not known yet).
    fn routing(&self, plan: Option<&ProgramPlan>) -> KeyRouting;

    /// The input went on air (start, or an input switch to it).
    fn on_activate(&self) {}

    /// The input left the air (an input switch away from it, or the stage stops using it).
    fn on_deactivate(&self) {}

    /// Whether the stage should assemble ECM sections for [`KeyProvider::on_ecm`].
    fn wants_ecm(&self) -> bool {
        false
    }

    /// An ECM section with new content arrived on `ecm.pid`.
    fn on_ecm(&self, _ecm: &EcmStream, _section: &[u8]) {}

    /// Whether the stage should assemble EMM sections for [`KeyProvider::on_emm`].
    fn wants_emm(&self) -> bool {
        false
    }

    /// An EMM section (table id 0x82..0x8F) with new content arrived on `emm.pid`.
    fn on_emm(&self, _emm: &EmmStream, _section: &[u8]) {}

    /// The keys of `slot` do not descramble the stream (CAS-AD-5 check failed ten times).
    fn on_bad_key(&self, _slot: &KeySlot) {}
}

/// A provider with one fixed key for every scrambled packet (BISS).
#[derive(Debug, Clone)]
pub struct FixedKey {
    slot: KeySlot,
}

impl FixedKey {
    /// A provider that always uses `keys`.
    pub fn new(keys: KeyPair) -> Self {
        Self {
            slot: KeySlot::with_keys(keys),
        }
    }

    /// A provider without a key (a key that could not be parsed or resolved): every scrambled
    /// packet counts as missing a key.
    pub fn none() -> Self {
        Self {
            slot: KeySlot::new(),
        }
    }

    /// The slot.
    pub fn slot(&self) -> &KeySlot {
        &self.slot
    }
}

impl KeyProvider for FixedKey {
    fn routing(&self, _plan: Option<&ProgramPlan>) -> KeyRouting {
        KeyRouting {
            default: Some(self.slot.clone()),
            per_pid: Vec::new(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gammity_csa::Key;

    #[test]
    fn set_counts_only_real_changes() {
        let a = Key::new([1; 8]);
        let b = Key::new([2; 8]);
        let slot = KeySlot::new();
        assert!(slot.load().is_none());
        slot.set(KeyPair::new(a.clone(), Key::new([2; 8])));
        assert_eq!(slot.load().unwrap().seq, 1);
        slot.set(KeyPair::new(a.clone(), b));
        assert_eq!(slot.load().unwrap().seq, 1, "same keys are no change");
        // Only the odd half arrives: even stays.
        slot.set(KeyPair {
            even: None,
            odd: Some(a.clone()),
        });
        let s = slot.load().unwrap();
        assert_eq!(s.seq, 2);
        assert_eq!(s.keys.even, Some(a.clone()));
        assert_eq!(s.keys.odd, Some(a));
        assert!(!format!("{slot:?}").contains("01"));
        slot.clear();
        assert!(slot.load().is_none());
    }
}
