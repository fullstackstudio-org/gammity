//! Credentials for the tests. There is no anonymous access to the API (not even from
//! localhost), so test configs carry an admin API token ([`add_token`]) and the test clients
//! send it ([`BEARER`]). Configs of real `gammity run` processes also get a user
//! ([`add_user`]), so the first start does not write the default account into the file.

#![allow(dead_code, clippy::unwrap_used, clippy::expect_used)]

use serde_json::{Value, json};

/// The admin API token of the tests.
pub const TOKEN: &str = "gmt_test_admin_token_0123456789abcdef";
/// Its name in `api_tokens`.
pub const TOKEN_NAME: &str = "test-admin";
/// The `Authorization` header value.
pub const BEARER: &str = "Bearer gmt_test_admin_token_0123456789abcdef";
/// The user name and password of [`add_user`].
pub const USER: &str = "test-admin";
pub const PASSWORD: &str = "test-admin-password";
/// An argon2id hash of [`PASSWORD`]; tests only.
pub const USER_HASH: &str = "$argon2id$v=19$m=19456,t=2,p=1$t9xVQrocklpEGc1j0ScYYQ$fftE8Mhr8VSXVHF7gQYhdKVYr1rCv75bkZDk552gGnA";

/// The `api_tokens` entry of [`TOKEN`].
pub fn token_entry() -> Value {
    json!({
        "name": TOKEN_NAME,
        "role": "admin",
        "token_hash": gammity_api::auth::crypto::sha256_hex(TOKEN.as_bytes()),
    })
}

/// Adds the test token to a config (unless it is there already).
pub fn add_token(config: &mut Value) {
    let Some(map) = config.as_object_mut() else {
        return;
    };
    let tokens = map
        .entry("api_tokens")
        .or_insert_with(|| Value::Array(Vec::new()));
    if let Some(list) = tokens.as_array_mut()
        && !list.iter().any(|t| t["name"] == TOKEN_NAME)
    {
        list.push(token_entry());
    }
}

/// Adds a test admin user to a config without users.
pub fn add_user(config: &mut Value) {
    let Some(map) = config.as_object_mut() else {
        return;
    };
    let users = map
        .entry("users")
        .or_insert_with(|| Value::Array(Vec::new()));
    if let Some(list) = users.as_array_mut()
        && list.is_empty()
    {
        list.push(json!({ "name": USER, "password_hash": USER_HASH, "role": "admin" }));
    }
}

/// Whether config text has neither users nor API tokens: such a test relied on the former
/// anonymous localhost administrator and gets the test token instead.
pub fn needs_token(text: &str) -> bool {
    serde_json::from_str::<Value>(text).is_ok_and(|v| {
        let empty = |key: &str| {
            v.get(key)
                .and_then(Value::as_array)
                .is_none_or(Vec::is_empty)
        };
        v.is_object() && empty("users") && empty("api_tokens")
    })
}

/// Config text with the test token added (text that is not a JSON object is left alone).
pub fn with_token(text: &str) -> String {
    match serde_json::from_str::<Value>(text) {
        Ok(mut value) if value.is_object() => {
            add_token(&mut value);
            serde_json::to_string_pretty(&value).unwrap()
        }
        _ => text.to_owned(),
    }
}

/// Config text with the test token and (without users) the test user added.
pub fn with_token_and_user(text: &str) -> String {
    match serde_json::from_str::<Value>(text) {
        Ok(mut value) if value.is_object() => {
            add_token(&mut value);
            add_user(&mut value);
            serde_json::to_string_pretty(&value).unwrap()
        }
        _ => text.to_owned(),
    }
}

/// Whether a test client should add the token to a request: API routes (and `/metrics`)
/// without credentials of their own. Play routes are left alone (their access policy must
/// not see a logged-in caller the test did not ask for).
pub fn wants_token(uri: &str, headers: &[(&str, &str)]) -> bool {
    (uri.starts_with("/api/") || uri.starts_with("/metrics")) && !has_credentials(headers)
}

/// Whether request headers already carry credentials.
pub fn has_credentials(headers: &[(&str, &str)]) -> bool {
    headers.iter().any(|(name, _)| {
        name.eq_ignore_ascii_case("authorization") || name.eq_ignore_ascii_case("cookie")
    })
}
