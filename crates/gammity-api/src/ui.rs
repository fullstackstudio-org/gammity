//! Embedded single-page UI: static assets with ETag and cache headers, SPA fallback.

use axum::{
    body::Body,
    http::{HeaderMap, HeaderValue, Method, StatusCode, header},
    response::Response,
};
use rust_embed::RustEmbed;

/// The built UI (`ui/dist`). In debug builds files are read from disk.
#[derive(RustEmbed)]
#[folder = "../../ui/dist/"]
struct Assets;

const INDEX: &str = "index.html";
const IMMUTABLE: &str = "public, max-age=31536000, immutable";
const NO_CACHE: &str = "no-cache";
/// Strict CSP: only own scripts (no inline scripts), own styles (the UI sets some style
/// attributes), same-origin API and WebSocket. `media-src` and `worker-src` allow `blob:` for the
/// players (mpegts.js and hls.js hand Media Source Extensions a `blob:` URL and mpegts.js runs
/// its demuxer in a worker made from a blob); without them a `<video>` fed by the player is
/// refused ("Media load rejected by URL safety check") and nothing plays.
const CSP: &str = "default-src 'self'; script-src 'self'; style-src 'self' 'unsafe-inline'; \
img-src 'self' data: blob:; media-src 'self' blob:; worker-src 'self' blob:; connect-src 'self'; \
object-src 'none'; base-uri 'none'; form-action 'self'; frame-ancestors 'none'";

/// The CSP of the dashboard for `config`: [`CSP`], plus the origins of `ui.servers` (and their
/// WebSocket form) in `connect-src` so the server switcher can reach them, the origins of the
/// `http(s)://` stream pictures in `img-src`, and the origins of the listeners with the `play`
/// role on `host` (the host the dashboard was asked for, from the `Host` header) in
/// `connect-src`, `media-src` and `img-src`. The dashboard's players (archive, live) and
/// pictures address a play listener on another port exactly that way (`playBase` in the UI);
/// without it the browser refuses them ("Media load rejected by URL safety check"). Nothing
/// else is opened.
#[must_use]
pub fn csp_for(config: &gammity_config::model::Config, host: Option<&str>) -> String {
    fn origin(url: &str) -> Option<String> {
        let (scheme, rest) = url.split_once("://")?;
        if scheme != "http" && scheme != "https" {
            return None;
        }
        let authority = rest.split(['/', '?', '#']).next()?;
        let host = authority.rsplit_once('@').map_or(authority, |(_, h)| h);
        // Only plain host[:port] characters: nothing that could end the directive.
        let ok = !host.is_empty()
            && host
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | ':' | '[' | ']'));
        ok.then(|| format!("{scheme}://{}", host.to_ascii_lowercase()))
    }
    let mut connect: Vec<String> = Vec::new();
    for server in &config.ui.servers {
        if let Some(o) = origin(&server.url) {
            let ws = o.replacen("http", "ws", 1);
            for v in [o, ws] {
                if !connect.contains(&v) {
                    connect.push(v);
                }
            }
        }
    }
    let play = play_origins(config, host);
    for o in &play {
        if !connect.contains(o) {
            connect.push(o.clone());
        }
    }
    let mut img: Vec<String> = Vec::new();
    for o in config
        .streams
        .iter()
        .filter_map(|s| s.image.as_deref())
        .filter_map(origin)
        .chain(connect.iter().filter(|o| o.starts_with("http")).cloned())
    {
        if !img.contains(&o) && img.len() < 64 {
            img.push(o);
        }
    }
    if connect.is_empty() && img.is_empty() {
        return CSP.to_owned();
    }
    let mut csp = CSP.replacen(
        "connect-src 'self'",
        &format!("connect-src 'self' {}", connect.join(" ")),
        1,
    );
    if !play.is_empty() {
        csp = csp.replacen(
            "media-src 'self' blob:",
            &format!("media-src 'self' blob: {}", play.join(" ")),
            1,
        );
    }
    if !img.is_empty() {
        csp = csp.replacen(
            "img-src 'self' data: blob:",
            &format!("img-src 'self' data: blob: {}", img.join(" ")),
            1,
        );
    }
    csp.replace("  ", " ").replace(" ;", ";")
}

