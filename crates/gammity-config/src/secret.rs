//! The `Secret` type: a string that never shows up in `Debug` output and that may be an
//! `${env:NAME}` reference which is only resolved at the moment of use.

use std::{borrow::Cow, fmt};

use schemars::{JsonSchema, Schema, SchemaGenerator, json_schema};
use serde::{Deserialize, Serialize};

const ENV_PREFIX: &str = "${env:";

/// How the raw value of a [`Secret`] is to be interpreted.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SecretKind<'a> {
    /// A literal value, used as-is.
    Literal,
    /// A reference to an environment variable, resolved at use.
    Env(&'a str),
    /// Looks like a reference (contains `${`) but is not a valid `${env:NAME}`.
    Invalid,
}

/// Error returned when a secret cannot be resolved.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SecretError {
    /// The value contains `${` but is not a valid `${env:NAME}` reference.
    InvalidReference,
    /// The referenced environment variable is not set (or not valid unicode).
    EnvNotSet(String),
}

impl fmt::Display for SecretError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidReference => write!(
                f,
                "invalid reference, use the form ${{env:NAME}} where NAME consists of letters, digits and _"
            ),
            Self::EnvNotSet(name) => write!(f, "environment variable {name} is not set"),
        }
    }
}

impl std::error::Error for SecretError {}

/// A sensitive configuration value.
///
/// - `Debug` prints `***`, so a config can be logged without leaking secrets.
/// - Serialization keeps the raw text, so an `${env:NAME}` reference survives a write-back.
/// - Resolution of references happens only in [`Secret::resolve`].
///
/// A value is a reference only when the whole string is `${env:NAME}`; there is no partial
/// interpolation and no escape syntax.
#[derive(Clone, PartialEq, Eq)]
pub struct Secret(String);

impl Secret {
    /// Wrap a raw value (a literal or an `${env:NAME}` reference).
    pub fn new(raw: impl Into<String>) -> Self {
        Self(raw.into())
    }

    /// The text exactly as written in the config file. Do not log this.
    #[must_use]
    pub fn raw(&self) -> &str {
        &self.0
    }

    /// Classify the raw value.
    #[must_use]
    pub fn kind(&self) -> SecretKind<'_> {
        if let Some(rest) = self.0.strip_prefix(ENV_PREFIX) {
            return match rest.strip_suffix('}') {
                Some(name) if is_env_name(name) => SecretKind::Env(name),
                _ => SecretKind::Invalid,
            };
        }
        if self.0.contains("${") {
            SecretKind::Invalid
        } else {
            SecretKind::Literal
        }
    }

    /// The literal value, or `None` when this is an environment reference.
    #[must_use]
    pub fn literal(&self) -> Option<&str> {
        matches!(self.kind(), SecretKind::Literal).then_some(self.0.as_str())
    }

    /// Resolve using the process environment.
    pub fn resolve(&self) -> Result<Cow<'_, str>, SecretError> {
        self.resolve_with(|name| std::env::var(name).ok())
    }

    /// Resolve using a custom lookup (used by tests and by callers that snapshot the environment).
    pub fn resolve_with(
        &self,
        lookup: impl Fn(&str) -> Option<String>,
    ) -> Result<Cow<'_, str>, SecretError> {
        match self.kind() {
            SecretKind::Literal => Ok(Cow::Borrowed(&self.0)),
            SecretKind::Env(name) => lookup(name)
                .map(Cow::Owned)
                .ok_or_else(|| SecretError::EnvNotSet(name.to_owned())),
            SecretKind::Invalid => Err(SecretError::InvalidReference),
        }
    }
}

fn is_env_name(name: &str) -> bool {
    let mut chars = name.chars();
    matches!(chars.next(), Some(c) if c.is_ascii_alphabetic() || c == '_')
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
}

impl fmt::Debug for Secret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Secret(***)")
    }
}

impl Serialize for Secret {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.0)
    }
}

impl<'de> Deserialize<'de> for Secret {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        String::deserialize(deserializer).map(Self)
    }
}

impl JsonSchema for Secret {
    fn schema_name() -> Cow<'static, str> {
        "Secret".into()
    }

    fn json_schema(_: &mut SchemaGenerator) -> Schema {
        json_schema!({
            "type": "string",
            "description": "A secret value. Either a literal or a reference `${env:NAME}` to an environment variable that is resolved when the value is used."
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn debug_hides_value() {
        let secret = Secret::new("hunter2hunter2");
        assert_eq!(format!("{secret:?}"), "Secret(***)");
        assert!(!format!("{:#?}", Some(secret)).contains("hunter2"));
    }

    #[test]
    fn serialization_keeps_reference() {
        let secret = Secret::new("${env:SRT_PASS}");
        assert_eq!(
            serde_json::to_string(&secret).unwrap(),
            "\"${env:SRT_PASS}\""
        );
    }

    #[test]
    fn classifies_values() {
        assert_eq!(Secret::new("plain").kind(), SecretKind::Literal);
        assert_eq!(Secret::new("${env:A_1}").kind(), SecretKind::Env("A_1"));
        assert_eq!(Secret::new("${env:}").kind(), SecretKind::Invalid);
        assert_eq!(Secret::new("${env:1A}").kind(), SecretKind::Invalid);
        assert_eq!(Secret::new("x${env:A}").kind(), SecretKind::Invalid);
        assert_eq!(Secret::new("${HOME}").kind(), SecretKind::Invalid);
    }

    #[test]
    fn resolves_only_at_use() {
        let secret = Secret::new("${env:NAME}");
        let found = secret.resolve_with(|n| (n == "NAME").then(|| "value".to_owned()));
        assert_eq!(found.unwrap(), "value");
        assert_eq!(
            secret.resolve_with(|_| None),
            Err(SecretError::EnvNotSet("NAME".to_owned()))
        );
        assert_eq!(Secret::new("lit").resolve().unwrap(), "lit");
    }
}
