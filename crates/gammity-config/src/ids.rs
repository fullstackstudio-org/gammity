//! Readable, unique ids for new entries (streams, adapters, outputs, ...).
//!
//! The dashboard prefills every new entry with an id built by these rules, and the API builds the
//! same id when a create request has none. The rules are mirrored in `ui/src/lib/ids.ts`; both
//! sides are tested with the same cases.
//!
//! * [`slug_id`]: `Sky News HD` becomes `sky-news-hd` (lowercase letters and digits, any run of
//!   other characters is one `-`, at most [`MAX_ID_LEN`] characters).
//! * [`unique_id`]: the base, else `base-2`, `base-3`, ... (what a typed entry such as an output
//!   starts with: `hls`, `hls-2`).
//! * [`numbered_id`]: `base-1`, `base-2`, ... (what an entry without a name starts with:
//!   `stream-1`).
//! * [`id_from_name`]: the slug of the name when there is one, else the numbered noun.

use std::collections::HashSet;

/// The longest id (the schema pattern `^[a-z0-9][a-z0-9_-]{0,63}$`).
pub const MAX_ID_LEN: usize = 64;

/// Whether `id` follows the id rule of the config: `^[a-z0-9][a-z0-9_-]{0,63}$`.
#[must_use]
pub fn is_valid_id(id: &str) -> bool {
    let mut chars = id.chars();
    let Some(first) = chars.next() else {
        return false;
    };
    id.len() <= MAX_ID_LEN
        && (first.is_ascii_lowercase() || first.is_ascii_digit())
        && chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_' || c == '-')
}

/// A Latin letter with its accent stripped (`é` -> `e`, `ß` -> `ss`); other characters stay.
fn fold(c: char) -> Option<&'static str> {
    Some(match c {
        'à' | 'á' | 'â' | 'ã' | 'ä' | 'å' | 'ā' | 'ă' | 'ą' => "a",
        'ç' | 'ć' | 'ĉ' | 'ċ' | 'č' => "c",
        'ď' | 'đ' => "d",
        'è' | 'é' | 'ê' | 'ë' | 'ē' | 'ĕ' | 'ė' | 'ę' | 'ě' => "e",
        'ĝ' | 'ğ' | 'ġ' | 'ģ' => "g",
        'ì' | 'í' | 'î' | 'ï' | 'ĩ' | 'ī' | 'ĭ' | 'į' | 'ı' => "i",
        'ĺ' | 'ļ' | 'ľ' | 'ł' => "l",
        'ñ' | 'ń' | 'ņ' | 'ň' => "n",
        'ò' | 'ó' | 'ô' | 'õ' | 'ö' | 'ø' | 'ō' | 'ŏ' | 'ő' => "o",
        'ŕ' | 'ŗ' | 'ř' => "r",
        'ś' | 'ŝ' | 'ş' | 'š' => "s",
        'ţ' | 'ť' => "t",
        'ù' | 'ú' | 'û' | 'ü' | 'ũ' | 'ū' | 'ŭ' | 'ů' | 'ű' | 'ų' => "u",
        'ý' | 'ÿ' | 'ŷ' => "y",
        'ź' | 'ż' | 'ž' => "z",
        'ß' => "ss",
        'æ' => "ae",
        'œ' => "oe",
        _ => return None,
    })
}

/// `Sky News HD` -> `sky-news-hd`: lowercase letters and digits, runs of anything else become one
/// `-`, accents of Latin letters are dropped. Empty when the text has no letter or digit.
#[must_use]
pub fn slug_id(text: &str) -> String {
    let mut out = String::new();
    let mut gap = false;
    for c in text.chars().flat_map(char::to_lowercase) {
        let folded = fold(c);
        let piece = folded.map_or_else(|| c.to_string(), str::to_owned);
        for p in piece.chars() {
            if p.is_ascii_lowercase() || p.is_ascii_digit() {
                if gap && !out.is_empty() {
                    out.push('-');
                }
                gap = false;
                out.push(p);
            } else {
                gap = true;
            }
        }
    }
    out.truncate(MAX_ID_LEN);
    while out.ends_with('-') {
        out.pop();
    }
    out
}

fn set_of<I>(taken: I) -> HashSet<String>
where
    I: IntoIterator,
    I::Item: AsRef<str>,
{
    taken.into_iter().map(|t| t.as_ref().to_owned()).collect()
}

/// `base`, else `base-2`, `base-3`, ...: the first not in `taken`. `base` is used as it is (no
/// slug); empty gives `item`.
#[must_use]
pub fn unique_id<I>(base: &str, taken: I) -> String
where
    I: IntoIterator,
    I::Item: AsRef<str>,
{
    let used = set_of(taken);
    let root: String = if base.is_empty() {
        "item".to_owned()
    } else {
        base.chars().take(MAX_ID_LEN - 4).collect()
    };
    if !used.contains(&root) {
        return root;
    }
    (2_u32..)
        .map(|n| format!("{root}-{n}"))
        .find(|id| !used.contains(id))
        .unwrap_or(root)
}