/// The origins of the `play` listeners as the dashboard on `host` addresses them: the scheme of
/// the listener (TLS or not), the host name of the request and the listener's port (left out
/// when it is the scheme's default), as `playBase` in the UI builds them. Empty without a
/// usable host.
fn play_origins(config: &gammity_config::model::Config, host: Option<&str>) -> Vec<String> {
    use gammity_config::model::ListenerRole;
    let Some(host) = host.map(str::trim).filter(|h| !h.is_empty()) else {
        return Vec::new();
    };
    // The host name and the port: `[v6]:port`, `name:port` or just the name.
    let (name, own_port) = if host.starts_with('[') {
        match host.find(']') {
            Some(end) => (Some(&host[..=end]), host[end + 1..].strip_prefix(':')),
            None => (None, None),
        }
    } else {
        match host.split_once(':') {
            Some((n, p)) => (Some(n), Some(p)),
            None => (Some(host), None),
        }
    };
    let own_port: Option<u16> = own_port.and_then(|p| p.parse().ok());
    // Only plain host characters: nothing that could end the directive.
    let Some(name) = name.filter(|n| {
        !n.is_empty()
            && n.chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | ':' | '[' | ']'))
    }) else {
        return Vec::new();
    };
    let name = name.to_ascii_lowercase();
    let mut out: Vec<String> = Vec::new();
    for l in &config.http.listeners {
        if !l.roles.contains(&ListenerRole::Play) {
            continue;
        }
        let scheme = if l.tls.is_some() { "https" } else { "http" };
        let port = l.bind.port();
        // The listener the dashboard came from is 'self' already.
        if own_port == Some(port) {
            continue;
        }
        let standard = (scheme == "https" && port == 443) || (scheme == "http" && port == 80);
        let o = if standard {
            format!("{scheme}://{name}")
        } else {
            format!("{scheme}://{name}:{port}")
        };
        if !out.contains(&o) && out.len() < 16 {
            out.push(o);
        }
    }
    out
}

/// Where the embeddable player's script and styles are served (`ui/dist/embed/`, built from
/// `ui/embed/`). The page itself is `embed/index.html`, a template the play router fills in.
pub(crate) const EMBED_ASSET_PREFIX: &str = "/embed-assets/";
const EMBED_DIR: &str = "embed/";
const EMBED_PAGE: &str = "embed/index.html";

/// The template of the player page (`ui/embed/index.html` as built), or `None` while the UI
/// has not been built (a plain `cargo build`).
pub(crate) fn embed_template() -> Option<String> {
    let file = Assets::get(EMBED_PAGE)?;
    String::from_utf8(file.data.into_owned()).ok()
}

/// A file name of the player bundle: plain characters only, never a dot file or the page.
fn embed_name_ok(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 128
        && name != "index.html"
        && !name.starts_with('.')
        && !name.contains("..")
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_'))
}

/// Serves one file of the player bundle (`/embed-assets/{name}`): hashed names, so cached for
/// good. Open to everybody: it is the player's own code, the media stays behind the access
/// check of the stream.
pub(crate) fn serve_embed_asset(method: &Method, name: &str, headers: &HeaderMap) -> Response {
    if method != Method::GET && method != Method::HEAD {
        return status(StatusCode::METHOD_NOT_ALLOWED);
    }
    if !embed_name_ok(name) {
        return status(StatusCode::NOT_FOUND);
    }
    let path = format!("{EMBED_DIR}{name}");
    let Some(file) = Assets::get(&path) else {
        return status(StatusCode::NOT_FOUND);
    };
    let etag = etag_of(&file);
    let builder = Response::builder()
        .header(header::ETAG, etag.as_str())
        .header(header::CACHE_CONTROL, IMMUTABLE)
        .header(header::X_CONTENT_TYPE_OPTIONS, "nosniff");
    if etag_matches(headers, &etag) {
        return builder
            .status(StatusCode::NOT_MODIFIED)
            .body(Body::empty())
            .unwrap_or_else(|_| status(StatusCode::INTERNAL_SERVER_ERROR));
    }
    let body = if method == Method::HEAD {
        Body::empty()
    } else {
        Body::from(file.data.into_owned())
    };
    builder
        .header(header::CONTENT_TYPE, mime_for(&path))
        .status(StatusCode::OK)
        .body(body)
        .unwrap_or_else(|_| status(StatusCode::INTERNAL_SERVER_ERROR))
}

