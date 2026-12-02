//! M3U playlists (`/playlist.m3u8`, `/playlist.m3u`) on listeners with the play role.
//!
//! The playlist lists the streams the requester may play: for every stream the access gate is
//! asked, as for a play request of that stream (CIDR rules, tokens, users, access backends),
//! with the requester's address, `?token=` and logged-in user. The gate's decider is asked
//! directly, so building a playlist never starts an on-demand stream.
//!
//! Every entry points to the stream's HLS or HTTP-TS output (`?type=hls|ts`, default
//! `http.playlist.default_output`; a stream without that output uses the other one). The
//! `token` parameter of the request (or, without one, `user` and `password`) is appended to
//! every URL, so a player that was given a playlist URL with its credentials can play the
//! entries with them. A logged-in user
//! (session cookie or API token) gets the playlist of what that user may play.

use std::net::{IpAddr, SocketAddr};

use axum::http::{HeaderMap, HeaderValue, Method, StatusCode, Uri, header};
use axum::response::{IntoResponse, Response};
use gammity_config::model::{Config, Output, PlaylistOutput, Stream, StreamDvr};
use gammity_core::access::{AccessProtocol, AccessRequest};
use gammity_core::{OutputId, StreamId};

use crate::ApiState;

/// Most streams one playlist lists.
const MAX_ENTRIES: usize = 10_000;
/// Longest query string looked at.
const MAX_QUERY: usize = 4096;
/// How many access decisions are awaited at once (a backend may be a remote service).
const DECIDE_CONCURRENCY: usize = 16;

/// Which output a playlist entry points to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Kind {
    Hls,
    Ts,
}

impl Kind {
    fn protocol(self) -> AccessProtocol {
        match self {
            Self::Hls => AccessProtocol::Hls,
            Self::Ts => AccessProtocol::HttpTs,
        }
    }
}

/// A stream of the playlist, before the access check.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Candidate<'a> {
    pub stream: &'a Stream,
    pub output: String,
    pub kind: Kind,
    /// URL path of the entry (for HLS the playlist of the stream).
    pub path: String,
}

/// The streams that have an output for the playlist, in config order. `hidden` says which
/// streams are never listed (the parts of streams that are transcoded inline: the ladder
/// copies of a rendition are reached through the stream's own master playlist).
pub(crate) fn candidates<'a>(
    config: &'a Config,
    preferred: Kind,
    include_disabled: bool,
    hidden: &dyn Fn(&str) -> bool,
) -> Vec<Candidate<'a>> {
    let pick = |s: &'a Stream, kind: Kind| -> Option<Candidate<'a>> {
        s.outputs.iter().filter(|o| o.enabled()).find_map(|o| {
            let matches = matches!(
                (kind, o),
                (Kind::Ts, Output::HttpTs(_)) | (Kind::Hls, Output::Hls(_))
            );
            if !matches {
                return None;
            }
            let path = o.http_path(&s.id)?;
            Some(Candidate {
                stream: s,
                output: o.id().to_owned(),
                kind,
                path: match kind {
                    Kind::Hls => format!("{}/index.m3u8", path.trim_end_matches('/')),
                    Kind::Ts => path,
                },
            })
        })
    };
    let other = match preferred {
        Kind::Hls => Kind::Ts,
        Kind::Ts => Kind::Hls,
    };
    config
        .streams
        .iter()
        .filter(|s| s.enabled || include_disabled)
        .filter(|s| !hidden(&s.id))
        .filter_map(|s| pick(s, preferred).or_else(|| pick(s, other)))
        .take(MAX_ENTRIES)
        .collect()
}

/// An attribute value of an `#EXTINF` line: single line, without double quotes.
fn attr(value: &str) -> String {
    value
        .chars()
        .filter(|c| !c.is_control())
        .map(|c| if c == '"' { '\'' } else { c })
        .collect()
}

/// The text after the comma of an `#EXTINF` line: single line.
fn title(value: &str) -> String {
    value.chars().filter(|c| !c.is_control()).collect()
}