/// `base-1`, `base-2`, ...: the first not in `taken` (what a new entry without a name starts
/// with). `base` is slugged first; empty gives `item`.
#[must_use]
pub fn numbered_id<I>(base: &str, taken: I) -> String
where
    I: IntoIterator,
    I::Item: AsRef<str>,
{
    let used = set_of(taken);
    let slug = slug_id(base);
    let root: String = if slug.is_empty() {
        "item".to_owned()
    } else {
        slug.chars().take(MAX_ID_LEN - 5).collect()
    };
    (1_u32..)
        .map(|n| format!("{root}-{n}"))
        .find(|id| !used.contains(id))
        .unwrap_or(root)
}

/// The id of a new entry: the slug of its `name` (made unique), else `noun-1`, `noun-2`, ...
#[must_use]
pub fn id_from_name<I>(name: Option<&str>, noun: &str, taken: I) -> String
where
    I: IntoIterator,
    I::Item: AsRef<str>,
{
    let taken = set_of(taken);
    match name.map(slug_id).filter(|s| !s.is_empty()) {
        Some(slug) => unique_id(&slug, &taken),
        None => numbered_id(noun, &taken),
    }
}

/// What a typed entry (input, output) of `tag` is called: its type, with `http_ts` shortened to
/// `http`.
#[must_use]
pub fn type_base(tag: &str) -> String {
    match tag {
        "http_ts" => "http".to_owned(),
        other if is_valid_id(other) => other.to_owned(),
        other => slug_id(other),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // The same cases are in `ui/test/ids.test.ts`.
    #[test]
    fn slugs() {
        assert_eq!(slug_id("Sky News HD"), "sky-news-hd");
        assert_eq!(slug_id("NPO 1"), "npo-1");
        assert_eq!(slug_id("  Één  &  Twee!! "), "een-twee");
        assert_eq!(slug_id("Straße Œuvre"), "strasse-oeuvre");
        assert_eq!(slug_id("---"), "");
        assert_eq!(slug_id("日本語"), "");
        let long = slug_id(&"x".repeat(100));
        assert_eq!(long.len(), 64);
        assert!(is_valid_id(&long));
        // A cut inside a run of dashes leaves no dash at the end.
        let cut = slug_id(&format!("{} y", "x".repeat(63)));
        assert_eq!(cut, "x".repeat(63));
        assert!(is_valid_id(&cut));
    }

    #[test]
    fn unique() {
        assert_eq!(unique_id("hls", Vec::<String>::new()), "hls");
        assert_eq!(unique_id("hls", ["hls"]), "hls-2");
        assert_eq!(unique_id("hls", ["hls", "hls-2", "hls-3"]), "hls-4");
        assert_eq!(unique_id("udp", ["hls"]), "udp");
        assert_eq!(unique_id("", Vec::<String>::new()), "item");
        let long = "a".repeat(64);
        // A base is cut to leave room for a number.
        let id = unique_id(&long, Vec::<String>::new());
        assert_eq!(id, "a".repeat(60));
        let next = unique_id(&long, [id.as_str()]);
        assert_eq!(next, format!("{}-2", "a".repeat(60)));
        assert!(is_valid_id(&next), "{next}");
    }

    #[test]
    fn numbered() {
        assert_eq!(numbered_id("newcamd", Vec::<String>::new()), "newcamd-1");
        assert_eq!(
            numbered_id("newcamd", ["newcamd-1", "newcamd-2"]),
            "newcamd-3"
        );
        assert_eq!(
            numbered_id("Key Provider", Vec::<String>::new()),
            "key-provider-1"
        );
        assert_eq!(numbered_id("", Vec::<String>::new()), "item-1");
        let id = numbered_id(&"a".repeat(100), Vec::<String>::new());
        assert!(is_valid_id(&id), "{id}");
    }

    #[test]
    fn from_name() {
        assert_eq!(
            id_from_name(Some("NPO 1"), "stream", Vec::<String>::new()),
            "npo-1"
        );
        assert_eq!(id_from_name(Some("NPO 1"), "stream", ["npo-1"]), "npo-1-2");
        assert_eq!(
            id_from_name(None, "stream", Vec::<String>::new()),
            "stream-1"
        );
        assert_eq!(id_from_name(Some("  "), "stream", ["stream-1"]), "stream-2");
        assert_eq!(
            id_from_name(Some("***"), "adapter", Vec::<String>::new()),
            "adapter-1"
        );
    }

    #[test]
    fn type_bases() {
        assert_eq!(type_base("http_ts"), "http");
        assert_eq!(type_base("hls"), "hls");
        assert_eq!(type_base("rtmp_push"), "rtmp_push");
        assert_eq!(type_base("UDP Out"), "udp-out");
    }

    #[test]
    fn valid() {
        assert!(is_valid_id("a"));
        assert!(is_valid_id("npo-1"));
        assert!(is_valid_id("a_b"));
        assert!(!is_valid_id(""));
        assert!(!is_valid_id("-a"));
        assert!(!is_valid_id("A"));
        assert!(!is_valid_id(&"a".repeat(65)));
    }
}
