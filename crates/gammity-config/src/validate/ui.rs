//! Validation of the dashboard settings (`ui`), CORS origins, stream pictures and image inputs.

use std::collections::HashMap;

use super::{URL_RULE, Validator, is_http_url};
use crate::model::{Config, ImageInput, Stream};

/// Longest accepted overlay text of an image input.
const MAX_IMAGE_TEXT: usize = 200;

impl Validator {
    pub(super) fn ui(&mut self, c: &Config) {
        let mut seen: HashMap<&str, usize> = HashMap::new();
        for (i, server) in c.ui.servers.iter().enumerate() {
            let base = format!("ui.servers[{i}]");
            let name = server.name.trim();
            if name.is_empty() || name.len() > 64 || name.chars().any(char::is_control) {
                self.error(
                    &format!("{base}.name"),
                    "must be 1 to 64 characters of single-line text",
                );
            } else if let Some(first) = seen.insert(&server.name, i) {
                self.error(
                    &format!("{base}.name"),
                    format!("name {:?} also appears in ui.servers[{first}]", server.name),
                );
            }
            if !is_origin_like(&server.url) {
                self.error(
                    &format!("{base}.url"),
                    "must be an http:// or https:// URL with a host and no path, query or user info",
                );
            }
            if let Some(token) = &server.token {
                self.secret(&format!("{base}.token"), token);
            }
        }
        for (i, origin) in c.http.cors_origins.iter().enumerate() {
            if !is_origin(origin) {
                self.error(
                    &format!("http.cors_origins[{i}]"),
                    "must be an origin: http:// or https://, a host and an optional port, \
                     without a path or a trailing slash",
                );
            }
        }
        for (i, origin) in c.http.embed_origins.iter().enumerate() {
            if !is_embed_origin(origin) {
                self.error(
                    &format!("http.embed_origins[{i}]"),
                    "must be an origin: http:// or https://, a host (a leading `*.` allows every \
                     subdomain) and an optional port, without a path or a trailing slash",
                );
            }
        }
        if c.settings
            .data_dir
            .as_deref()
            .is_some_and(|d| d.trim().is_empty())
        {
            self.error("settings.data_dir", "must not be empty");
        }
    }

    pub(super) fn stream_image(&mut self, base: &str, s: &Stream) {
        let Some(image) = &s.image else {
            return;
        };
        let path = format!("{base}.image");
        if image.starts_with("http://") || image.starts_with("https://") {
            if !is_http_url(image) || image.len() > 2048 || image.contains('"') {
                self.error(&path, URL_RULE);
            }
        } else if image.trim().is_empty()
            || image.len() > 1024
            || image.chars().any(char::is_control)
        {
            self.error(
                &path,
                "must be an http(s):// URL or the path of a PNG or JPEG file",
            );
        } else if !has_image_extension(image) {
            self.error(&path, "must end in .png, .jpg or .jpeg");
        }
    }

    pub(super) fn image_input(&mut self, base: &str, i: &ImageInput) {
        match (&i.path, &i.url) {
            (Some(_), Some(_)) => self.error(base, "set either path or url, not both"),
            (None, None) => self.error(base, "path or url is required"),
            (Some(p), None) if p.trim().is_empty() => {
                self.error(&format!("{base}.path"), "must not be empty");
            }
            (None, Some(u)) if !is_http_url(u) => self.error(&format!("{base}.url"), URL_RULE),
            _ => {}
        }
        self.range(&format!("{base}.width"), i.width.into(), 16, 3840);
        self.range(&format!("{base}.height"), i.height.into(), 16, 2160);
        for (name, value) in [("width", i.width), ("height", i.height)] {
            if value % 2 != 0 {
                self.error(&format!("{base}.{name}"), "must be even (H.264 4:2:0)");
            }
        }
        self.range(&format!("{base}.fps"), i.fps.into(), 1, 60);
        self.range(
            &format!("{base}.video_bitrate_kbps"),
            i.video_bitrate_kbps.into(),
            50,
            20_000,
        );
        if let Some(text) = &i.text
            && (text.is_empty()
                || text.chars().count() > MAX_IMAGE_TEXT
                || text.chars().any(char::is_control))
        {
            self.error(
                &format!("{base}.text"),
                format!("must be 1 to {MAX_IMAGE_TEXT} characters of single-line text"),
            );
        }
    }
}

