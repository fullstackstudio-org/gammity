//! The embeddable player (task 16.10): a small page with a `<video>` that plays a stream in a
//! browser, meant for an `<iframe>` on any site.
//!
//! | Path | Answer |
//! | --- | --- |
//! | `/embed/{stream}`, `/{stream}/embed.html` | the player page of `{stream}` |
//! | `/embed-assets/{file}` | its script and styles (hashed names, cached for good) |
//!
//! The page is a template (`ui/embed/`, built into `ui/dist/embed/`) that gets the playback
//! facts of the stream filled in as one `data-config` attribute: the playlist of the stream's
//! HLS output, the address of the archive if the stream records one and the WHEP address of its
//! `webrtc` output if it has one (a stream with only a `webrtc` output plays realtime). The script reads the rest from the page's own query string and passes `token`,
//! `tracks` and `alang` on to every media request, so what the viewer is allowed to see is
//! decided where it always is: by the access gate of the play router.
//!
//! **Access** follows the play rules exactly. The page asks the same question its media
//! requests will ask: the access gate with the stream, the HLS output that serves the player
//! (or the archive, for a stream that only records) and protocol `hls`, the viewer's address,
//! `User-Agent`, `token` and user. A refused viewer gets the same status and reason as a refused
//! HLS client, so a policy that needs a token or a login needs it for the page too. The check
//! is a probe: it takes no connection slot.
//!
//! **Framing.** The page carries `Content-Security-Policy: frame-ancestors 'self' <origins of
//! http.embed_origins>`, and `X-Frame-Options: SAMEORIGIN` when that list is empty (the header
//! is left out otherwise, since it cannot name several origins and the CSP says it). The rest
//! of the CSP keeps the player to its own origin: scripts, styles, media (`blob:` for the
//! media source), connections and workers; there is no third-party request, no inline script
//! and no inline style.
//!
//! **Choice of output.** With a track selection (`tracks`, `alang`) the player needs an HLS
//! output with TS segments and no encryption (the selection filters TS packets); without one,
//! the TS output is preferred too and an fMP4 output is the second choice.

use std::net::SocketAddr;

use axum::http::{HeaderMap, HeaderValue, Method, StatusCode, Uri, header};
use axum::response::{IntoResponse, Response};
use gammity_config::model::HlsContainer;
use gammity_core::access::AccessProtocol;
use gammity_core::{OutputId, StreamId};
use serde::Serialize;

use super::hls::admit_probe;
use super::{PlayState, bad_tracks};
use crate::auth::play_policy::DVR_OUTPUT;
use crate::ui;

/// Path prefix of the canonical page address.
const EMBED_PREFIX: &str = "/embed/";
/// Last path segment of the Flussonic-style page address.
const EMBED_FILE: &str = "embed.html";

/// What the page script needs to know about the stream.
#[derive(Debug, Serialize, PartialEq, Eq)]
struct PageConfig<'a> {
    /// The stream id.
    stream: &'a str,
    /// Playlist of the HLS output (no query), if the stream has one that a browser can play.
    hls: Option<String>,
    /// The HLS output offers low-latency HLS.
    low_latency: bool,
    /// Directory of the archive routes (`/dvr/{stream}`), if the stream records.
    dvr: Option<String>,
    /// The WHEP endpoint for realtime viewing, when the stream has one.
    whep: Option<String>,
}

/// Serves the page and the bundle. `None` when `uri` is neither.
pub(super) async fn serve(
    state: &PlayState,
    method: &Method,
    uri: &Uri,
    headers: &HeaderMap,
    peer: Option<SocketAddr>,
) -> Option<Response> {
    let path = uri.path();
    if let Some(name) = path.strip_prefix(ui::EMBED_ASSET_PREFIX) {
        return Some(ui::serve_embed_asset(method, name, headers));
    }
    let stream = page_stream(path)?;
    Some(page(state, stream, method, uri, headers, peer).await)
}

/// The stream id of a page path (`/embed/tv1` or `/tv1/embed.html`).
fn page_stream(path: &str) -> Option<&str> {
    let id = match path.strip_prefix(EMBED_PREFIX) {
        Some(id) => id,
        None => path
            .strip_prefix('/')?
            .strip_suffix(EMBED_FILE)?
            .strip_suffix('/')?,
    };
    gammity_config::ids::is_valid_id(id).then_some(id)
}

