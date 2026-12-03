//! The shared SRT port: `GET /srt` (the listener, its addresses and the outputs on it). The
//! port is configured through `PUT /config` (`srt`, and `shared` on `srt` outputs).

use axum::extract::State;
use axum::response::Response;
use gammity_output::SrtSharedStatus;

use crate::ApiState;
use crate::dto::{SrtSharedOverview, SrtSharedRouteInfo};
use crate::router::ok;

/// The API view of the shared port's status.
#[must_use]
pub fn overview(status: &SrtSharedStatus) -> SrtSharedOverview {
    SrtSharedOverview {
        enabled: status.enabled,
        running: status.running,
        port: status.port,
        interface: status.interface.clone(),
        addresses: status.addresses.clone(),
        error: status.error.clone(),
        default_stream: status.default_stream.clone(),
        routes: status
            .routes
            .iter()
            .map(|r| SrtSharedRouteInfo {
                name: r.name.clone(),
                stream: r.stream.clone(),
                output: r.output.clone(),
                passphrase: r.passphrase,
                peers: r.peers,
            })
            .collect(),
        not_found: status.not_found,
    }
}

/// `GET /srt`.
pub(crate) async fn get(State(api): State<ApiState>) -> Response {
    let mut status = api
        .hub()
        .srt_shared()
        .map(gammity_output::SrtSharedPort::status)
        .unwrap_or_default();
    if status.port == 0 {
        // Not set up yet: show the configured port.
        status.port = api.config().config().srt.port;
    }
    ok(&api, &overview(&status))
}