/// Cache-Control value for an embedded file path (without leading slash).
fn cache_control(path: &str) -> &'static str {
    if path.starts_with("assets/") {
        IMMUTABLE
    } else {
        NO_CACHE
    }
}

fn etag_of(file: &rust_embed::EmbeddedFile) -> String {
    let hash = file.metadata.sha256_hash();
    let mut etag = String::with_capacity(2 + hash.len() * 2);
    etag.push('"');
    for byte in hash {
        etag.push_str(&format!("{byte:02x}"));
    }
    etag.push('"');
    etag
}

/// True when the `If-None-Match` header matches `etag` (handles lists, `*` and weak validators).
fn etag_matches(headers: &HeaderMap, etag: &str) -> bool {
    let Some(value) = headers
        .get(header::IF_NONE_MATCH)
        .and_then(|v| v.to_str().ok())
    else {
        return false;
    };
    value
        .split(',')
        .map(str::trim)
        .any(|candidate| candidate == "*" || candidate.trim_start_matches("W/") == etag)
}

/// Serves a UI file for `request_path`; unknown paths fall back to `index.html`.
pub(crate) fn serve(
    method: &Method,
    request_path: &str,
    headers: &HeaderMap,
    csp: Option<&str>,
) -> Response {
    if method != Method::GET && method != Method::HEAD {
        return status(StatusCode::METHOD_NOT_ALLOWED);
    }

    let wanted = request_path.trim_start_matches('/');
    let wanted = if wanted.is_empty() { INDEX } else { wanted };

    // A missing file with an extension under assets/ is a real 404 (a stale hashed asset),
    // everything else is a client-side route and gets the SPA shell.
    let (path, file) = match Assets::get(wanted) {
        Some(file) => (wanted, file),
        None if wanted.starts_with("assets/") => return status(StatusCode::NOT_FOUND),
        None => match Assets::get(INDEX) {
            Some(file) => (INDEX, file),
            None => return status(StatusCode::NOT_FOUND),
        },
    };

    let etag = etag_of(&file);
    let cache = cache_control(path);

    let mut builder = Response::builder()
        .header(header::ETAG, etag.as_str())
        .header(header::CACHE_CONTROL, cache)
        .header(header::CONTENT_SECURITY_POLICY, csp.unwrap_or(CSP))
        .header(header::X_CONTENT_TYPE_OPTIONS, "nosniff")
        .header(header::REFERRER_POLICY, "no-referrer")
        .header(header::X_FRAME_OPTIONS, "DENY");

    if etag_matches(headers, &etag) {
        return builder
            .status(StatusCode::NOT_MODIFIED)
            .body(Body::empty())
            .unwrap_or_else(|_| status(StatusCode::INTERNAL_SERVER_ERROR));
    }

    let mime = mime_for(path);
    builder = builder.header(header::CONTENT_TYPE, HeaderValue::from_static(mime));
    let body = if method == Method::HEAD {
        Body::empty()
    } else {
        Body::from(file.data.into_owned())
    };
    builder
        .status(StatusCode::OK)
        .body(body)
        .unwrap_or_else(|_| status(StatusCode::INTERNAL_SERVER_ERROR))
}

fn status(code: StatusCode) -> Response {
    let mut response = Response::new(Body::empty());
    *response.status_mut() = code;
    response
}

