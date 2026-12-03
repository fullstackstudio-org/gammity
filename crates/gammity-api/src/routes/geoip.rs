//! `GET /geoip`: the state of the country database (`settings.geoip`).

use axum::extract::State;
use axum::response::Response;

use crate::ApiState;
use crate::router::ok;

/// The database in use, where it came from, when it was built and fetched, and the last
/// error. Every dashboard role: it holds no address.
pub(crate) async fn get(State(api): State<ApiState>) -> Response {
    ok(&api, &api.geoip().status())
}
