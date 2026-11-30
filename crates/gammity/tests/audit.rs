//! The audit log end to end (AD-41): every family of mutating routes writes exactly one
//! record with the right actor and action, logins and file edits are recorded, secrets never
//! reach the files, the log is for administrators only, and a log that cannot be written
//! never fails the action.

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::net::SocketAddr;
use std::time::Duration;

use argon2::password_hash::PasswordHasher;
use argon2::{Algorithm, Argon2, Params, Version};
use axum::body::Body;
use axum::extract::ConnectInfo;
use axum::http::{Method, Request, StatusCode, header};
use common::{Reply, Server, fixture};
use http_body_util::BodyExt;
use serde_json::{Value, json};
use tower::ServiceExt;

const PASSWORD: &str = "correct horse battery staple";
const SECRET: &str = "play-secret-that-must-never-be-logged";
const NEW_SECRET: &str = "second-secret-that-must-never-be-logged";

fn hash(password: &str) -> String {
    let params = Params::new(8, 1, 1, None).unwrap();
    Argon2::new(Algorithm::Argon2id, Version::V0x13, params)
        .hash_password(password.as_bytes())
        .unwrap()
        .to_string()
}

struct Tokens {
    admin: String,
    operator: String,
    observer: String,
}

fn stream(id: &str) -> Value {
    json!({
        "id": id,
        "inputs": [{ "type": "file", "id": "f", "path": fixture("h264_aac_spts.ts") }],
        "outputs": [{ "type": "http_ts", "id": "http" }]
    })
}

fn config(settings: &Value) -> (String, Tokens) {
    let (admin, admin_hash) = gammity_api::auth::new_api_token().unwrap();
    let (operator, operator_hash) = gammity_api::auth::new_api_token().unwrap();
    let (observer, observer_hash) = gammity_api::auth::new_api_token().unwrap();
    let config = json!({
        "version": 1,
        // The secret of the tests: the token of a static access backend.
        "auth": { "backends": [{ "type": "static", "id": "list", "tokens": [{ "token": SECRET }] }] },
        "settings": settings,
        "users": [{ "name": "ann", "role": "admin", "password_hash": hash(PASSWORD) }],
        "api_tokens": [
            { "name": "root", "role": "admin", "token_hash": admin_hash },
            { "name": "ops", "role": "operator", "token_hash": operator_hash },
            { "name": "look", "role": "observer", "token_hash": observer_hash },
        ],
        "streams": [stream("a"), stream("b")],
    });
    (
        serde_json::to_string_pretty(&config).unwrap(),
        Tokens {
            admin,
            operator,
            observer,
        },
    )
}

/// One request with a Bearer token (and `If-Match` for writes) from `peer`.
async fn call(
    s: &Server,
    token: Option<&str>,
    method: Method,
    uri: &str,
    body: Option<Value>,
    peer: &str,
) -> Reply {
    let writes = !matches!(method, Method::GET | Method::HEAD);
    let mut builder = Request::builder().method(method).uri(uri);
    if let Some(t) = token {
        builder = builder.header(header::AUTHORIZATION, format!("Bearer {t}"));
    }
    if writes {
        builder = builder.header(header::IF_MATCH, s.revision());
    }
    let body = match body {
        Some(v) => {
            builder = builder.header(header::CONTENT_TYPE, "application/json");
            Body::from(v.to_string())
        }
        None => Body::empty(),
    };
    let mut request = builder.body(body).unwrap();
    let peer: SocketAddr = format!("{peer}:50000").parse().unwrap();
    request.extensions_mut().insert(ConnectInfo(peer));
    let response = s.app.clone().oneshot(request).await.unwrap();
    let status = response.status();
    let headers = response.headers().clone();
    let bytes = response.into_body().collect().await.unwrap().to_bytes();
    Reply {
        status,
        headers,
        text: String::from_utf8_lossy(&bytes).into_owned(),
    }
}

/// A write as the admin token; asserts it was accepted.
async fn write(s: &Server, t: &Tokens, method: Method, uri: &str, body: Option<Value>) -> Value {
    let r = call(s, Some(&t.admin), method.clone(), uri, body, "192.0.2.10").await;
    assert!(
        r.status.is_success(),
        "{method} {uri}: {} {}",
        r.status,
        r.text
    );
    r.json()
}

