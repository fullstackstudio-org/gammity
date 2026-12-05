//! Validation of `settings.geoip`.

use super::Validator;
use crate::model::Config;

/// Longest `settings.geoip.url` or `path`.
const MAX_LEN: usize = 2048;

/// Whether `url` can be downloaded from: `https://`, or plain `http://` to a loopback host
/// (a local mirror), with a host and no spaces or control characters.
fn valid_download_url(url: &str) -> bool {
    if url.len() > MAX_LEN || url.chars().any(|c| c.is_control() || c == ' ') {
        return false;
    }
    let (rest, loopback_only) = if let Some(rest) = url.strip_prefix("https://") {
        (rest, false)
    } else if let Some(rest) = url.strip_prefix("http://") {
        (rest, true)
    } else {
        return false;
    };
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    // User info (`user:key@host`) is allowed: some providers take the licence key there.
    let host_port = authority.rsplit('@').next().unwrap_or("");
    let host = if let Some(v6) = host_port.strip_prefix('[') {
        v6.split(']').next().unwrap_or("")
    } else {
        host_port.split(':').next().unwrap_or("")
    };
    if host.is_empty() {
        return false;
    }
    !loopback_only || matches!(host, "localhost" | "127.0.0.1" | "::1")
}

impl Validator {
    pub(super) fn geoip(&mut self, c: &Config) {
        let g = &c.settings.geoip;
        if let Some(path) = &g.path
            && (path.trim().is_empty()
                || path.len() > MAX_LEN
                || path.chars().any(char::is_control))
        {
            self.error(
                "settings.geoip.path",
                "must be the path of a .mmdb file (or leave it out to download the database)",
            );
        }
        if let Some(url) = &g.url
            && !valid_download_url(url)
        {
            self.error(
                "settings.geoip.url",
                "must be an https:// address (http:// only for localhost) without spaces",
            );
        }
        if !g.enabled {
            if g.path.is_some() {
                self.warn(
                    "settings.geoip.path",
                    "geoip.path is set but geoip.enabled is false, so no country lookups happen",
                );
            }
            if g.url.is_some() {
                self.warn(
                    "settings.geoip.url",
                    "geoip.url is set but geoip.enabled is false, so nothing is downloaded",
                );
            }
        }
        if g.path.is_some() && g.url.is_some() {
            self.error(
                "settings.geoip.path",
                "use either `path` (a database file on this host) or `url` (a download), not both",
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::valid_download_url;

    fn paths(geoip: &str) -> Vec<String> {
        let text = format!(r#"{{ "version": 1, "settings": {{ "geoip": {geoip} }} }}"#);
        let config: crate::Config = serde_json::from_str(&text).expect("model");
        crate::validate(&config)
            .into_iter()
            .filter(|i| i.path.starts_with("settings.geoip"))
            .map(|i| i.path)
            .collect()
    }

    #[test]
    fn defaults_and_either_source_are_fine() {
        assert!(paths("{}").is_empty());
        assert!(paths(r#"{ "enabled": false }"#).is_empty());
        assert!(paths(r#"{ "enabled": true, "path": "geo/country.mmdb" }"#).is_empty());
        assert!(paths(r#"{ "enabled": true, "url": "https://example.net/c.mmdb.gz" }"#).is_empty());
    }

    #[test]
    fn geoip_is_off_by_default() {
        let config: crate::Config = serde_json::from_str(r#"{ "version": 1 }"#).expect("model");
        assert!(!config.settings.geoip.enabled);
        let text = serde_json::to_string(&config.settings.geoip).expect("json");
        assert_eq!(text, "{}");
    }

    #[test]
    fn a_path_or_url_alone_warns_and_does_not_enable() {
        assert_eq!(
            paths(r#"{ "path": "geo/country.mmdb" }"#),
            ["settings.geoip.path"]
        );
        assert_eq!(
            paths(r#"{ "url": "https://example.net/c.mmdb.gz" }"#),
            ["settings.geoip.url"]
        );
        let config: crate::Config = serde_json::from_str(
            r#"{ "version": 1, "settings": { "geoip": { "path": "a.mmdb" } } }"#,
        )
        .expect("model");
        assert!(!config.settings.geoip.enabled);
    }

    #[test]
    fn bad_values_and_both_sources_are_errors() {
        assert_eq!(
            paths(r#"{ "enabled": true, "path": " " }"#),
            ["settings.geoip.path"]
        );
        assert_eq!(
            paths(r#"{ "enabled": true, "url": "http://example.net/c.mmdb" }"#),
            ["settings.geoip.url"]
        );
        assert_eq!(
            paths(r#"{ "enabled": true, "path": "a.mmdb", "url": "https://example.net/c.mmdb" }"#),
            ["settings.geoip.path"]
        );
    }

    #[test]
    fn the_old_database_key_is_still_refused() {
        let value: serde_json::Value = serde_json::from_str(
            r#"{ "version": 1, "settings": { "geoip": { "database": "x.mmdb" } } }"#,
        )
        .expect("json");
        let issues = crate::removed::check(&value);
        assert!(issues.iter().any(|i| i.path == "settings.geoip.database"));
    }

    #[test]
    fn download_urls() {
        assert!(valid_download_url(
            "https://download.db-ip.com/free/x.mmdb.gz"
        ));
        assert!(valid_download_url(
            "https://user:key@download.maxmind.com/geoip/databases/GeoLite2-Country/download?suffix=tar.gz"
        ));
        assert!(valid_download_url("http://127.0.0.1:8080/c.mmdb"));
        assert!(valid_download_url("http://localhost/c.mmdb"));
        assert!(!valid_download_url("http://example.com/c.mmdb"));
        assert!(!valid_download_url("ftp://example.com/c.mmdb"));
        assert!(!valid_download_url("https://"));
        assert!(!valid_download_url("https://exa mple.com/c.mmdb"));
        assert!(!valid_download_url("example.com/c.mmdb"));
    }
}
