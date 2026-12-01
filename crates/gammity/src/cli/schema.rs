//! `gammity schema`: print the JSON schema of the configuration file.

use std::io::Write;

/// Print the schema to stdout. Regenerate the checked-in copy with
/// `cargo run -p gammity -- schema > schema/gammity.schema.json`. With `extra_args`, print the
/// allow-list of the transcoder `extra_args` instead; regenerate the dashboard's copy with
/// `cargo run -p gammity -- schema --extra-args > ui/src/lib/transcode/extra-args.json`.
pub fn run(extra_args: bool) -> std::io::Result<()> {
    let text = if extra_args {
        gammity_config::extra_args::table_json_pretty()
    } else {
        gammity_config::json_schema_pretty()
    };
    std::io::stdout().lock().write_all(text.as_bytes())
}
