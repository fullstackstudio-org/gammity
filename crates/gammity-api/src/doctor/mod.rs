//! Read-only diagnostics of the host, shared by `gammity doctor` and the Optimize page.
//!
//! [`net`] holds the network checks of `gammity doctor net`. Every check reads `/proc` and
//! `/sys` below an injectable root, so the same code runs against the real host and against a
//! fixture tree in tests. Nothing here ever writes a setting.

pub mod net;