/// Days of catch-up the archive offers: its retention in whole days (rounded up, at least 1).
/// An archive bounded by size only has no fixed retention and advertises the minimum, a day.
fn catchup_days(dvr: &StreamDvr) -> u32 {
    dvr.retention_h.map_or(1, |h| h.div_ceil(24).max(1))
}

/// Renders the playlist. `base` is the scheme and host (`https://tv.example.net`, or empty
/// for relative URLs), `suffix` the query string to append (`?token=...`, or empty).
pub(crate) fn render(entries: &[Candidate<'_>], base: &str, suffix: &str) -> String {
    let mut out = String::from("#EXTM3U\n");
    for e in entries {
        let s = e.stream;
        let name = s.name.as_deref().unwrap_or(&s.id);
        let tvg_id = s
            .tvg_id
            .as_deref()
            .or_else(|| s.epg.as_ref().and_then(|epg| epg.xmltv_id.as_deref()))
            .unwrap_or(&s.id);
        out.push_str("#EXTINF:-1");
        out.push_str(&format!(" tvg-id=\"{}\"", attr(tvg_id)));
        out.push_str(&format!(" tvg-name=\"{}\"", attr(name)));
        if let Some(logo) = &s.logo {
            out.push_str(&format!(" tvg-logo=\"{}\"", attr(logo)));
        }
        if let Some(category) = &s.category {
            out.push_str(&format!(" group-title=\"{}\"", attr(category)));
        }
        if let Some(dvr) = &s.dvr {
            // Catch-up from the guide of an IPTV player (AD-21): the player fills in the start
            // (Unix seconds) and the length (seconds) of the programme it wants to replay.
            out.push_str(&format!(
                " catchup=\"default\" catchup-days=\"{}\" catchup-source=\"{base}/dvr/{}/index-${{start}}-${{duration}}.m3u8{suffix}\"",
                catchup_days(dvr),
                s.id,
            ));
        }
        out.push(',');
        out.push_str(&title(name));
        out.push('\n');
        out.push_str(base);
        out.push_str(&e.path);
        out.push_str(suffix);
        out.push('\n');
    }
    out
}

/// The raw query parameters (no percent-decoding).
fn query_pairs(query: Option<&str>) -> Vec<(String, String)> {
    let Some(query) = query.filter(|q| q.len() <= MAX_QUERY) else {
        return Vec::new();
    };
    query
        .split('&')
        .filter(|p| !p.is_empty())
        .take(64)
        .map(|p| {
            let (k, v) = p.split_once('=').unwrap_or((p, ""));
            (k.to_owned(), v.to_owned())
        })
        .collect()
}

/// Whether `value` is safe to copy into a playlist URL as it is (a percent-encoded query
/// value as the client sent it).
fn url_safe(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 1024
        && value
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '.' | '_' | '~' | '%'))
}

/// `?token=..` (or `?user=..&password=..`) from the request's own parameters; empty without them.
fn passthrough(pairs: &[(String, String)]) -> String {
    let get = |key: &str| {
        pairs
            .iter()
            .find(|(k, v)| k == key && url_safe(v))
            .map(|(_, v)| v.as_str())
    };
    // The credentials of a static backend, as the client gave them: a `token`, else a `user`
    // with its `password`. Nothing else is passed on.
    if let Some(token) = get("token") {
        return format!("?token={token}");
    }
    match (get("user"), get("password")) {
        (Some(user), Some(password)) => format!("?user={user}&password={password}"),
        _ => String::new(),
    }
}

/// `scheme://host` of the request, or nothing (relative URLs) when the `Host` header is
/// missing or odd.
fn base_url(headers: &HeaderMap, https: bool) -> String {
    let host = headers
        .get(header::HOST)
        .and_then(|h| h.to_str().ok())
        .filter(|h| {
            !h.is_empty()
                && h.len() <= 255
                && h.chars()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | ':' | '[' | ']'))
        });
    match host {
        Some(host) => format!("{}://{host}", if https { "https" } else { "http" }),
        None => String::new(),
    }
}

