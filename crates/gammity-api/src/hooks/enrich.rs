//! `alert.enrich`: extra fields for an alert, asked in the sink worker of an exporter (R3-7).
//!
//! Not built yet: this module only exists so that the task that builds it has a file of its
//! own. It serves `monitoring.exporters[].enrich`.

use tokio_util::sync::CancellationToken;

use crate::ApiState;

/// Starts the background work of this hook point (nothing yet).
pub fn start(_state: &ApiState, _cancel: CancellationToken) {}