async fn page(
    state: &PlayState,
    stream: &str,
    method: &Method,
    uri: &Uri,
    headers: &HeaderMap,
    peer: Option<SocketAddr>,
) -> Response {
    let head = method == Method::HEAD;
    if method != Method::GET && !head {
        let mut r = (StatusCode::METHOD_NOT_ALLOWED, "method not allowed\n").into_response();
        r.headers_mut()
            .insert(header::ALLOW, HeaderValue::from_static("GET, HEAD"));
        return r;
    }
    let selection = match gammity_output::tracks::parse_query(uri.query()) {
        Ok(selection) => selection,
        Err(e) => return bad_tracks(&e),
    };
    let tracks = !selection.is_empty();

    // The output that serves the player: TS first, fMP4 second (never with a track selection).
    let hls = state.registry.hls();
    let endpoint = hls
        .member(stream, HlsContainer::Ts)
        .or_else(|| {
            if tracks {
                None
            } else {
                hls.member(stream, HlsContainer::Fmp4)
            }
        })
        // A selection filters TS packets; an encrypted output cannot be filtered.
        .filter(|e| !(tracks && e.cipher().is_some()));
    let has_archive = state.dvr.as_ref().is_some_and(|d| d.has_archive(stream));
    // The WHEP endpoint of a `webrtc` output (AD-66), for `mode=realtime`.
    let whep = state.registry.webrtc().endpoint_of(stream);
    let realtime = whep
        .as_deref()
        .and_then(|w| state.registry.webrtc().lookup(w))
        .map(|(t, _)| (t.stream, t.output, AccessProtocol::WebRtc));
    let Some((stream_id, output, protocol)) = endpoint
        .as_ref()
        .map(|e| (e.stream().clone(), e.output().clone(), AccessProtocol::Hls))
        .or_else(|| {
            has_archive.then(|| {
                (
                    StreamId::new(stream),
                    OutputId::new(DVR_OUTPUT),
                    AccessProtocol::Hls,
                )
            })
        })
        // A stream that only plays over WebRTC: the page plays realtime.
        .or_else(|| realtime.filter(|_| !tracks))
    else {
        return no_player(tracks);
    };

    // The same question the media requests will ask.
    if let Err(response) = admit_probe(
        state, uri, headers, peer, &stream_id, &output, protocol, true,
    )
    .await
    {
        return refusal_page(*response);
    }

    let config = PageConfig {
        stream,
        hls: endpoint
            .as_ref()
            .map(|e| format!("{}/index.m3u8", e.base())),
        low_latency: endpoint
            .as_ref()
            .is_some_and(|e| e.low_latency_status().is_some()),
        dvr: has_archive.then(|| format!("/dvr/{stream}")),
        whep,
    };
    let Some(template) = ui::embed_template() else {
        return text(
            StatusCode::SERVICE_UNAVAILABLE,
            "the player is not part of this build (run npm run build in ui/)\n",
        );
    };
    let html = render(&template, stream, &config);
    let origins = state.embed_origins.load();
    html_response(html, &origins, head)
}

/// A stream nobody can play in a browser: no HLS output and no archive.
fn no_player(tracks: bool) -> Response {
    text(
        StatusCode::NOT_FOUND,
        if tracks {
            "no such stream, or it has no HLS output with TS segments for a track selection\n"
        } else {
            "no such stream, or it has no output a browser can play (HLS or WebRTC)\n"
        },
    )
}

/// The refusal of the access gate, with the headers of a page that must not be cached.
fn refusal_page(response: Response) -> Response {
    let mut r = response;
    r.headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    r
}

fn text(status: StatusCode, message: &'static str) -> Response {
    let mut r = (status, message).into_response();
    r.headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    r
}

/// Fills the template: the title and the config attribute.
fn render(template: &str, stream: &str, config: &PageConfig<'_>) -> String {
    let json = serde_json::to_string(config).unwrap_or_else(|_| "{}".to_owned());
    template
        .replace("__TITLE__", &escape(stream))
        .replace("__CONFIG__", &escape(&json))
}

/// HTML-escapes text for an element or a double-quoted attribute.
fn escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len() + 8);
    for c in text.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            c => out.push(c),
        }
    }
    out
}

