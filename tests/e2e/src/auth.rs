//! Credentials of the end-to-end tests. The API has no anonymous access (not even from
//! localhost), so every config the harness writes carries an admin API token and a user
//! (with a user the first start does not write the default account), and the HTTP helpers
//! send the token on API requests ([`header_for`]).

/// The admin API token of the tests.
pub const TOKEN: &str = "gmt_test_admin_token_0123456789abcdef";
/// SHA-256 of [`TOKEN`] (what `api_tokens[].token_hash` holds).
pub const TOKEN_HASH: &str = "399e39ec3c1b3a33b6fefb47cdd85593b9c954794d6b24dbbbaf2387bbc7a0cb";
/// An argon2id hash of `test-admin-password`; tests only.
pub const USER_HASH: &str = "$argon2id$v=19$m=19456,t=2,p=1$t9xVQrocklpEGc1j0ScYYQ$fftE8Mhr8VSXVHF7gQYhdKVYr1rCv75bkZDk552gGnA";

/// Adds the test token and (without users) a test admin user to a config.
pub fn add_credentials(config: &mut serde_json::Value) {
    let Some(map) = config.as_object_mut() else {
        return;
    };
    let tokens = map
        .entry("api_tokens")
        .or_insert_with(|| serde_json::Value::Array(Vec::new()));
    if let Some(list) = tokens.as_array_mut() {
        list.push(serde_json::json!({
            "name": "test-admin", "role": "admin", "token_hash": TOKEN_HASH
        }));
    }
    let users = map
        .entry("users")
        .or_insert_with(|| serde_json::Value::Array(Vec::new()));
    if let Some(list) = users.as_array_mut()
        && list.is_empty()
    {
        list.push(serde_json::json!({
            "name": "test-admin", "role": "admin", "password_hash": USER_HASH
        }));
    }
}

/// The `Authorization` header line (with CRLF) for a request to `path`: API routes and
/// `/metrics` get the token, play routes nothing.
pub fn header_for(path: &str) -> String {
    if path.starts_with("/api/") || path.starts_with("/metrics") {
        format!("Authorization: Bearer {TOKEN}\r\n")
    } else {
        String::new()
    }
}
