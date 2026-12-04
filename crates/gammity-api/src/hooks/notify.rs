//! The notify class of hooks (AD-H17, AD-H20 of the hooks plan, rounds 2 and 3): events that
//! happened, handed off without blocking, kept in the endpoint's spool ([`super::spool`]),
//! delivered in ordered batches with [`super::CallOpts::notify`] and retried until
//! acknowledged.
//!
//! Filled in by the notify engine task; the API state already holds the registry.

/// The notify deliveries of the running config, one per notify endpoint. Empty until the
/// notify engine is built.
#[derive(Debug, Default)]
pub struct NotifyRegistry {}