/// Content type by file extension (the small set a Vite build emits).
fn mime_for(path: &str) -> &'static str {
    match path.rsplit('.').next().unwrap_or("") {
        "html" => "text/html; charset=utf-8",
        "js" | "mjs" => "text/javascript; charset=utf-8",
        "css" => "text/css; charset=utf-8",
        "json" | "map" => "application/json",
        "webmanifest" => "application/manifest+json",
        "svg" => "image/svg+xml",
        "png" => "image/png",
        "ico" => "image/x-icon",
        "webp" => "image/webp",
        "woff2" => "font/woff2",
        "woff" => "font/woff",
        "txt" => "text/plain; charset=utf-8",
        _ => "application/octet-stream",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn csp_opens_only_the_configured_servers_and_picture_hosts() {
        let mut config = gammity_config::model::Config::default();
        assert_eq!(csp_for(&config, None), CSP);
        config.ui.servers.push(gammity_config::model::UiServer {
            name: "b".into(),
            url: "https://TV2.example.net:8443/".into(),
            token: None,
            node: gammity_config::model::NodeMark::default(),
        });
        let csp = csp_for(&config, None);
        assert!(
            csp.contains(
                "connect-src 'self' https://tv2.example.net:8443 wss://tv2.example.net:8443;"
            ),
            "{csp}"
        );
        assert!(
            csp.contains("img-src 'self' data: blob: https://tv2.example.net:8443;"),
            "{csp}"
        );
        // Nothing that could break out of the directive.
        config.ui.servers[0].url = "https://x.example; script-src *".into();
        assert!(!csp_for(&config, None).contains("script-src *"));
    }

    #[test]
    fn csp_opens_the_play_listeners_on_the_host_the_dashboard_came_from() {
        use gammity_config::model::{Listener, ListenerRole};
        let listener = |bind: &str, roles: Vec<ListenerRole>| Listener {
            bind: bind.parse().unwrap(),
            roles,
            tls: None,
        };
        let mut config = gammity_config::model::Config::default();
        config.http.listeners = vec![
            listener("127.0.0.1:8090", vec![ListenerRole::Api, ListenerRole::Ui]),
            listener("127.0.0.1:8190", vec![ListenerRole::Play]),
            listener("127.0.0.1:8290", vec![ListenerRole::Cluster]),
        ];
        // The archive player loads `http://<host>:8190/dvr/...` (natively: media-src; hls.js:
        // connect-src), and the timeline pictures come from there too (img-src).
        let csp = csp_for(&config, Some("TV.example.net:8090"));
        assert!(
            csp.contains("media-src 'self' blob: http://tv.example.net:8190;"),
            "{csp}"
        );
        assert!(
            csp.contains("connect-src 'self' http://tv.example.net:8190;"),
            "{csp}"
        );
        assert!(
            csp.contains("img-src 'self' data: blob: http://tv.example.net:8190;"),
            "{csp}"
        );
        assert!(!csp.contains(":8290"), "{csp}");
        assert!(
            csp_for(&config, Some("[::1]:8090"))
                .contains("media-src 'self' blob: http://[::1]:8190;")
        );
        // One listener that does everything: the dashboard's own origin, nothing more.
        config.http.listeners = vec![listener(
            "0.0.0.0:8000",
            vec![ListenerRole::Api, ListenerRole::Ui, ListenerRole::Play],
        )];
        assert_eq!(csp_for(&config, Some("tv.example.net:8000")), CSP);
        // A host that could end the directive opens nothing.
        config
            .http
            .listeners
            .push(listener("0.0.0.0:8443", vec![ListenerRole::Play]));
        assert_eq!(csp_for(&config, Some("x; script-src *:8000")), CSP);
        assert_eq!(csp_for(&config, None), CSP);
    }

    #[test]
    fn hashed_assets_are_immutable() {
        assert_eq!(cache_control("assets/index-abc123.js"), IMMUTABLE);
        assert_eq!(cache_control("index.html"), NO_CACHE);
        assert_eq!(cache_control("favicon.svg"), NO_CACHE);
    }

    #[test]
    fn etag_matching() {
        let mut h = HeaderMap::new();
        h.insert(
            header::IF_NONE_MATCH,
            HeaderValue::from_static("\"a\", W/\"b\""),
        );
        assert!(etag_matches(&h, "\"a\""));
        assert!(etag_matches(&h, "\"b\""));
        assert!(!etag_matches(&h, "\"c\""));
        h.insert(header::IF_NONE_MATCH, HeaderValue::from_static("*"));
        assert!(etag_matches(&h, "\"c\""));
    }

    #[test]
    fn mime_types() {
        assert_eq!(mime_for("assets/a.js"), "text/javascript; charset=utf-8");
        assert_eq!(mime_for("assets/a.css"), "text/css; charset=utf-8");
    }
}