/// Every record of the log, oldest first.
async fn records(s: &Server, t: &Tokens) -> Vec<Value> {
    s.api.audit().flush().await;
    let r = call(
        s,
        Some(&t.admin),
        Method::GET,
        "/api/v1/audit?limit=1000",
        None,
        "192.0.2.10",
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text);
    let mut list = r.json()["data"]["records"].as_array().unwrap().clone();
    list.reverse();
    list
}

/// Runs `f`, which must add exactly one record, and returns it.
async fn one_record(s: &Server, t: &Tokens, what: &str, f: impl AsyncFnOnce()) -> Value {
    let before = records(s, t).await.len();
    f().await;
    let after = records(s, t).await;
    assert_eq!(
        after.len(),
        before + 1,
        "{what} must write exactly one record: {:?}",
        &after[before..]
    );
    after.last().unwrap().clone()
}

fn changes(record: &Value) -> Vec<String> {
    record["changes"]
        .as_array()
        .map(|c| {
            c.iter()
                .map(|c| c["path"].as_str().unwrap().to_owned())
                .collect()
        })
        .unwrap_or_default()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn every_family_of_mutating_routes_writes_one_record() {
    let (text, t) = config(&json!({}));
    let s = Server::start("audit-families", &text).await;
    let admin = |m: Method, uri: &'static str, body: Option<Value>| {
        let (s, t) = (&s, &t);
        async move { write(s, t, m, uri, body).await }
    };

    // PUT /config: the whole config, with the secrets as GET shows them.
    let r = one_record(&s, &t, "PUT /config", async || {
        let current = call(
            &s,
            Some(&t.admin),
            Method::GET,
            "/api/v1/config",
            None,
            "192.0.2.10",
        )
        .await
        .json();
        let mut config = current["data"]["config"].clone();
        config["settings"] = json!({ "update_check": false });
        admin(Method::PUT, "/api/v1/config", Some(config)).await;
    })
    .await;
    assert_eq!(r["action"], "config.put");
    assert_eq!(r["actor"], "token");
    assert_eq!(r["actor_name"], "root");
    assert_eq!(r["role"], "admin");
    assert_eq!(r["ip"], "192.0.2.10");
    assert_eq!(r["result"], "ok");
    assert_eq!(changes(&r), ["settings"]);
    assert_eq!(r["changes"][0]["after"], json!({ "update_check": false }));
    assert_ne!(r["revision_before"], r["revision_after"]);
    assert_eq!(r["revision_after"], s.revision());

    // Streams.
    let r = one_record(&s, &t, "stream create", async || {
        admin(Method::POST, "/api/v1/streams", Some(stream("c"))).await;
    })
    .await;
    assert_eq!(
        (r["action"].as_str(), r["target"].as_str()),
        (Some("stream.create"), Some("c"))
    );
    assert_eq!(changes(&r), ["streams[c]"]);

    let r = one_record(&s, &t, "stream patch", async || {
        admin(
            Method::PATCH,
            "/api/v1/streams/c",
            Some(json!({ "name": "Sea" })),
        )
        .await;
    })
    .await;
    assert_eq!(
        (r["action"].as_str(), r["target"].as_str()),
        (Some("stream.update"), Some("c"))
    );
    assert_eq!(changes(&r), ["streams[c].name"]);
    assert_eq!(r["changes"][0]["after"], "Sea");
    assert!(r["changes"][0].get("before").is_none());

    let mut replacement = stream("c");
    replacement["name"] = json!("Sea 2");
    let r = one_record(&s, &t, "stream put", async || {
        admin(Method::PUT, "/api/v1/streams/c", Some(replacement)).await;
    })
    .await;
    assert_eq!(r["action"], "stream.update");

    for (verb, enabled) in [("disable", false), ("enable", true)] {
        let uri: &'static str = if enabled {
            "/api/v1/streams/c/enable"
        } else {
            "/api/v1/streams/c/disable"
        };
        let r = one_record(&s, &t, verb, async || {
            admin(Method::POST, uri, None).await;
        })
        .await;
        assert_eq!(r["action"], format!("stream.{verb}"));
        assert_eq!(r["target"], "c");
    }

    let r = one_record(&s, &t, "stream rename", async || {
        admin(
            Method::POST,
            "/api/v1/streams/c/rename",
            Some(json!({ "id": "d" })),
        )
        .await;
    })
    .await;
    assert_eq!(
        (r["action"].as_str(), r["target"].as_str()),
        (Some("stream.rename"), Some("c"))
    );

    let r = one_record(&s, &t, "stream restart", async || {
        admin(Method::POST, "/api/v1/streams/a/restart", None).await;
    })
    .await;
    assert_eq!(
        (r["action"].as_str(), r["target"].as_str()),
        (Some("stream.restart"), Some("a"))
    );
    assert!(changes(&r).is_empty());
    assert!(r.get("revision_before").is_none());

    let r = one_record(&s, &t, "stream delete", async || {
        admin(Method::DELETE, "/api/v1/streams/d", None).await;
    })
    .await;
    assert_eq!(
        (r["action"].as_str(), r["target"].as_str()),
        (Some("stream.delete"), Some("d"))
    );

    // Multiplexes.
    let mux = json!({
        "id": "m1", "name": "Mux", "tsid": 1001, "onid": 8720, "network_id": 8720,
        "network_name": "Test Net", "bitrate_kbps": 8000,
        "services": [
            { "stream": "a", "service_id": 101, "lcn": 1 },
            { "stream": "b", "service_id": 102, "lcn": 2 }
        ],
        "outputs": [{ "type": "http_ts", "id": "http" }]
    });
    let r = one_record(&s, &t, "multiplex create", async || {
        admin(Method::POST, "/api/v1/multiplexes", Some(mux)).await;
    })
    .await;
    assert_eq!(
        (r["action"].as_str(), r["target"].as_str()),
        (Some("multiplex.create"), Some("m1")),
        "{}",
        r["changes"]
    );
    let r = one_record(&s, &t, "multiplex patch", async || {
        admin(
            Method::PATCH,
            "/api/v1/multiplexes/m1",
            Some(json!({ "name": "Renamed" })),
        )
        .await;
    })
    .await;
    assert_eq!(r["action"], "multiplex.update");
    assert_eq!(changes(&r), ["multiplexes[m1].name"]);
    let r = one_record(&s, &t, "multiplex disable", async || {
        admin(Method::POST, "/api/v1/multiplexes/m1/disable", None).await;
    })
    .await;
    assert_eq!(r["action"], "multiplex.disable");
    let r = one_record(&s, &t, "multiplex delete", async || {
        admin(Method::DELETE, "/api/v1/multiplexes/m1", None).await;
    })
    .await;
    assert_eq!(r["action"], "multiplex.delete");

    // Adapters (the configuration only; the fake DVB backend is not needed for that).
    let adapter =
        json!({ "id": "a1", "adapter": 0, "tune": { "system": "dvbt", "frequency_mhz": 474 } });
    let r = one_record(&s, &t, "adapter create", async || {
        admin(Method::POST, "/api/v1/adapters", Some(adapter.clone())).await;
    })
    .await;
    assert_eq!(
        (r["action"].as_str(), r["target"].as_str()),
        (Some("adapter.create"), Some("a1"))
    );
    let mut changed = adapter.clone();
    changed["name"] = json!("Mux A");
    let r = one_record(&s, &t, "adapter put", async || {
        admin(Method::PUT, "/api/v1/adapters/a1", Some(changed)).await;
    })
    .await;
    assert_eq!(r["action"], "adapter.update");
    let r = one_record(&s, &t, "adapter delete", async || {
        admin(Method::DELETE, "/api/v1/adapters/a1", None).await;
    })
    .await;
    assert_eq!(r["action"], "adapter.delete");

    // Users: the password hash is a secret and shows as a changed placeholder.
    let r = one_record(&s, &t, "user create", async || {
        admin(
            Method::POST,
            "/api/v1/users",
            Some(
                json!({ "name": "nina", "password": "a-long-enough-password", "role": "observer" }),
            ),
        )
        .await;
    })
    .await;
    assert_eq!(
        (r["action"].as_str(), r["target"].as_str()),
        (Some("user.create"), Some("nina"))
    );
    let r = one_record(&s, &t, "user update", async || {
        admin(
            Method::PUT,
            "/api/v1/users/nina",
            Some(json!({ "role": "operator" })),
        )
        .await;
    })
    .await;
    assert_eq!(r["action"], "user.update");
    assert_eq!(changes(&r), ["users[nina].role"]);
    let r = one_record(&s, &t, "user password", async || {
        admin(
            Method::POST,
            "/api/v1/users/nina/password",
            Some(json!({ "password": "another-long-password" })),
        )
        .await;
    })
    .await;
    assert_eq!(
        (r["action"].as_str(), r["target"].as_str()),
        (Some("user.password"), Some("nina"))
    );
    assert_eq!(changes(&r), ["users[nina].password_hash"]);
    assert_eq!(r["changes"][0]["changed"], true);
    assert_eq!(r["changes"][0]["before"], "***");
    assert_eq!(r["changes"][0]["after"], "***");
    let r = one_record(&s, &t, "user delete", async || {
        admin(Method::DELETE, "/api/v1/users/nina", None).await;
    })
    .await;
    assert_eq!(r["action"], "user.delete");

    // A bulk action is one record that names every id.
    let r = one_record(&s, &t, "bulk disable", async || {
        admin(
            Method::POST,
            "/api/v1/bulk/streams",
            Some(json!({ "action": "disable", "ids": ["a", "b"] })),
        )
        .await;
    })
    .await;
    assert_eq!(r["action"], "stream.disable");
    assert_eq!(r["target"], "a,b");
    assert_eq!(r["detail"]["bulk"], true);
    assert_eq!(r["detail"]["count"], 2);

    // Dry runs and validation change nothing and record nothing.
    let before = records(&s, &t).await.len();
    let plan = call(
        &s,
        Some(&t.admin),
        Method::POST,
        "/api/v1/streams/a/plan",
        Some(json!({ "name": "x" })),
        "192.0.2.10",
    )
    .await;
    assert_eq!(plan.status, StatusCode::OK, "{}", plan.text);
    assert_eq!(records(&s, &t).await.len(), before);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn closing_a_session_is_recorded() {
    let (text, t) = config(&json!({}));
    let s = Server::start("audit-session", &text).await;
    let (_, _conn) = s.open_stream("/play/a", 188).await;
    let sessions = call(
        &s,
        Some(&t.admin),
        Method::GET,
        "/api/v1/sessions",
        None,
        "192.0.2.10",
    )
    .await
    .json();
    let id = sessions["data"][0]["id"]
        .to_string()
        .trim_matches('"')
        .to_owned();
    // An operator may close sessions; the record names the operator.
    let r = one_record(&s, &t, "session close", async || {
        let uri = format!("/api/v1/sessions/{id}");
        let r = call(
            &s,
            Some(&t.operator),
            Method::DELETE,
            &uri,
            None,
            "192.0.2.20",
        )
        .await;
        assert_eq!(r.status, StatusCode::OK, "{}", r.text);
    })
    .await;
    assert_eq!(r["action"], "session.close");
    assert_eq!(r["target"], id);
    assert_eq!(r["actor"], "token");
    assert_eq!(r["actor_name"], "ops");
    assert_eq!(r["role"], "operator");
    assert_eq!(r["ip"], "192.0.2.20");
    // A session that is not there is a failed request: no record.
    let before = records(&s, &t).await.len();
    let r = call(
        &s,
        Some(&t.operator),
        Method::DELETE,
        "/api/v1/sessions/999999",
        None,
        "192.0.2.20",
    )
    .await;
    assert_eq!(r.status, StatusCode::NOT_FOUND);
    assert_eq!(records(&s, &t).await.len(), before);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn logins_are_recorded_and_failed_ones_are_rate_limited() {
    let (text, t) = config(&json!({}));
    let s = Server::start("audit-login", &text).await;
    let r = one_record(&s, &t, "login", async || {
        let r = s.login("192.0.2.30", "ann", PASSWORD).await;
        assert_eq!(r.status, StatusCode::OK, "{}", r.text);
    })
    .await;
    assert_eq!(r["action"], "auth.login");
    assert_eq!(r["actor"], "user");
    assert_eq!(r["actor_name"], "ann");
    assert_eq!(r["role"], "admin");
    assert_eq!(r["ip"], "192.0.2.30");

    let r = one_record(&s, &t, "failed login", async || {
        let r = s.login("192.0.2.31", "mallory", "not-the-password").await;
        assert_eq!(r.status, StatusCode::UNAUTHORIZED);
    })
    .await;
    assert_eq!(r["action"], "auth.login_failed");
    assert_eq!(r["actor_name"], "mallory");
    assert_eq!(r["result"], "failed");
    assert_eq!(r["ip"], "192.0.2.31");
    assert!(!r.to_string().contains("not-the-password"));

    // The same address within a minute: nothing more. Another address: a record.
    let before = records(&s, &t).await.len();
    s.login("192.0.2.31", "mallory", "guess-2").await;
    s.login("192.0.2.31", "root", "guess-3").await;
    assert_eq!(records(&s, &t).await.len(), before);
    s.login("192.0.2.32", "mallory", "guess-4").await;
    assert_eq!(records(&s, &t).await.len(), before + 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_logout_and_a_cookie_session_are_recorded() {
    let (text, t) = config(&json!({}));
    let s = Server::start("audit-logout", &text).await;
    let login = s.login("192.0.2.40", "ann", PASSWORD).await;
    let cookie = login.headers[header::SET_COOKIE]
        .to_str()
        .unwrap()
        .split(';')
        .next()
        .unwrap()
        .to_owned();
    let csrf = login.json()["data"]["csrf_token"]
        .as_str()
        .unwrap()
        .to_owned();
    let r = one_record(&s, &t, "stream disable as a user", async || {
        let r = s
            .call(
                Method::POST,
                "/api/v1/streams/a/disable",
                "192.0.2.40",
                &[
                    ("cookie", &cookie),
                    ("x-csrf-token", &csrf),
                    ("if-match", &s.revision()),
                ],
            )
            .await;
        assert_eq!(r.status, StatusCode::OK, "{}", r.text);
    })
    .await;
    assert_eq!(r["actor"], "user");
    assert_eq!(r["actor_name"], "ann");
    let r = one_record(&s, &t, "logout", async || {
        let r = s
            .call(
                Method::POST,
                "/api/v1/auth/logout",
                "192.0.2.40",
                &[("cookie", &cookie), ("x-csrf-token", &csrf)],
            )
            .await;
        assert_eq!(r.status, StatusCode::OK, "{}", r.text);
    })
    .await;
    assert_eq!(r["action"], "auth.logout");
    assert_eq!(r["actor_name"], "ann");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn edits_of_the_file_are_recorded_as_the_file_or_the_user_who_reloaded() {
    let (text, t) = config(&json!({}));
    let s = Server::start("audit-file", &text).await;
    // A reload the admin asked for: the same diff, attributed to the admin.
    let mut v: Value = serde_json::from_str(&std::fs::read_to_string(&s.path).unwrap()).unwrap();
    v["settings"] = json!({ "update_check": false });
    std::fs::write(&s.path, serde_json::to_string_pretty(&v).unwrap()).unwrap();
    let r = call(
        &s,
        Some(&t.admin),
        Method::POST,
        "/api/v1/config/reload",
        None,
        "192.0.2.50",
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text);
    s.wait_until("the reload record", async |_| {
        records(&s, &t)
            .await
            .iter()
            .any(|r| r["action"] == "config.reload")
    })
    .await;
    let all = records(&s, &t).await;
    let reloads: Vec<&Value> = all
        .iter()
        .filter(|r| r["action"] == "config.reload")
        .collect();
    assert_eq!(reloads.len(), 1, "{reloads:?}");
    assert_eq!(reloads[0]["actor"], "token");
    assert_eq!(reloads[0]["actor_name"], "root");
    assert_eq!(changes(reloads[0]), ["settings"]);

    // An edit nobody asked gammity to load: the watcher picks it up, actor `file`.
    v["streams"][0]["name"] = json!("Edited by hand");
    std::fs::write(&s.path, serde_json::to_string_pretty(&v).unwrap()).unwrap();
    s.wait_until("the file edit record", async |_| {
        records(&s, &t)
            .await
            .iter()
            .any(|r| r["actor"] == "file" && r["action"] == "config.reload")
    })
    .await;
    let all = records(&s, &t).await;
    let edit = all.iter().rfind(|r| r["actor"] == "file").unwrap();
    assert_eq!(changes(edit), ["streams[a].name"]);
    assert!(edit.get("actor_name").is_none());
    assert!(edit.get("ip").is_none());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn secrets_never_reach_the_files() {
    let (text, t) = config(&json!({}));
    let s = Server::start("audit-secrets", &text).await;
    let current = call(
        &s,
        Some(&t.admin),
        Method::GET,
        "/api/v1/config",
        None,
        "192.0.2.10",
    )
    .await
    .json();
    let mut config = current["data"]["config"].clone();
    // The placeholder keeps the stored secret; a real value replaces it.
    assert_eq!(config["auth"]["backends"][0]["tokens"][0]["token"], "***");
    config["auth"]["backends"][0]["tokens"][0]["token"] = json!(NEW_SECRET);
    let r = one_record(&s, &t, "secret change", async || {
        write(&s, &t, Method::PUT, "/api/v1/config", Some(config)).await;
    })
    .await;
    assert_eq!(changes(&r), ["auth.backends[list].tokens[0].token"]);
    assert_eq!(r["changes"][0]["changed"], true);
    assert_eq!(r["changes"][0]["before"], "***");
    assert_eq!(r["changes"][0]["after"], "***");

    let dir = s.api.audit().dir();
    let mut text = String::new();
    for entry in std::fs::read_dir(&dir).unwrap() {
        text.push_str(&std::fs::read_to_string(entry.unwrap().path()).unwrap());
    }
    assert!(!text.is_empty());
    for secret in [SECRET, NEW_SECRET, PASSWORD, "$argon2"] {
        assert!(!text.contains(secret), "{secret} reached the audit files");
    }
    // Nor does the API hand one out.
    let api = call(
        &s,
        Some(&t.admin),
        Method::GET,
        "/api/v1/audit",
        None,
        "192.0.2.10",
    )
    .await;
    assert!(!api.text.contains(NEW_SECRET));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn only_administrators_read_the_log() {
    let (text, t) = config(&json!({}));
    let s = Server::start("audit-roles", &text).await;
    for (who, token, want) in [
        ("operator", &t.operator, StatusCode::FORBIDDEN),
        ("observer", &t.observer, StatusCode::FORBIDDEN),
        ("admin", &t.admin, StatusCode::OK),
    ] {
        let r = call(
            &s,
            Some(token),
            Method::GET,
            "/api/v1/audit",
            None,
            "192.0.2.10",
        )
        .await;
        assert_eq!(r.status, want, "{who}: {}", r.text);
        if want == StatusCode::FORBIDDEN {
            assert_eq!(r.json()["error"]["code"], "forbidden_role");
        }
    }
    let anonymous = call(&s, None, Method::GET, "/api/v1/audit", None, "192.0.2.10").await;
    assert_eq!(anonymous.status, StatusCode::UNAUTHORIZED);
    // A user session of an observer is refused as well.
    let r = call(
        &s,
        Some(&t.observer),
        Method::GET,
        "/api/v1/audit?actor=token",
        None,
        "192.0.2.10",
    )
    .await;
    assert_eq!(r.status, StatusCode::FORBIDDEN);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_api_filters_and_pages() {
    let (text, t) = config(&json!({}));
    let s = Server::start("audit-query", &text).await;
    for i in 0..5 {
        write(
            &s,
            &t,
            Method::PATCH,
            "/api/v1/streams/a",
            Some(json!({ "name": format!("n{i}") })),
        )
        .await;
    }
    write(&s, &t, Method::POST, "/api/v1/streams/b/disable", None).await;
    s.api.audit().flush().await;
    let get = async |query: &str| {
        let r = call(
            &s,
            Some(&t.admin),
            Method::GET,
            &format!("/api/v1/audit?{query}"),
            None,
            "192.0.2.10",
        )
        .await;
        assert_eq!(r.status, StatusCode::OK, "{query}: {}", r.text);
        r.json()["data"].clone()
    };
    // Newest first, two per page.
    let page = get("limit=2").await;
    let first: Vec<&str> = page["records"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r["action"].as_str().unwrap())
        .collect();
    assert_eq!(first, ["stream.disable", "stream.update"]);
    let cursor = page["next_cursor"].as_str().unwrap().to_owned();
    let page2 = get(&format!("limit=10&cursor={cursor}")).await;
    assert_eq!(page2["records"].as_array().unwrap().len(), 4);
    assert!(page2["next_cursor"].is_null());
    // Filters.
    assert_eq!(
        get("action=stream.disable").await["records"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    assert_eq!(
        get("action=stream").await["records"]
            .as_array()
            .unwrap()
            .len(),
        6
    );
    assert_eq!(
        get("target=B").await["records"].as_array().unwrap().len(),
        1
    );
    assert_eq!(
        get("actor=user").await["records"].as_array().unwrap().len(),
        0
    );
    assert_eq!(
        get("actor=token,user").await["records"]
            .as_array()
            .unwrap()
            .len(),
        6
    );
    assert_eq!(
        get("from=2000-01-01&to=2000-01-02").await["records"]
            .as_array()
            .unwrap()
            .len(),
        0
    );
    assert_eq!(
        get("from=2000-01-01").await["records"]
            .as_array()
            .unwrap()
            .len(),
        6
    );
    assert_eq!(get("").await["status"]["writable"], true);
    for bad in [
        "limit=0",
        "cursor=nope",
        "from=yesterday",
        "from=2030-01-01&to=2020-01-01",
    ] {
        let r = call(
            &s,
            Some(&t.admin),
            Method::GET,
            &format!("/api/v1/audit?{bad}"),
            None,
            "192.0.2.10",
        )
        .await;
        assert_eq!(r.status, StatusCode::BAD_REQUEST, "{bad}");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_log_that_cannot_be_written_never_fails_the_action() {
    let (text, t) = config(&json!({}));
    let s = Server::start("audit-unwritable", &text).await;
    // `data/audit` is a file, so the directory cannot be made.
    let data = s.dir.join("data");
    std::fs::create_dir_all(&data).unwrap();
    std::fs::write(data.join("audit"), b"in the way").unwrap();
    let r = call(
        &s,
        Some(&t.admin),
        Method::PATCH,
        "/api/v1/streams/a",
        Some(json!({ "name": "still works" })),
        "192.0.2.10",
    )
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text);
    s.api.audit().flush().await;
    let status = s.api.audit().status();
    assert!(!status.writable);
    assert_eq!(status.dropped, 1);
    assert_eq!(status.written, 0);
    let api = call(
        &s,
        Some(&t.admin),
        Method::GET,
        "/api/v1/audit",
        None,
        "192.0.2.10",
    )
    .await;
    assert_eq!(api.status, StatusCode::OK);
    assert_eq!(api.json()["data"]["status"]["writable"], false);
    // The metrics tell too.
    let metrics = call(
        &s,
        Some(&t.admin),
        Method::GET,
        "/metrics",
        None,
        "192.0.2.10",
    )
    .await;
    assert!(
        metrics.text.contains("gammity_audit_writable 0"),
        "{}",
        metrics.text
    );

    // It recovers when the obstacle is gone.
    std::fs::remove_file(data.join("audit")).unwrap();
    write(
        &s,
        &t,
        Method::PATCH,
        "/api/v1/streams/a",
        Some(json!({ "name": "again" })),
    )
    .await;
    s.api.audit().flush().await;
    assert!(s.api.audit().status().writable);
    assert_eq!(records(&s, &t).await.len(), 1);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_log_can_be_switched_off() {
    let (text, t) = config(&json!({ "audit": { "enabled": false } }));
    let s = Server::start("audit-off", &text).await;
    write(
        &s,
        &t,
        Method::PATCH,
        "/api/v1/streams/a",
        Some(json!({ "name": "quiet" })),
    )
    .await;
    assert!(records(&s, &t).await.is_empty());
    assert!(!s.api.audit().status().enabled);
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert!(!s.api.audit().dir().exists());
}
