//! Configuration types, JSON schema, validation and the config store for gammity.
//!
//! The config is one JSON file. This crate owns its model ([`model`]), the generated JSON
//! schema ([`schema`]), loading with path-aware errors ([`load`]), semantic validation
//! ([`validate`]), the pure diff between two configs ([`diff`]) and the [`ConfigStore`] that
//! owns the running config, reloads it and watches the file ([`store`], [`watch`]). It
//! contains no network or stream runtime code: applying a diff is the runtime's job.

pub mod alert_template;
pub mod base32;
pub mod changed_defaults;
pub mod custom_table;
pub mod diff;
pub mod document;
pub mod effective;
pub mod extra_args;
pub mod fallback;
pub mod history;
pub mod ids;
pub mod inline;
pub mod load;
pub mod model;
pub mod nodes;
#[doc(hidden)]
pub mod pin;
pub mod profile;
pub mod redact;
pub mod removed;
pub mod rename;
pub mod schema;
pub mod secret;
pub mod shared;
pub mod store;
pub mod url_options;
pub mod validate;
pub mod watch;
pub mod write;

pub use diff::{
    AdapterChange, AdapterDiff, ConfigDiff, MuxChange, MuxDiff, Section, SectionAction,
    SectionDiff, ServiceChange, ServiceDiff, StreamChange, StreamDiff, diff,
};
pub use document::Draft;
pub use effective::{
    DerivedEpgSource, DerivedPart, DerivedStream, Effective, Markers, MetaFill, Origin, Overlay,
    Part, PartMarker, Stage, StageMarker, StagedMux, StagedStream,
};
pub use history::{ConfigHistory, NewVersion, Version, VersionSource, VersionSummary, data_dir};
pub use load::{ConfigError, Loaded, load_file, load_str, load_value, parse_str, parse_value};
pub use model::Config;
pub use rename::{IdKind, IdRename, rename_id, rename_id_json, rename_ids_json};
pub use schema::{json_schema, json_schema_pretty};
pub use secret::{Secret, SecretError, SecretKind};
pub use store::{
    AppliedMutation, ChangeSource, ConfigEvent, ConfigProblem, ConfigSnapshot, ConfigStatus,
    ConfigStore, ExtraCheck, MutationError, MutationMeta, ReloadOutcome, Revision, SharedTag,
};
pub use validate::{Issue, Severity, has_errors, validate};
pub use watch::{ConfigWatcher, DEBOUNCE, WatchError};
