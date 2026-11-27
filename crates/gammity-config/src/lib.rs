//! Configuration types, JSON schema and validation for gammity.
//!
//! The config is one JSON file. This crate owns its model ([`model`]), the generated JSON
//! schema ([`schema`]), loading with path-aware errors ([`load`]) and semantic validation
//! ([`validate`]). It contains no network or runtime code.

pub mod load;
pub mod model;
pub mod schema;
pub mod secret;
pub mod validate;

pub use load::{ConfigError, Loaded, load_file, load_str, load_value, parse_str, parse_value};
pub use model::Config;
pub use schema::{json_schema, json_schema_pretty};
pub use secret::{Secret, SecretError, SecretKind};
pub use validate::{Issue, Severity, has_errors, validate};
