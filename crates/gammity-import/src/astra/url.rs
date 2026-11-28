//! Astra addresses: `scheme://rest#option&key=value`.

/// One parsed address.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Address {
    /// The scheme in lowercase (`udp`, `http`, `dvb`, ...).
    pub(crate) scheme: String,
    /// Everything between `scheme://` and `#`.
    pub(crate) rest: String,
    /// The address without the options (`scheme://rest`).
    pub(crate) base: String,
    /// The options in order: key (lowercase) and value (`None` for a bare flag).
    pub(crate) options: Vec<(String, Option<String>)>,
}

impl Address {
    /// Parses `text`; `None` when it has no `scheme://`.
    pub(crate) fn parse(text: &str) -> Option<Self> {
        let text = text.trim();
        let (base, fragment) = match text.split_once('#') {
            Some((b, f)) => (b, Some(f)),
            None => (text, None),
        };
        let (scheme, rest) = base.split_once("://")?;
        if scheme.is_empty()
            || !scheme
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '+' || c == '-' || c == '.')
        {
            return None;
        }
        let options = fragment
            .map(|f| {
                f.split('&')
                    .filter(|p| !p.is_empty())
                    .map(|part| match part.split_once('=') {
                        Some((k, v)) => (decode(k).to_ascii_lowercase(), Some(decode(v))),
                        None => (decode(part).to_ascii_lowercase(), None),
                    })
                    .collect()
            })
            .unwrap_or_default();
        Some(Self {
            scheme: scheme.to_ascii_lowercase(),
            rest: rest.to_owned(),
            base: format!("{}://{rest}", scheme.to_ascii_lowercase()),
            options,
        })
    }

    /// Removes and returns option `key`: `Some(None)` for a bare flag, `Some(Some(v))` for a
    /// value, `None` when absent. Every occurrence is removed; the last one wins.
    pub(crate) fn take(&mut self, key: &str) -> Option<Option<String>> {
        let mut found = None;
        self.options.retain(|(k, v)| {
            if k == key {
                found = Some(v.clone());
                false
            } else {
                true
            }
        });
        found
    }

    /// Removes the options whose key starts with `prefix`, returning `(rest of key, value)`.
    pub(crate) fn take_prefixed(&mut self, prefix: &str) -> Vec<(String, Option<String>)> {
        let mut found = Vec::new();
        self.options.retain(|(k, v)| {
            if let Some(rest) = k.strip_prefix(prefix) {
                found.push((rest.to_owned(), v.clone()));
                false
            } else {
                true
            }
        });
        found
    }
}

/// `host:port` with an optional bracketed IPv6 host and an optional `iface@` prefix:
/// returns `(interface, host, port)`.
pub(crate) fn split_endpoint(authority: &str) -> (Option<&str>, &str, Option<&str>) {
    let (iface, endpoint) = match authority.split_once('@') {
        Some((i, e)) => (Some(i).filter(|i| !i.is_empty()), e),
        None => (None, authority),
    };
    if let Some(rest) = endpoint.strip_prefix('[') {
        return match rest.split_once(']') {
            Some((host, tail)) => (iface, host, tail.strip_prefix(':')),
            None => (iface, endpoint, None),
        };
    }
    match endpoint.rsplit_once(':') {
        Some((host, port)) => (iface, host, Some(port)),
        None => (iface, endpoint, None),
    }
}

/// Percent-decodes `text`; invalid escapes stay as written.
pub(crate) fn decode(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let (Some(hi), Some(lo)) = (hex(bytes[i + 1]), hex(bytes[i + 2]))
        {
            out.push(hi * 16 + lo);
            i += 3;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn hex(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_scheme_rest_and_options() {
        let mut a =
            Address::parse("dvb://a001#pnr=101&cam=cam1&no_sdt&filter~=1,2&map.audio.eng=200")
                .expect("parses");
        assert_eq!(a.scheme, "dvb");
        assert_eq!(a.rest, "a001");
        assert_eq!(a.take("pnr"), Some(Some("101".to_owned())));
        assert_eq!(a.take("no_sdt"), Some(None));
        assert_eq!(a.take("filter~"), Some(Some("1,2".to_owned())));
        assert_eq!(
            a.take_prefixed("map."),
            vec![("audio.eng".to_owned(), Some("200".to_owned()))]
        );
        assert_eq!(a.take("missing"), None);
        assert_eq!(a.options, vec![("cam".to_owned(), Some("cam1".to_owned()))]);
        assert!(Address::parse("no scheme").is_none());
    }

    #[test]
    fn endpoints() {
        assert_eq!(
            split_endpoint("eth1@239.1.1.1:1234"),
            (Some("eth1"), "239.1.1.1", Some("1234"))
        );
        assert_eq!(
            split_endpoint("enx0@:3745"),
            (Some("enx0"), "", Some("3745"))
        );
        assert_eq!(
            split_endpoint("[ff0e::1]:5000"),
            (None, "ff0e::1", Some("5000"))
        );
        assert_eq!(split_endpoint("host"), (None, "host", None));
        assert_eq!(decode("VLC%2F3.0"), "VLC/3.0");
    }
}