/// Serves `/playlist.m3u8` and `/playlist.m3u`.
pub(crate) async fn serve(
    api: &ApiState,
    method: &Method,
    uri: &Uri,
    headers: &HeaderMap,
    peer: Option<SocketAddr>,
    is_tls: bool,
) -> Response {
    let head = method == Method::HEAD;
    if method != Method::GET && !head {
        let mut r = (StatusCode::METHOD_NOT_ALLOWED, "method not allowed\n").into_response();
        r.headers_mut()
            .insert(header::ALLOW, HeaderValue::from_static("GET, HEAD"));
        return r;
    }
    let facade = crate::inline_facade::Facade::of(api);
    let config = facade.config();
    let settings = &config.http.playlist;
    let pairs = query_pairs(uri.query());
    let preferred = match pairs
        .iter()
        .find(|(k, _)| k == "type")
        .map(|(_, v)| v.as_str())
    {
        Some("ts") => Kind::Ts,
        Some("hls") => Kind::Hls,
        _ => match settings.default_output {
            PlaylistOutput::Hls => Kind::Hls,
            PlaylistOutput::Ts => Kind::Ts,
        },
    };

    let ip: Option<IpAddr> = api.auth().client_ip(peer, headers);
    let user = api
        .auth()
        .identify_for_play(headers, ip)
        .and_then(|p| p.user);
    let user_agent = headers
        .get(header::USER_AGENT)
        .and_then(|v| v.to_str().ok())
        .map(|v| v.chars().take(256).collect::<String>());
    let token = pairs
        .iter()
        .find(|(k, _)| k == "token")
        .map(|(_, v)| v.clone());

    let all = candidates(config, preferred, settings.include_disabled, &|id| {
        facade.is_hidden(id)
    });
    // The raw decider: no demand hook, so a playlist never wakes an on-demand stream.
    let decider = api.runtime().session_registry().access().decider();
    let mut allowed: Vec<bool> = Vec::with_capacity(all.len());
    for chunk in all.chunks(DECIDE_CONCURRENCY) {
        let decisions = futures_util::future::join_all(chunk.iter().map(|c| {
            let mut request = AccessRequest::new(
                StreamId::new(&c.stream.id),
                OutputId::new(&c.output),
                c.kind.protocol(),
            );
            request.ip = ip;
            request.user_agent.clone_from(&user_agent);
            request.query = pairs.clone();
            request.token.clone_from(&token);
            request.user.clone_from(&user);
            // Filtering the playlist opens no session (no connection slot is taken).
            request.probe = true;
            // And a client that is not allowed to see an entry is not a blocked client: the
            // entry is just left out, so nothing is logged.
            request.listing = true;
            let decider = std::sync::Arc::clone(&decider);
            async move { decider.decide(&request).await.allow }
        }))
        .await;
        allowed.extend(decisions);
    }
    let visible: Vec<Candidate<'_>> = all
        .into_iter()
        .zip(allowed)
        .filter_map(|(c, ok)| ok.then_some(c))
        .collect();

    let https = is_tls || api.auth().forwarded_https(peer, headers);
    let text = render(&visible, &base_url(headers, https), &passthrough(&pairs));
    let content_type = if uri.path().ends_with(".m3u") {
        "audio/x-mpegurl"
    } else {
        "application/vnd.apple.mpegurl"
    };
    let mut r = Response::new(if head {
        axum::body::Body::empty()
    } else {
        axum::body::Body::from(text)
    });
    let h = r.headers_mut();
    h.insert(header::CONTENT_TYPE, HeaderValue::from_static(content_type));
    h.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    h.insert(
        header::ACCESS_CONTROL_ALLOW_ORIGIN,
        HeaderValue::from_static("*"),
    );
    r
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    const A: &str = r#"{ "id": "news", "name": "News \"One\"", "category": "News", "logo": "https://img.example.net/n.png",
        "tvg_id": "news.nl", "inputs": [{ "type": "file", "id": "f", "path": "/x.ts" }],
        "outputs": [{ "type": "hls", "id": "h" }, { "type": "http_ts", "id": "t" }] }"#;
    const B: &str = r#"{ "id": "sport", "epg": { "source": "s", "channel": "c", "xmltv_id": "sport.nl" },
        "inputs": [{ "type": "file", "id": "f", "path": "/x.ts" }],
        "outputs": [{ "type": "http_ts", "id": "t", "path": "/live/sport.ts" }] }"#;
    const OFF: &str = r#"{ "id": "off", "enabled": false,
        "inputs": [{ "type": "file", "id": "f", "path": "/x.ts" }],
        "outputs": [{ "type": "http_ts", "id": "t" }] }"#;
    const NONE: &str = r#"{ "id": "none",
        "inputs": [{ "type": "file", "id": "f", "path": "/x.ts" }],
        "outputs": [{ "type": "preview", "id": "p" }] }"#;

    fn parse(streams: &[&str]) -> Config {
        // The epg source `s` has to exist for validation.
        gammity_config::load_str(&format!(
            r#"{{ "version": 1, "epg": {{ "sources": [{{ "id": "s", "type": "xmltv", "path": "/x.xml" }}] }},
                  "streams": [{}] }}"#,
            streams.join(",")
        ))
        .unwrap()
        .config
    }

    #[test]
    fn candidates_prefer_the_asked_output_and_fall_back_to_the_other() {
        let c = parse(&[A, B, OFF, NONE]);
        let hls = candidates(&c, Kind::Hls, false, &|_| false);
        let ids: Vec<(&str, Kind, &str)> = hls
            .iter()
            .map(|e| (e.stream.id.as_str(), e.kind, e.path.as_str()))
            .collect();
        assert_eq!(
            ids,
            vec![
                ("news", Kind::Hls, "/hls/news/index.m3u8"),
                ("sport", Kind::Ts, "/live/sport.ts"),
            ],
            "disabled streams and streams without HLS or TS output are left out"
        );
        let ts = candidates(&c, Kind::Ts, true, &|_| false);
        assert_eq!(ts[0].path, "/play/news");
        assert_eq!(ts.len(), 3, "the disabled stream is included on request");
    }

    #[test]
    fn extinf_lines_carry_the_attributes() {
        let c = parse(&[A, B]);
        let text = render(
            &candidates(&c, Kind::Ts, false, &|_| false),
            "https://tv.example.net",
            "?token=ab",
        );
        assert_eq!(
            text,
            "#EXTM3U\n\
             #EXTINF:-1 tvg-id=\"news.nl\" tvg-name=\"News 'One'\" tvg-logo=\"https://img.example.net/n.png\" group-title=\"News\",News \"One\"\n\
             https://tv.example.net/play/news?token=ab\n\
             #EXTINF:-1 tvg-id=\"sport.nl\" tvg-name=\"sport\",sport\n\
             https://tv.example.net/live/sport.ts?token=ab\n"
        );
    }

    const DVR: &str = r#"{ "id": "film", "name": "Film", "tvg_id": "film.nl",
        "dvr": { "retention_h": 72 },
        "inputs": [{ "type": "file", "id": "f", "path": "/x.ts" }],
        "outputs": [{ "type": "http_ts", "id": "t" }] }"#;
    const DVR_SIZE: &str = r#"{ "id": "sized", "dvr": { "max_size_gb": 10 },
        "inputs": [{ "type": "file", "id": "f", "path": "/x.ts" }],
        "outputs": [{ "type": "http_ts", "id": "t" }] }"#;

    /// Golden: streams without `dvr` render exactly as before the catch-up attributes existed.
    #[test]
    fn a_playlist_without_dvr_is_unchanged() {
        let c = parse(&[A, B]);
        let text = render(
            &candidates(&c, Kind::Hls, false, &|_| false),
            "https://tv.example.net",
            "",
        );
        assert_eq!(
            text,
            "#EXTM3U\n\
             #EXTINF:-1 tvg-id=\"news.nl\" tvg-name=\"News 'One'\" tvg-logo=\"https://img.example.net/n.png\" group-title=\"News\",News \"One\"\n\
             https://tv.example.net/hls/news/index.m3u8\n\
             #EXTINF:-1 tvg-id=\"sport.nl\" tvg-name=\"sport\",sport\n\
             https://tv.example.net/live/sport.ts\n"
        );
        assert!(!text.contains("catchup"));
    }

    #[test]
    fn dvr_streams_carry_the_catch_up_attributes() {
        let c = parse(&[A, DVR, DVR_SIZE]);
        let text = render(
            &candidates(&c, Kind::Ts, false, &|_| false),
            "https://tv.example.net",
            "?token=ab",
        );
        assert_eq!(
            text,
            "#EXTM3U\n\
             #EXTINF:-1 tvg-id=\"news.nl\" tvg-name=\"News 'One'\" tvg-logo=\"https://img.example.net/n.png\" group-title=\"News\",News \"One\"\n\
             https://tv.example.net/play/news?token=ab\n\
             #EXTINF:-1 tvg-id=\"film.nl\" tvg-name=\"Film\" catchup=\"default\" catchup-days=\"3\" catchup-source=\"https://tv.example.net/dvr/film/index-${start}-${duration}.m3u8?token=ab\",Film\n\
             https://tv.example.net/play/film?token=ab\n\
             #EXTINF:-1 tvg-id=\"sized\" tvg-name=\"sized\" catchup=\"default\" catchup-days=\"1\" catchup-source=\"https://tv.example.net/dvr/sized/index-${start}-${duration}.m3u8?token=ab\",sized\n\
             https://tv.example.net/play/sized?token=ab\n"
        );
        // Relative URLs and no token.
        let text = render(&candidates(&c, Kind::Ts, false, &|_| false)[1..2], "", "");
        assert!(
            text.contains("catchup-source=\"/dvr/film/index-${start}-${duration}.m3u8\""),
            "{text}"
        );
    }

    #[test]
    fn retention_rounds_up_to_whole_days() {
        let days = |h: Option<u32>| {
            catchup_days(&StreamDvr {
                retention_h: h,
                ..StreamDvr::default()
            })
        };
        assert_eq!(days(Some(1)), 1);
        assert_eq!(days(Some(24)), 1);
        assert_eq!(days(Some(25)), 2);
        assert_eq!(days(Some(168)), 7);
        assert_eq!(days(None), 1);
    }

    #[test]
    fn only_safe_token_values_are_passed_on() {
        let q = |s: &str| query_pairs(Some(s));
        // Only the credentials are passed on, not `expires` or anything else.
        assert_eq!(passthrough(&q("token=abc123&expires=17")), "?token=abc123");
        assert_eq!(
            passthrough(&q("user=ann&password=pw&type=ts")),
            "?user=ann&password=pw"
        );
        assert_eq!(passthrough(&q("user=ann")), "");
        assert_eq!(
            passthrough(&q("token=t&user=ann&password=pw")),
            "?token=t",
            "a token wins"
        );
        assert_eq!(passthrough(&q("token=abc")), "?token=abc");
        assert_eq!(passthrough(&q("type=ts")), "");
        assert_eq!(passthrough(&q("token=a%0Ab")), "?token=a%0Ab");
        assert_eq!(
            passthrough(&q("token=a\"b")),
            "",
            "a quote would break the line"
        );
        assert_eq!(passthrough(&q("token=ok&expires=1+2")), "?token=ok");
    }

    #[test]
    fn the_base_url_follows_host_and_scheme() {
        let mut h = HeaderMap::new();
        assert_eq!(base_url(&h, false), "");
        h.insert(
            header::HOST,
            HeaderValue::from_static("tv.example.net:8443"),
        );
        assert_eq!(base_url(&h, true), "https://tv.example.net:8443");
        assert_eq!(base_url(&h, false), "http://tv.example.net:8443");
        h.insert(header::HOST, HeaderValue::from_static("evil\"host"));
        assert_eq!(base_url(&h, false), "");
    }
}