/// Whether a stream picture path names a PNG or JPEG file.
fn has_image_extension(path: &str) -> bool {
    let lower = path.to_ascii_lowercase();
    [".png", ".jpg", ".jpeg"].iter().any(|e| lower.ends_with(e))
}

/// `scheme://host[:port]` with an http(s) scheme, nothing else: the form of an `Origin`
/// header.
fn is_origin(value: &str) -> bool {
    let Some(rest) = value
        .strip_prefix("http://")
        .or_else(|| value.strip_prefix("https://"))
    else {
        return false;
    };
    !rest.is_empty()
        && !rest.contains(['/', '?', '#', '@'])
        && !rest.chars().any(|c| c.is_whitespace() || c.is_control())
}

/// An origin that can stand in the `frame-ancestors` of the embeddable player: `http(s)://`, a
/// host name made of letters, digits, `-` and `.` (or an `[IPv6]` address), where the name may
/// start with `*.` to allow every subdomain (a CSP host-source), and an optional numeric port.
/// The player page of `gammity-api` accepts exactly this form when it writes the policy, so a
/// value that validates is never dropped there.
#[must_use]
pub fn is_embed_origin(value: &str) -> bool {
    let Some(rest) = value
        .strip_prefix("http://")
        .or_else(|| value.strip_prefix("https://"))
    else {
        return false;
    };
    let label_ok = |l: &str| {
        !l.is_empty()
            && !l.starts_with('-')
            && !l.ends_with('-')
            && l.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')
    };
    let (host_ok, port) = if let Some(v6) = rest.strip_prefix('[') {
        let Some((addr, tail)) = v6.split_once(']') else {
            return false;
        };
        let port = match tail {
            "" => None,
            t => match t.strip_prefix(':') {
                Some(p) => Some(p),
                None => return false,
            },
        };
        (
            !addr.is_empty() && addr.chars().all(|c| c.is_ascii_hexdigit() || c == ':'),
            port,
        )
    } else {
        let (host, port) = match rest.split_once(':') {
            Some((h, p)) => (h, Some(p)),
            None => (rest, None),
        };
        let name = host.strip_prefix("*.").unwrap_or(host);
        (!name.is_empty() && name.split('.').all(label_ok), port)
    };
    host_ok
        && port
            .is_none_or(|p| !p.is_empty() && p.len() <= 5 && p.bytes().all(|b| b.is_ascii_digit()))
}

/// An origin, optionally followed by a single `/`.
pub(super) fn is_origin_like(value: &str) -> bool {
    is_origin(value.strip_suffix('/').unwrap_or(value))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn origins() {
        assert!(is_origin("https://dash.example.net"));
        assert!(is_origin("http://127.0.0.1:8000"));
        assert!(!is_origin("https://dash.example.net/"));
        assert!(!is_origin("https://u:p@dash.example.net"));
        assert!(!is_origin("ftp://dash.example.net"));
        assert!(!is_origin("https://"));
        assert!(is_origin_like("https://dash.example.net/"));
        assert!(!is_origin_like("https://dash.example.net/api"));
    }

    #[test]
    fn embed_origins_are_exactly_what_the_player_policy_can_carry() {
        for ok in [
            "https://www.example.net",
            "http://127.0.0.1:8080",
            "https://*.example.net",
            "https://*.example.net:8443",
            "http://[::1]:8000",
            "http://[2001:db8::1]",
            "http://localhost",
        ] {
            assert!(is_embed_origin(ok), "{ok}");
        }
        for bad in [
            "https://example.net/",
            "https://example.net/path",
            "https://example.net:",
            "https://example.net:80a",
            "https://example.net:123456",
            "https://*",
            "https://*.",
            "https://a.*.example.net",
            "https://*example.net",
            "https://exa_mple.net",
            "https://-a.example.net",
            "https://u:p@example.net",
            "https://example.net; script-src *",
            "https://exam ple.net",
            "http://[::1",
            "http://[]",
            "http://[::1]x",
            "ftp://example.net",
            "https://",
            "example.net",
        ] {
            assert!(!is_embed_origin(bad), "{bad}");
        }
    }
}