/// The `Content-Security-Policy` of the player page: its own origin for everything, and the
/// pages of `origins` (and its own) as the only ones that may frame it.
fn csp(origins: &[String]) -> String {
    let mut ancestors = String::from("'self'");
    for origin in origins {
        // The form `http.embed_origins` is validated with: a well-formed `scheme://host[:port]`
        // (a `*.` host is a CSP host-source for every subdomain); nothing that could end the
        // directive.
        if gammity_config::validate::is_embed_origin(origin) {
            ancestors.push(' ');
            ancestors.push_str(&origin.to_ascii_lowercase());
        }
    }
    format!(
        "default-src 'none'; script-src 'self'; style-src 'self'; img-src 'self' data:; \
         media-src 'self' blob:; connect-src 'self'; worker-src 'self' blob:; \
         base-uri 'none'; form-action 'none'; frame-ancestors {ancestors}"
    )
}

fn html_response(html: String, origins: &[String], head: bool) -> Response {
    let mut r = Response::new(if head {
        axum::body::Body::empty()
    } else {
        axum::body::Body::from(html)
    });
    let h = r.headers_mut();
    h.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("text/html; charset=utf-8"),
    );
    // The address carries the viewer's token: never cached, never sent on to other sites.
    h.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    h.insert(
        header::REFERRER_POLICY,
        HeaderValue::from_static("no-referrer"),
    );
    h.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    if let Ok(v) = HeaderValue::from_str(&csp(origins)) {
        h.insert(header::CONTENT_SECURITY_POLICY, v);
    }
    if origins.is_empty() {
        h.insert(
            header::X_FRAME_OPTIONS,
            HeaderValue::from_static("SAMEORIGIN"),
        );
    }
    r
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn page_paths() {
        assert_eq!(page_stream("/embed/tv1"), Some("tv1"));
        assert_eq!(page_stream("/tv1/embed.html"), Some("tv1"));
        assert_eq!(page_stream("/embed/embed.html"), None);
        for bad in [
            "/embed/",
            "/embed/Tv1",
            "/embed/tv1/",
            "/embed/a/b",
            "/embed/..",
            "/embed.html",
            "/tv1/embed.htm",
            "/a/b/embed.html",
            "//embed.html",
            "/Tv1/embed.html",
        ] {
            assert_eq!(page_stream(bad), None, "{bad}");
        }
    }

    #[test]
    fn csp_names_only_well_formed_origins() {
        let none = csp(&[]);
        assert!(none.ends_with("frame-ancestors 'self'"), "{none}");
        assert!(none.contains("default-src 'none'"));
        assert!(!none.contains("unsafe"));
        let some = csp(&[
            "https://WWW.Example.net".to_owned(),
            "http://[::1]:8080".to_owned(),
            "https://x.example; script-src *".to_owned(),
            "ftp://nope".to_owned(),
            "https://*.Shop.Example.net".to_owned(),
        ]);
        assert!(
            some.ends_with(
                "frame-ancestors 'self' https://www.example.net http://[::1]:8080 https://*.shop.example.net"
            ),
            "{some}"
        );
        assert!(!some.contains("script-src *"));
    }

    #[test]
    fn the_template_gets_escaped_values() {
        let config = PageConfig {
            stream: "tv1",
            hls: Some("/hls/tv1/index.m3u8".into()),
            low_latency: false,
            dvr: None,
            whep: None,
        };
        let html = render(
            "<title>__TITLE__</title><div data-config=\"__CONFIG__\"></div>",
            "tv1",
            &config,
        );
        assert!(html.contains("<title>tv1</title>"));
        assert!(html.contains("data-config=\"{&quot;stream&quot;:&quot;tv1&quot;"));
        assert!(!html.contains("__"));
        assert_eq!(
            escape("<a href=\"x\">'&"),
            "&lt;a href=&quot;x&quot;&gt;&#39;&amp;"
        );
    }

    #[test]
    fn the_page_is_never_cached_and_frames_follow_the_origins() {
        let r = html_response("x".into(), &[], false);
        assert_eq!(r.headers()[header::CACHE_CONTROL], "no-store");
        assert_eq!(r.headers()[header::X_FRAME_OPTIONS], "SAMEORIGIN");
        let r = html_response("x".into(), &["https://a.example".to_owned()], true);
        assert!(r.headers().get(header::X_FRAME_OPTIONS).is_none());
        assert!(
            r.headers()[header::CONTENT_SECURITY_POLICY]
                .to_str()
                .unwrap()
                .contains("frame-ancestors 'self' https://a.example")
        );
    }
}
