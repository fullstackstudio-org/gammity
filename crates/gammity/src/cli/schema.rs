//! `gammity schema`: print the JSON schema of the configuration file.

use std::io::Write;

/// Print the schema to stdout. Regenerate the checked-in copy with
/// `cargo run -p gammity -- schema > schema/gammity.schema.json`.
pub fn run() -> std::io::Result<()> {
    std::io::stdout()
        .lock()
        .write_all(gammity_config::json_schema_pretty().as_bytes())
}
