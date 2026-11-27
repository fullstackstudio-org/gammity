//! Prints the JSON schema of the API types; `scripts/gen-ui-types.sh` turns it into
//! `ui/src/lib/api-types.ts`.

fn main() {
    print!("{}", gammity_api::dto::api_schema_pretty());
}
