//! `GET /geoip`: the state of the GeoIP database of `settings.geoip` (path, type, build date,
//! loaded or failed). It never returns client addresses or countries.

use axum::extract::State;
use axum::response::Response;

use crate::ApiState;
use crate::router::ok;

/// `GET /geoip`.
pub(crate) async fn get(State(api): State<ApiState>) -> Response {
    ok(&api, &api.geoip().status())
}
