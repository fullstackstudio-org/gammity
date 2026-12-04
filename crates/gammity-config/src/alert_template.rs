//! The template syntax of alert exporters (AD-43): text with `{{field}}` placeholders and
//! nothing else, no logic and no escaping syntax. This module only knows the grammar and the
//! field names, so the validator can check a template; rendering is in `gammity-api`.

/// The fields a template can use, in the order the documentation lists them.
pub const FIELDS: [&str; 14] = [
    "event",
    "stream",
    "stream_name",
    "part",
    "input",
    "from",
    "reason",
    "value",
    "time",
    "host",
    "version",
    "url",
    "rule",
    "severity",
];

/// Whether a `Content-Type` names JSON (`application/json`, `text/json`, `application/x+json`):
/// the values of a template are then escaped as JSON string contents.
#[must_use]
pub fn is_json_content_type(content_type: &str) -> bool {
    let media = content_type
        .split(';')
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    media == "application/json" || media == "text/json" || media.ends_with("+json")
}

/// One piece of a template.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Segment<'a> {
    /// Literal text.
    Text(&'a str),
    /// A field, one of [`FIELDS`].
    Field(&'a str),
}

/// Splits `source` into text and fields. `{{ name }}` may have spaces inside the braces. A
/// `}}` without an opening `{{` is plain text.
///
/// # Errors
///
/// An unknown field name or a `{{` that is never closed, described for people.
pub fn scan(source: &str) -> Result<Vec<Segment<'_>>, String> {
    let mut out = Vec::new();
    let mut rest = source;
    while let Some(start) = rest.find("{{") {
        if start > 0 {
            out.push(Segment::Text(&rest[..start]));
        }
        let after = &rest[start + 2..];
        let Some(end) = after.find("}}") else {
            return Err("a \"{{\" is never closed by \"}}\"".to_owned());
        };
        let name = after[..end].trim();
        if !FIELDS.contains(&name) {
            return Err(format!(
                "unknown template field {name:?}; the fields are {}",
                FIELDS.join(", ")
            ));
        }
        out.push(Segment::Field(name));
        rest = &after[end + 2..];
    }
    if !rest.is_empty() {
        out.push(Segment::Text(rest));
    }
    Ok(out)
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn text_and_fields_alternate() {
        let s = scan("a {{event}} on {{ stream }}!").unwrap();
        assert_eq!(
            s,
            vec![
                Segment::Text("a "),
                Segment::Field("event"),
                Segment::Text(" on "),
                Segment::Field("stream"),
                Segment::Text("!"),
            ]
        );
    }

    #[test]
    fn a_template_without_fields_is_one_text() {
        assert_eq!(
            scan("hello }} world").unwrap(),
            vec![Segment::Text("hello }} world")]
        );
        assert!(scan("").unwrap().is_empty());
    }

    #[test]
    fn unknown_fields_and_unclosed_braces_are_errors() {
        let e = scan("{{evnt}}").unwrap_err();
        assert!(e.contains("\"evnt\""), "{e}");
        assert!(e.contains("stream_name"), "{e}");
        assert!(scan("x {{event").unwrap_err().contains("never closed"));
        assert!(scan("{{}}").is_err());
    }

    #[test]
    fn json_content_types() {
        assert!(is_json_content_type("application/json"));
        assert!(is_json_content_type("Application/JSON; charset=utf-8"));
        assert!(is_json_content_type("application/cloudevents+json"));
        assert!(!is_json_content_type("text/plain"));
        assert!(!is_json_content_type("application/x-www-form-urlencoded"));
    }

    #[test]
    fn every_field_is_accepted() {
        for f in FIELDS {
            assert_eq!(
                scan(&format!("{{{{{f}}}}}")).unwrap(),
                vec![Segment::Field(f)]
            );
        }
    }
}
