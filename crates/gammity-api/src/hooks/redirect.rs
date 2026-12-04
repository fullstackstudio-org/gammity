//! `play.redirect`: where a balancer node sends a viewer, asked before the `302` (R3-5).
//!
//! Not built yet: this module only exists so that the task that builds it has a file of its
//! own. It serves `cluster.balancer.redirect`.

use tokio_util::sync::CancellationToken;

use crate::ApiState;

/// Starts the background work of this hook point (nothing yet).
pub fn start(_state: &ApiState, _cancel: CancellationToken) {}
