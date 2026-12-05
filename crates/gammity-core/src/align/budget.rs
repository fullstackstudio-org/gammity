//! The memory budget of a server: one cap over the playout buffers of all its aligned streams.
//!
//! The wiring makes one [`AlignBudget`] per process (`settings.align.memory_mb`) and hands a
//! clone to every aligned stream through its [`super::AlignConfig`]. A [`Playout`](super::Playout)
//! holds a [`Lease`] on it and reports the bytes it holds; a buffer that would grow past the
//! cap (and past the share it needs to play with its floor) is refused and plays with its
//! floor until memory is free again (state `no_memory`).

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

#[derive(Debug)]
struct Inner {
    /// The cap in bytes.
    cap: AtomicUsize,
    /// Bytes held by all leases.
    used: AtomicUsize,
}

/// A cap on the bytes all playout buffers of a server hold. Cheap to clone; all clones are the
/// same budget.
#[derive(Debug, Clone)]
pub struct AlignBudget(Arc<Inner>);

impl PartialEq for AlignBudget {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}

impl Eq for AlignBudget {}

impl AlignBudget {
    /// A budget of `cap` bytes.
    #[must_use]
    pub fn new(cap: usize) -> Self {
        Self(Arc::new(Inner {
            cap: AtomicUsize::new(cap),
            used: AtomicUsize::new(0),
        }))
    }

    /// A budget of `mb` megabytes (`settings.align.memory_mb`).
    #[must_use]
    pub fn from_mb(mb: u32) -> Self {
        Self::new(Self::mb_to_bytes(mb))
    }

    /// Megabytes (2^20 bytes) as bytes, saturating.
    #[must_use]
    pub fn mb_to_bytes(mb: u32) -> usize {
        usize::try_from(u64::from(mb) << 20).unwrap_or(usize::MAX)
    }

    /// A new cap; it applies to growth from now on (buffers that hold more shrink on their
    /// own steps, none is cut).
    pub fn set_cap(&self, cap: usize) {
        self.0.cap.store(cap, Ordering::Relaxed);
    }

    /// The cap in bytes.
    #[must_use]
    pub fn cap(&self) -> usize {
        self.0.cap.load(Ordering::Relaxed)
    }

    /// The bytes held now by all buffers.
    #[must_use]
    pub fn used(&self) -> usize {
        self.0.used.load(Ordering::Relaxed)
    }

    /// A lease that holds nothing yet.
    #[must_use]
    pub(crate) fn lease(&self) -> Lease {
        Lease {
            budget: self.clone(),
            held: 0,
        }
    }
}

/// What one buffer holds of an [`AlignBudget`]; released when it is dropped.
#[derive(Debug)]
pub(crate) struct Lease {
    budget: AlignBudget,
    held: usize,
}

impl Lease {
    /// Whether the budget is `budget` (the same one).
    pub(crate) fn is_of(&self, budget: &AlignBudget) -> bool {
        self.budget == *budget
    }

    /// Reports that the buffer holds `bytes`. Shrinking always succeeds. Growing succeeds
    /// while the sum stays within the cap, or while `bytes` stays within `allowance` (what
    /// the buffer needs to play with its floor: that much is always granted). On `false` the
    /// lease keeps what it held.
    pub(crate) fn try_set(&mut self, bytes: usize, allowance: usize) -> bool {
        if bytes > self.held {
            let delta = bytes - self.held;
            let cap = self.budget.cap();
            let granted = self
                .budget
                .0
                .used
                .try_update(Ordering::AcqRel, Ordering::Acquire, |used| {
                    (used.saturating_add(delta) <= cap || bytes <= allowance)
                        .then_some(used.saturating_add(delta))
                })
                .is_ok();
            if !granted {
                return false;
            }
        } else {
            self.budget
                .0
                .used
                .fetch_sub(self.held - bytes, Ordering::AcqRel);
        }
        self.held = bytes;
        true
    }

    /// Sets what is held to `bytes` whatever the cap says (the buffer holds it already).
    pub(crate) fn set(&mut self, bytes: usize) {
        if bytes >= self.held {
            self.budget
                .0
                .used
                .fetch_add(bytes - self.held, Ordering::AcqRel);
        } else {
            self.budget
                .0
                .used
                .fetch_sub(self.held - bytes, Ordering::AcqRel);
        }
        self.held = bytes;
    }

    /// Bytes the others hold fewer than the cap: what this buffer could grow by (plus what it
    /// holds already).
    pub(crate) fn headroom(&self) -> usize {
        let others = self.budget.used().saturating_sub(self.held);
        self.budget.cap().saturating_sub(others)
    }
}

impl Drop for Lease {
    fn drop(&mut self) {
        self.budget.0.used.fetch_sub(self.held, Ordering::AcqRel);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn leases_share_the_cap() {
        let b = AlignBudget::new(100);
        let (mut x, mut y) = (b.lease(), b.lease());
        assert!(x.try_set(70, 0));
        assert!(!y.try_set(40, 0));
        assert_eq!(b.used(), 70);
        assert!(y.try_set(30, 0));
        assert_eq!(b.used(), 100);
        // Shrinking frees room for the other.
        assert!(x.try_set(50, 0));
        assert!(y.try_set(50, 0));
        assert_eq!(b.used(), 100);
    }

    #[test]
    fn the_allowance_is_granted_beyond_the_cap() {
        let b = AlignBudget::new(10);
        let mut x = b.lease();
        assert!(x.try_set(8, 0));
        let mut y = b.lease();
        assert!(!y.try_set(5, 4));
        assert!(y.try_set(4, 4));
        assert_eq!(b.used(), 12);
        assert_eq!(y.headroom(), 2);
    }

    #[test]
    fn a_dropped_lease_gives_its_bytes_back() {
        let b = AlignBudget::new(100);
        let mut x = b.lease();
        x.set(60);
        assert_eq!(b.used(), 60);
        drop(x);
        assert_eq!(b.used(), 0);
    }

    #[test]
    fn a_lowered_cap_stops_growth_only() {
        let b = AlignBudget::new(100);
        let mut x = b.lease();
        assert!(x.try_set(80, 0));
        b.set_cap(50);
        assert_eq!(b.used(), 80);
        assert!(!x.try_set(81, 0));
        assert!(x.try_set(60, 0));
    }
}
