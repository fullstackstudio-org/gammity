//! The subscriber and package admin API (task 12.3): CRUD with validation, listing with
//! filters, sorting and keyset paging, bulk actions, kick and sessions, JSON Lines
//! export and import, roles, and the audit records (which never hold a password).

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod common;

use std::collections::BTreeSet;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{SystemTime, UNIX_EPOCH};

use argon2::password_hash::PasswordHasher;
use argon2::{Algorithm, Argon2, Params, Version};
use axum::body::Body;
use axum::extract::ConnectInfo;
use axum::http::{Method, Request, StatusCode, header};
use common::{Reply, Server, fixture};
use gammity_api::PolicyDecider;
use gammity_api::subscribers::{SubscriberSlot, SubscriberStore};
use gammity_core::access::{AccessProtocol, AccessRequest};
use gammity_core::session::{NewSession, SessionGuard, SessionProtocol};
use gammity_core::{OutputId, StreamId};
use http_body_util::BodyExt;
use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;
use tower::ServiceExt;

struct Ctx {
    s: Server,
    admin: String,
    operator: String,
    observer: String,
    store_dir: PathBuf,
    cancel: CancellationToken,
}

fn hash(password: &str) -> String {
    let params = Params::new(8, 1, 1, None).unwrap();
    Argon2::new(Algorithm::Argon2id, Version::V0x13, params)
        .hash_password(password.as_bytes())
        .unwrap()
        .to_string()
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs()
}

impl Ctx {
    /// A server with three tokens (admin, operator, observer), the `subscribers` backend as
    /// the play policy, and, with `attach`, an open subscriber store.
    async fn start(tag: &str, attach: bool) -> Self {
        let (admin, admin_hash) = gammity_api::auth::new_api_token().unwrap();
        let (operator, operator_hash) = gammity_api::auth::new_api_token().unwrap();
        let (observer, observer_hash) = gammity_api::auth::new_api_token().unwrap();
        let config = json!({
            "version": 1,
            "users": [{ "name": "ann", "role": "admin", "password_hash": hash("correct horse") }],
            "api_tokens": [
                { "name": "root", "role": "admin", "token_hash": admin_hash },
                { "name": "ops", "role": "operator", "token_hash": operator_hash },
                { "name": "look", "role": "observer", "token_hash": observer_hash },
            ],
            "subscribers": { "enabled": true, "recheck_s": 1 },
            "auth": {
                "backends": [{ "type": "subscribers", "id": "subs" }],
                "play": { "backend": "subs" },
            },
            "packages": [{ "id": "gold", "name": "Gold" }],
            "streams": [{
                "id": "s1",
                "packages": ["gold", "implicit"],
                "inputs": [{ "type": "file", "id": "f", "path": fixture("h264_aac_spts.ts") }],
                "outputs": [{ "type": "http_ts", "id": "http" }],
            }],
        });
        let s = Server::start(tag, &serde_json::to_string_pretty(&config).unwrap()).await;
        let store_dir =
            std::env::temp_dir().join(format!("gammity-subs-api-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&store_dir);
        if attach {
            let store = SubscriberStore::open(&store_dir).unwrap();
            let slot = SubscriberSlot::new();
            slot.set(Some(store));
            let access = s.api.auth().subscriber_access().clone();
            let sessions = s.runtime.session_registry();
            access.attach(slot, sessions);
            sessions.access().set(Arc::new(
                PolicyDecider::new(s.store.clone()).with_subscribers(access),
            ));
        }
        Self {
            s,
            admin,
            operator,
            observer,
            store_dir,
            cancel: CancellationToken::new(),
        }
    }

    async fn raw(
        &self,
        token: Option<&str>,
        method: Method,
        uri: &str,
        body: Vec<u8>,
        content_type: &str,
    ) -> Reply {
        let mut builder = Request::builder().method(method).uri(uri);
        if let Some(t) = token {
            builder = builder.header(header::AUTHORIZATION, format!("Bearer {t}"));
        }
        let mut request = builder
            .header(header::CONTENT_TYPE, content_type)
            .body(Body::from(body))
            .unwrap();
        let peer: SocketAddr = "192.0.2.10:50000".parse().unwrap();
        request.extensions_mut().insert(ConnectInfo(peer));
        let response = self.s.app.clone().oneshot(request).await.unwrap();
        let status = response.status();
        let headers = response.headers().clone();
        let bytes = response.into_body().collect().await.unwrap().to_bytes();
        Reply {
            status,
            headers,
            text: String::from_utf8_lossy(&bytes).into_owned(),
        }
    }

    async fn call(&self, token: &str, method: Method, uri: &str, body: Option<Value>) -> Reply {
        let body = body.map_or_else(Vec::new, |v| v.to_string().into_bytes());
        self.raw(Some(token), method, uri, body, "application/json")
            .await
    }

    async fn get(&self, uri: &str) -> Reply {
        self.call(&self.operator, Method::GET, uri, None).await
    }

    async fn post(&self, uri: &str, body: Value) -> Reply {
        self.call(&self.operator, Method::POST, uri, Some(body))
            .await
    }

    async fn put(&self, uri: &str, body: Value) -> Reply {
        self.call(&self.operator, Method::PUT, uri, Some(body))
            .await
    }

    async fn delete(&self, uri: &str) -> Reply {
        self.call(&self.operator, Method::DELETE, uri, None).await
    }

    /// Creates a subscriber as the operator and returns its JSON (asserting success).
    async fn make(&self, body: Value) -> Value {
        let r = self.post("/api/v1/subscribers", body).await;
        assert_eq!(r.status, StatusCode::OK, "{}", r.text);
        r.json()["data"].clone()
    }

    /// The usernames of the first page of `GET /subscribers?query`.
    async fn list_names(&self, query: &str) -> Vec<String> {
        let r = self.get(&format!("/api/v1/subscribers?{query}")).await;
        assert_eq!(r.status, StatusCode::OK, "{}", r.text);
        r.json()["data"]["items"]
            .as_array()
            .unwrap()
            .iter()
            .map(|i| i["username"].as_str().unwrap().to_owned())
            .collect()
    }

    /// The usernames of the whole list in `sort`/`order`, followed page by page.
    async fn names(&self, query: &str) -> Vec<String> {
        let mut names = Vec::new();
        let mut cursor: Option<String> = None;
        loop {
            let mut uri = format!("/api/v1/subscribers?limit=3&{query}");
            if let Some(c) = &cursor {
                uri.push_str(&format!("&cursor={c}"));
            }
            let r = self.get(&uri).await;
            assert_eq!(r.status, StatusCode::OK, "{}", r.text);
            let data = r.json()["data"].clone();
            names.extend(
                data["items"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|i| i["username"].as_str().unwrap().to_owned()),
            );
            match data["next_cursor"].as_str() {
                Some(c) => cursor = Some(c.to_owned()),
                None => return names,
            }
        }
    }

    /// Admits `user` for stream `s1` the way a player would and opens its session.
    async fn connect(&self, user: &str, password: &str, ip: &str) -> SessionGuard {
        let registry = self.s.runtime.session_registry();
        let mut request = AccessRequest::new(
            StreamId::new("s1"),
            OutputId::new("http"),
            AccessProtocol::HttpTs,
        );
        request.ip = Some(ip.parse().unwrap());
        request.user_agent = Some("TestPlayer/1".into());
        request.query = vec![
            ("username".into(), user.into()),
            ("password".into(), password.into()),
        ];
        let decision = registry.access().decide(&request).await;
        assert!(decision.allow, "refused: {:?}", decision.reason);
        registry
            .open(
                NewSession {
                    stream: request.stream.clone(),
                    output: request.output.clone(),
                    remote: Some(SocketAddr::new(request.ip.unwrap(), 40_000)),
                    user_agent: request.user_agent.clone(),
                    protocol: SessionProtocol::HttpTs,
                    peer_info: None,
                    user: decision.user,
                    query: Vec::new(),
                    parent_cancel: self.cancel.clone(),
                },
                None,
            )
            .unwrap()
    }

    /// The audit records so far, oldest first.
    async fn audit(&self) -> Vec<Value> {
        self.s.api.audit().flush().await;
        let r = self
            .call(&self.admin, Method::GET, "/api/v1/audit?limit=1000", None)
            .await;
        assert_eq!(r.status, StatusCode::OK, "{}", r.text);
        let mut records = r.json()["data"]["records"].as_array().unwrap().clone();
        records.reverse();
        records
    }
}

impl Drop for Ctx {
    fn drop(&mut self) {
        self.cancel.cancel();
        let _ = std::fs::remove_dir_all(&self.store_dir);
    }
}

fn paths(reply: &Reply) -> Vec<String> {
    reply.json()["error"]["details"]
        .as_array()
        .map(|d| {
            d.iter()
                .map(|e| e["path"].as_str().unwrap().to_owned())
                .collect()
        })
        .unwrap_or_default()
}

fn code(reply: &Reply) -> String {
    reply.json()["error"]["code"]
        .as_str()
        .unwrap_or_default()
        .to_owned()
}

#[tokio::test]
async fn subscribers_are_a_404_while_the_store_is_off() {
    let c = Ctx::start("off", false).await;
    let r = c.get("/api/v1/subscribers").await;
    assert_eq!(r.status, StatusCode::NOT_FOUND);
    assert_eq!(code(&r), "subscribers_disabled");
    let r = c.post("/api/v1/subscribers", json!({})).await;
    assert_eq!(code(&r), "subscribers_disabled");
    // The package list does not need the store.
    let r = c.get("/api/v1/packages").await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text);
}

#[tokio::test]
async fn crud_with_validation_errors_in_the_issue_format() {
    let c = Ctx::start("crud", true).await;
    let a = c
        .make(json!({
            "username": "alice", "password": "pw-alice", "max_connections": 2,
            "allowed_ips": ["192.0.2.0/24"], "allowed_user_agents": ["vlc"],
            "packages": ["gold"], "notes": "first", "expires_at": now() + 1000,
        }))
        .await;
    assert_eq!(a["username"], "alice");
    assert_eq!(a["password"], "pw-alice");
    assert_eq!(a["state"], "active");
    assert_eq!(a["enabled"], true);
    assert_eq!(a["max_connections"], 2);
    assert_eq!(a["allowed_ips"], json!(["192.0.2.0/24"]));
    assert_eq!(a["active_connections"], 0);
    let id = a["id"].as_u64().unwrap();

    // Defaults: enabled, one connection, no expiry, generated credentials.
    let g = c.make(json!({})).await;
    let (user, pass) = (
        g["username"].as_str().unwrap(),
        g["password"].as_str().unwrap(),
    );
    assert_eq!((user.len(), pass.len()), (10, 12));
    let alphabet: BTreeSet<char> = "23456789abcdefghjkmnpqrstuvwxyz".chars().collect();
    assert!(
        user.chars()
            .chain(pass.chars())
            .all(|ch| alphabet.contains(&ch))
    );
    assert_eq!(g["max_connections"], 1);
    assert_eq!(g["expires_at"], Value::Null);
    assert_ne!(g["id"], a["id"]);

    // Trial: the default expiry is `trial_hours` (24) from now, unless one is given.
    let t = c.make(json!({ "username": "tri", "trial": true })).await;
    let at = t["expires_at"].as_u64().unwrap();
    assert!((now() + 24 * 3600).abs_diff(at) < 30, "{at}");
    assert_eq!(t["state"], "trial");
    let t = c
        .make(json!({ "username": "tri2", "trial": true, "expires_at": now() + 5000 }))
        .await;
    assert!((now() + 5000).abs_diff(t["expires_at"].as_u64().unwrap()) < 30);

    // Validation failures name their fields.
    let r = c
        .post(
            "/api/v1/subscribers",
            json!({ "username": "bad name", "password": "", "allowed_ips": ["10.0.0.0/8", "nope"],
                    "packages": ["a b"], "expires_at": 0 }),
        )
        .await;
    assert_eq!(r.status, StatusCode::UNPROCESSABLE_ENTITY, "{}", r.text);
    assert_eq!(code(&r), "subscriber_invalid");
    let mut got = paths(&r);
    got.sort();
    assert_eq!(got, ["allowed_ips[1]"]);
    // CIDR problems come first (the record is not built); with those fixed, the rest shows.
    let r = c
        .post(
            "/api/v1/subscribers",
            json!({ "username": "bad name", "password": "", "packages": ["a b"], "expires_at": 0 }),
        )
        .await;
    let mut got = paths(&r);
    got.sort();
    assert_eq!(got, ["expires_at", "packages[0]", "password", "username"]);
    let r = c
        .post("/api/v1/subscribers", json!({ "username": "alice" }))
        .await;
    assert_eq!(r.status, StatusCode::CONFLICT);
    assert_eq!(code(&r), "username_taken");
    assert_eq!(paths(&r), ["username"]);
    let r = c.post("/api/v1/subscribers", json!({ "nope": 1 })).await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST);
    let r = c
        .raw(
            Some(&c.operator),
            Method::POST,
            "/api/v1/subscribers",
            b"{".to_vec(),
            "application/json",
        )
        .await;
    assert_eq!(code(&r), "bad_json");

    // Read, update, delete.
    let r = c.get(&format!("/api/v1/subscribers/{id}")).await;
    assert_eq!(r.json()["data"]["username"], "alice");
    let r = c
        .put(
            &format!("/api/v1/subscribers/{id}"),
            json!({ "enabled": false, "expires_at": null, "notes": "second", "max_connections": 0,
                    "password": "new-pw" }),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text);
    let d = r.json()["data"].clone();
    assert_eq!(d["state"], "disabled");
    assert_eq!(d["expires_at"], Value::Null);
    assert_eq!(d["notes"], "second");
    assert_eq!(d["max_connections"], 0);
    assert_eq!(d["password"], "new-pw");
    assert_eq!(d["username"], "alice", "untouched fields stay");
    // An empty update changes nothing (and writes nothing).
    let r = c.put(&format!("/api/v1/subscribers/{id}"), json!({})).await;
    assert_eq!(r.json()["data"]["updated_at"], d["updated_at"]);
    let r = c
        .put(
            &format!("/api/v1/subscribers/{id}"),
            json!({ "username": "tri" }),
        )
        .await;
    assert_eq!(r.status, StatusCode::CONFLICT);
    let r = c
        .put(
            &format!("/api/v1/subscribers/{id}"),
            json!({ "allowed_ips": ["x"] }),
        )
        .await;
    assert_eq!(paths(&r), ["allowed_ips[0]"]);
    for uri in ["/api/v1/subscribers/999999", "/api/v1/subscribers/abc"] {
        assert_eq!(c.get(uri).await.status, StatusCode::NOT_FOUND, "{uri}");
        assert_eq!(
            code(&c.put(uri, json!({ "notes": "x" })).await),
            "subscriber_not_found"
        );
        assert_eq!(c.delete(uri).await.status, StatusCode::NOT_FOUND, "{uri}");
    }
    let r = c.delete(&format!("/api/v1/subscribers/{id}")).await;
    assert_eq!(r.status, StatusCode::OK);
    assert_eq!(r.json()["data"]["username"], "alice");
    assert_eq!(
        c.get(&format!("/api/v1/subscribers/{id}")).await.status,
        StatusCode::NOT_FOUND
    );
}

#[tokio::test]
async fn roles_gate_every_route_and_observers_never_see_passwords() {
    let c = Ctx::start("roles", true).await;
    let a = c
        .make(json!({ "username": "alice", "password": "pw-secret-alice" }))
        .await;
    let id = a["id"].as_u64().unwrap();
    let list = "/api/v1/subscribers";
    let one = format!("/api/v1/subscribers/{id}");
    let sessions = format!("/api/v1/subscribers/{id}/sessions");
    let kick = format!("/api/v1/subscribers/{id}/kick");

    // Observer: may read (without passwords), may not change, kick, list sessions, export.
    for uri in [list, &one] {
        let r = c.call(&c.observer, Method::GET, uri, None).await;
        assert_eq!(r.status, StatusCode::OK, "{uri}");
        assert!(!r.text.contains("pw-secret-alice"), "{uri}: {}", r.text);
        assert!(!r.text.contains("\"password\""), "{uri}: {}", r.text);
    }
    assert_eq!(
        c.call(&c.observer, Method::GET, list, None).await.json()["data"]["items"][0]["username"],
        "alice"
    );
    for (method, uri, body) in [
        (Method::POST, list, Some(json!({}))),
        (Method::PUT, one.as_str(), Some(json!({ "notes": "x" }))),
        (Method::DELETE, one.as_str(), None),
        (
            Method::POST,
            "/api/v1/subscribers/bulk",
            Some(json!({ "action": "enable", "ids": [] })),
        ),
        (Method::POST, kick.as_str(), None),
        (Method::GET, sessions.as_str(), None),
        (Method::GET, "/api/v1/subscribers/export", None),
        (Method::POST, "/api/v1/subscribers/import", None),
    ] {
        let r = c.call(&c.observer, method.clone(), uri, body).await;
        assert_eq!(r.status, StatusCode::FORBIDDEN, "observer {method} {uri}");
        assert_eq!(code(&r), "forbidden_role");
    }
    assert_eq!(
        c.call(&c.observer, Method::GET, "/api/v1/packages", None)
            .await
            .status,
        StatusCode::OK
    );

    // Operator: everything but export and import; passwords visible.
    let r = c.get(&one).await;
    assert_eq!(r.json()["data"]["password"], "pw-secret-alice");
    assert_eq!(c.get(&sessions).await.status, StatusCode::OK);
    assert_eq!(c.post(&kick, json!({})).await.status, StatusCode::OK);
    assert_eq!(
        c.post(
            "/api/v1/subscribers/bulk",
            json!({ "action": "enable", "ids": [id] })
        )
        .await
        .status,
        StatusCode::OK
    );
    assert_eq!(
        c.get("/api/v1/subscribers/export").await.status,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        c.post("/api/v1/subscribers/import", json!({})).await.status,
        StatusCode::FORBIDDEN
    );

    // Admin: export and import too.
    let r = c
        .call(&c.admin, Method::GET, "/api/v1/subscribers/export", None)
        .await;
    assert_eq!(r.status, StatusCode::OK);
    assert!(r.text.contains("pw-secret-alice"));
    let r = c
        .raw(
            Some(&c.admin),
            Method::POST,
            "/api/v1/subscribers/import",
            Vec::new(),
            "text/plain",
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text);

    // No credentials at all.
    let r = c
        .raw(None, Method::GET, list, Vec::new(), "text/plain")
        .await;
    assert_eq!(r.status, StatusCode::UNAUTHORIZED);
}

#[tokio::test]
async fn lists_filter_search_sort_and_count() {
    let c = Ctx::start("list", true).await;
    let t = now();
    for (name, extra) in [
        (
            "amy",
            json!({ "packages": ["gold"], "expires_at": t + 300, "notes": "Reseller X" }),
        ),
        (
            "bob",
            json!({ "packages": ["gold", "silver"], "expires_at": t + 100 }),
        ),
        ("cat", json!({ "enabled": false })),
        ("dan", json!({ "trial": true, "expires_at": t + 200 })),
        ("eve", json!({ "expires_at": t.saturating_sub(10) })),
    ] {
        let mut body = extra;
        body["username"] = json!(name);
        c.make(body).await;
    }
    let names = |r: &Reply| -> Vec<String> {
        r.json()["data"]["items"]
            .as_array()
            .unwrap()
            .iter()
            .map(|i| i["username"].as_str().unwrap().to_owned())
            .collect()
    };
    let r = c.get("/api/v1/subscribers").await;
    assert_eq!(names(&r), ["amy", "bob", "cat", "dan", "eve"]);
    let counts = r.json()["data"]["counts"].clone();
    assert_eq!(
        counts,
        json!({ "total": 5, "active": 2, "expired": 1, "disabled": 1, "trial": 1 })
    );
    assert_eq!(r.json()["data"]["total"], 5);

    assert_eq!(c.list_names("state=active").await, ["amy", "bob"]);
    assert_eq!(c.list_names("state=expired").await, ["eve"]);
    assert_eq!(c.list_names("state=disabled").await, ["cat"]);
    assert_eq!(c.list_names("state=trial").await, ["dan"]);
    assert_eq!(c.list_names("package=gold").await, ["amy", "bob"]);
    assert_eq!(c.list_names("package=silver").await, ["bob"]);
    assert_eq!(
        c.list_names("search=reseller").await,
        ["amy"],
        "notes, case-insensitive"
    );
    assert_eq!(c.list_names("search=AN").await, ["dan"], "usernames");
    assert_eq!(
        c.list_names("package=gold&state=trial").await,
        Vec::<String>::new()
    );
    // `total` is the filtered count, `counts` stays the whole store.
    let r = c.get("/api/v1/subscribers?state=active&limit=1").await;
    assert_eq!(r.json()["data"]["total"], 2);
    assert_eq!(r.json()["data"]["counts"]["total"], 5);

    // Sorting: expiry puts the ones without expiry last, ties by id.
    assert_eq!(
        c.names("sort=expires_at").await,
        ["eve", "bob", "dan", "amy", "cat"]
    );
    assert_eq!(
        c.names("sort=expires_at&order=desc").await,
        ["cat", "amy", "dan", "bob", "eve"]
    );
    assert_eq!(
        c.names("sort=username&order=desc").await,
        ["eve", "dan", "cat", "bob", "amy"]
    );
    assert_eq!(
        c.names("sort=created_at").await,
        ["amy", "bob", "cat", "dan", "eve"]
    );
    assert_eq!(
        c.names("sort=id&order=desc").await,
        ["eve", "dan", "cat", "bob", "amy"]
    );

    // Bad parameters.
    for (q, path) in [
        ("state=gone", "state"),
        ("sort=weight", "sort"),
        ("order=up", "order"),
        ("limit=0", "limit"),
        ("limit=1001", "limit"),
        ("limit=x", "limit"),
        ("cursor=garbage", "cursor"),
        ("sort=expires_at&cursor=username.a.1.amy", "cursor"),
    ] {
        let r = c.get(&format!("/api/v1/subscribers?{q}")).await;
        assert_eq!(r.status, StatusCode::BAD_REQUEST, "{q}: {}", r.text);
        assert_eq!(paths(&r), [path], "{q}");
    }
}

#[tokio::test]
async fn paging_is_stable_while_subscribers_change() {
    let c = Ctx::start("paging", true).await;
    for n in 1..=7 {
        c.make(json!({ "username": format!("u{n}") })).await;
    }
    let first = c.get("/api/v1/subscribers?limit=3").await.json()["data"].clone();
    let page1: Vec<&str> = first["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|i| i["username"].as_str().unwrap())
        .collect();
    assert_eq!(page1, ["u1", "u2", "u3"]);
    let cursor = first["next_cursor"].as_str().unwrap().to_owned();

    // Between the pages: the last row of the page goes, one appears before the cursor and
    // two after it.
    let ids: Vec<u64> = first["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|i| i["id"].as_u64().unwrap())
        .collect();
    assert_eq!(
        c.delete(&format!("/api/v1/subscribers/{}", ids[2]))
            .await
            .status,
        StatusCode::OK
    );
    c.make(json!({ "username": "u0" })).await;
    c.make(json!({ "username": "u35" })).await;
    c.make(json!({ "username": "u9" })).await;

    let mut seen = Vec::new();
    let mut next = Some(cursor);
    while let Some(cursor) = next {
        let r = c
            .get(&format!("/api/v1/subscribers?limit=3&cursor={cursor}"))
            .await;
        assert_eq!(r.status, StatusCode::OK, "{}", r.text);
        let data = r.json()["data"].clone();
        seen.extend(
            data["items"]
                .as_array()
                .unwrap()
                .iter()
                .map(|i| i["username"].as_str().unwrap().to_owned()),
        );
        next = data["next_cursor"].as_str().map(str::to_owned);
    }
    // Everything after `u3` in username order, once each; nothing before it came back.
    assert_eq!(seen, ["u35", "u4", "u5", "u6", "u7", "u9"]);

    // The same holds descending.
    let first = c.get("/api/v1/subscribers?limit=2&order=desc").await.json()["data"].clone();
    let cursor = first["next_cursor"].as_str().unwrap().to_owned();
    c.make(json!({ "username": "u95" })).await;
    let r = c
        .get(&format!(
            "/api/v1/subscribers?limit=2&order=desc&cursor={cursor}"
        ))
        .await;
    let rest: Vec<String> = r.json()["data"]["items"]
        .as_array()
        .unwrap()
        .iter()
        .map(|i| i["username"].as_str().unwrap().to_owned())
        .collect();
    // The first page was u9, u7; u95 sorts before them and is not seen again.
    assert_eq!(rest, ["u6", "u5"]);
}

#[tokio::test]
async fn bulk_create_and_changes_are_all_or_nothing() {
    let c = Ctx::start("bulk", true).await;
    let bulk = |body: Value| {
        let c = &c;
        async move { c.post("/api/v1/subscribers/bulk", body).await }
    };

    // Create N with a prefix: padded numbers, own passwords, the template for the rest.
    let r = bulk(json!({
        "action": "create", "count": 12, "prefix": "demo-", "start": 1,
        "template": { "packages": ["gold"], "max_connections": 3, "trial": true },
    }))
    .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text);
    let data = r.json()["data"].clone();
    assert_eq!(
        (data["count"].as_u64(), data["skipped"].as_u64()),
        (Some(12), Some(0))
    );
    let items = data["items"].as_array().unwrap();
    assert_eq!(items[0]["username"], "demo-01");
    assert_eq!(items[11]["username"], "demo-12");
    assert_eq!(items[0]["max_connections"], 3);
    assert_eq!(items[0]["state"], "trial");
    assert_eq!(items[0]["packages"], json!(["gold"]));
    let passwords: BTreeSet<&str> = items
        .iter()
        .map(|i| i["password"].as_str().unwrap())
        .collect();
    assert_eq!(passwords.len(), 12, "every subscriber has its own password");

    // A password in the template is shared.
    let r = bulk(json!({ "action": "create", "count": 2, "prefix": "sh", "template": { "password": "same" } })).await;
    assert!(
        r.json()["data"]["items"]
            .as_array()
            .unwrap()
            .iter()
            .all(|i| i["password"] == "same")
    );

    // Nothing is created when one name is taken, or the template is invalid.
    let before = c.get("/api/v1/subscribers?limit=1").await.json()["data"]["total"].clone();
    let r = bulk(json!({ "action": "create", "count": 3, "prefix": "demo-", "start": 11 })).await;
    assert_eq!(r.status, StatusCode::CONFLICT, "{}", r.text);
    assert_eq!(code(&r), "username_taken");
    let r = bulk(json!({ "action": "create", "count": 3, "prefix": "x",
                         "template": { "packages": ["bad name"] } }))
    .await;
    assert_eq!(r.status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(paths(&r), ["template.packages[0]"]);
    assert_eq!(
        c.get("/api/v1/subscribers?limit=1").await.json()["data"]["total"],
        before
    );

    // Limits and parameters.
    for (body, path) in [
        (
            json!({ "action": "create", "count": 10_001, "prefix": "x" }),
            "count",
        ),
        (
            json!({ "action": "create", "count": 0, "prefix": "x" }),
            "count",
        ),
        (json!({ "action": "create", "count": 2 }), "prefix"),
        (
            json!({ "action": "create", "count": 2, "prefix": "a b" }),
            "prefix",
        ),
        (
            json!({ "action": "create", "count": 2, "prefix": "x", "template": { "username": "u" } }),
            "template.username",
        ),
        (
            json!({ "action": "create", "count": 2, "prefix": "x", "ids": [1] }),
            "ids",
        ),
        (json!({ "action": "enable" }), "ids"),
        (
            json!({ "action": "enable", "ids": [1], "filter": {} }),
            "ids",
        ),
        (json!({ "action": "extend", "ids": [1] }), "days"),
        (
            json!({ "action": "extend", "ids": [1], "days": 36_501 }),
            "days",
        ),
        (json!({ "action": "set_expiry", "ids": [1] }), "expires_at"),
        (
            json!({ "action": "set_expiry", "ids": [1], "expires_at": 0 }),
            "expires_at",
        ),
        (json!({ "action": "add_package", "ids": [1] }), "package"),
        (
            json!({ "action": "add_package", "ids": [1], "package": "a b" }),
            "package",
        ),
    ] {
        let r = bulk(body.clone()).await;
        assert_eq!(
            r.status,
            StatusCode::UNPROCESSABLE_ENTITY,
            "{body}: {}",
            r.text
        );
        assert_eq!(paths(&r), [path], "{body}");
    }
    let r = bulk(json!({ "action": "enable", "ids": (1..=10_001).collect::<Vec<u64>>() })).await;
    assert_eq!(r.status, StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(code(&r), "too_many_subscribers");
    let r = bulk(json!({ "action": "nope", "ids": [1] })).await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST);
    let r = bulk(json!({ "action": "enable", "ids": [1, 999_999] })).await;
    assert_eq!(r.status, StatusCode::NOT_FOUND);
    assert_eq!(paths(&r), ["ids[1]"]);

    // Changes by filter: demo-* are trials with `gold`.
    let by_filter = json!({ "search": "demo-", "state": "trial" });
    let r = bulk(json!({ "action": "disable", "filter": by_filter })).await;
    assert_eq!(r.json()["data"]["count"], 12, "{}", r.text);
    assert_eq!(
        c.get("/api/v1/subscribers?state=disabled").await.json()["data"]["total"],
        12
    );
    // Already done: skipped, nothing written.
    let r = bulk(json!({ "action": "disable", "filter": { "search": "demo-" } })).await;
    assert_eq!(
        (
            r.json()["data"]["count"].as_u64(),
            r.json()["data"]["skipped"].as_u64()
        ),
        (Some(0), Some(12))
    );
    let r = bulk(json!({ "action": "enable", "filter": { "package": "gold" } })).await;
    assert_eq!(r.json()["data"]["count"], 12);

    // Extend: from the later of the expiry and now; no expiry = skipped.
    let a = c
        .make(json!({ "username": "ext-a", "expires_at": now() + 1000 }))
        .await;
    let b = c
        .make(json!({ "username": "ext-b", "expires_at": now().saturating_sub(5000) }))
        .await;
    let n = c.make(json!({ "username": "ext-n" })).await;
    let ids = json!([a["id"], b["id"], n["id"]]);
    let r = bulk(json!({ "action": "extend", "ids": ids, "days": 30 })).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text);
    assert_eq!(
        (
            r.json()["data"]["count"].as_u64(),
            r.json()["data"]["skipped"].as_u64()
        ),
        (Some(2), Some(1))
    );
    let get = |id: &Value| {
        let c = &c;
        let id = id.as_u64().unwrap();
        async move { c.get(&format!("/api/v1/subscribers/{id}")).await.json()["data"].clone() }
    };
    assert!(
        (now() + 1000 + 30 * 86_400).abs_diff(get(&a["id"]).await["expires_at"].as_u64().unwrap())
            < 30
    );
    assert!(
        (now() + 30 * 86_400).abs_diff(get(&b["id"]).await["expires_at"].as_u64().unwrap()) < 30
    );
    assert_eq!(get(&n["id"]).await["expires_at"], Value::Null);

    // Set the expiry, or remove it.
    let r =
        bulk(json!({ "action": "set_expiry", "ids": ids, "expires_at": 4_000_000_000_u64 })).await;
    assert_eq!(r.json()["data"]["count"], 3);
    assert_eq!(get(&n["id"]).await["expires_at"], 4_000_000_000_u64);
    let r = bulk(json!({ "action": "set_expiry", "ids": ids, "expires_at": null })).await;
    assert_eq!(r.json()["data"]["count"], 3);
    assert_eq!(get(&a["id"]).await["expires_at"], Value::Null);

    // Packages.
    let r = bulk(json!({ "action": "add_package", "ids": ids, "package": "silver" })).await;
    assert_eq!(r.json()["data"]["count"], 3);
    let r = bulk(json!({ "action": "add_package", "ids": ids, "package": "silver" })).await;
    assert_eq!(r.json()["data"]["skipped"], 3);
    assert_eq!(get(&a["id"]).await["packages"], json!(["silver"]));
    let r = bulk(json!({ "action": "remove_package", "ids": ids, "package": "silver" })).await;
    assert_eq!(r.json()["data"]["count"], 3);
    assert_eq!(get(&a["id"]).await["packages"], json!([]));

    // Delete.
    let r = bulk(json!({ "action": "delete", "ids": [a["id"], b["id"], a["id"]] })).await;
    assert_eq!(
        r.json()["data"]["count"],
        2,
        "an id given twice counts once: {}",
        r.text
    );
    assert_eq!(
        c.get(&format!("/api/v1/subscribers/{}", a["id"]))
            .await
            .status,
        StatusCode::NOT_FOUND
    );
    let r = bulk(json!({ "action": "delete", "filter": { "search": "demo-" } })).await;
    assert_eq!(r.json()["data"]["count"], 12);
    // An empty selection is fine.
    let r = bulk(json!({ "action": "delete", "ids": [] })).await;
    assert_eq!(r.json()["data"]["count"], 0);
}

#[tokio::test]
async fn one_bulk_call_creates_the_maximum() {
    let c = Ctx::start("bulkmax", true).await;
    let r = c
        .post(
            "/api/v1/subscribers/bulk",
            json!({ "action": "create", "count": 10_000, "prefix": "m" }),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK);
    assert_eq!(r.json()["data"]["count"], 10_000);
    assert_eq!(
        c.get("/api/v1/subscribers?limit=1").await.json()["data"]["total"],
        10_000
    );
    // The filter selects at most 10,000 too: one more subscriber and `{}` is too much.
    c.make(json!({ "username": "one-more" })).await;
    let r = c
        .post(
            "/api/v1/subscribers/bulk",
            json!({ "action": "disable", "filter": {} }),
        )
        .await;
    assert_eq!(code(&r), "too_many_subscribers");
    // Other API calls are answered while a big change runs.
    let big = c.post(
        "/api/v1/subscribers/bulk",
        json!({ "action": "disable", "filter": { "search": "m0" } }),
    );
    let health = c.get("/api/v1/packages");
    let (big, health) = tokio::join!(big, health);
    assert_eq!(big.status, StatusCode::OK, "{}", big.text);
    assert_eq!(health.status, StatusCode::OK);
}

#[tokio::test]
async fn export_and_import_round_trip_with_per_line_errors() {
    let c = Ctx::start("jsonl", true).await;
    c.make(
        json!({ "username": "alice", "password": "pw1", "packages": ["gold"], "max_connections": 2,
                   "allowed_ips": ["10.0.0.0/8"], "notes": "n", "expires_at": 4_000_000_000_u64 }),
    )
    .await;
    c.make(json!({ "username": "bob", "password": "pw2", "enabled": false, "trial": true }))
        .await;
    let r = c
        .call(&c.admin, Method::GET, "/api/v1/subscribers/export", None)
        .await;
    assert_eq!(r.status, StatusCode::OK);
    assert_eq!(r.headers[header::CONTENT_TYPE], "application/x-ndjson");
    assert!(
        r.headers[header::CONTENT_DISPOSITION]
            .to_str()
            .unwrap()
            .contains("subscribers.jsonl")
    );
    let lines: Vec<Value> = r
        .text
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    assert_eq!(lines.len(), 2);
    assert_eq!(lines[0]["username"], "alice");
    assert_eq!(lines[0]["password"], "pw1");
    assert_eq!(lines[1]["enabled"], false);
    let export = r.text;

    // Import into the same store: both exist, so both are skipped.
    let import = |mode: &str, body: String| {
        let c = &c;
        let uri = format!("/api/v1/subscribers/import?mode={mode}");
        async move {
            c.raw(
                Some(&c.admin),
                Method::POST,
                &uri,
                body.into_bytes(),
                "application/x-ndjson",
            )
            .await
        }
    };
    let r = import("skip", export.clone()).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text);
    assert_eq!(
        r.json()["data"],
        json!({ "created": 0, "replaced": 0, "skipped": 2 })
    );

    // Replace changes the existing ones, create adds new ones, blank lines are fine.
    let text = format!(
        "{}\n\n{}\n{}\n",
        json!({ "username": "alice", "password": "changed", "packages": ["silver"] }),
        json!({ "username": "carol", "password": "pw3", "expires_at": null, "trial": true }),
        json!({ "username": "bob", "password": "pw2", "enabled": true, "max_connections": 0,
               "allowed_user_agents": ["vlc"], "id": 77, "created_at": 1, "updated_at": 2 }),
    );
    let r = import("replace", text).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text);
    assert_eq!(
        r.json()["data"],
        json!({ "created": 1, "replaced": 2, "skipped": 0 })
    );
    let list = c.get("/api/v1/subscribers").await.json()["data"]["items"].clone();
    let by = |name: &str| {
        list.as_array()
            .unwrap()
            .iter()
            .find(|i| i["username"] == name)
            .unwrap()
            .clone()
    };
    assert_eq!(by("alice")["password"], "changed");
    assert_eq!(by("alice")["packages"], json!(["silver"]));
    assert_eq!(
        by("alice")["max_connections"],
        1,
        "a replace is a whole record: missing fields take defaults"
    );
    assert_eq!(by("alice")["allowed_ips"], json!([]));
    assert_eq!(by("bob")["enabled"], true);
    assert_eq!(by("bob")["max_connections"], 0);
    assert_ne!(by("bob")["id"], 77, "ids come from the store");
    assert_eq!(by("carol")["state"], "trial");

    // Bad lines refuse everything and are all reported.
    let text = [
        json!({ "username": "ok1", "password": "x" }).to_string(),
        "{not json".to_owned(),
        json!({ "username": "bad name", "password": "", "allowed_ips": ["1.2.3.4/99"] })
            .to_string(),
        json!({ "username": "ok1", "password": "again" }).to_string(),
        json!({ "username": "ok2", "password": "x", "mystery": true }).to_string(),
        json!({ "password": "x" }).to_string(),
    ]
    .join("\n");
    let r = import("skip", text).await;
    assert_eq!(r.status, StatusCode::UNPROCESSABLE_ENTITY, "{}", r.text);
    assert_eq!(code(&r), "import_invalid");
    let mut got = paths(&r);
    got.sort();
    assert_eq!(
        got,
        [
            "line 2",
            "line 3.allowed_ips[0]",
            "line 3.password",
            "line 3.username",
            "line 4.username",
            "line 5",
            "line 6",
        ]
    );
    assert!(
        c.get("/api/v1/subscribers?search=ok").await.json()["data"]["items"]
            .as_array()
            .unwrap()
            .is_empty()
    );
    let r = import("merge", String::new()).await;
    assert_eq!(paths(&r), ["mode"]);

    // Too many errors are summarised.
    let text = (0..150).map(|_| "{").collect::<Vec<_>>().join("\n");
    let r = import("skip", text).await;
    let details = r.json()["error"]["details"].as_array().unwrap().clone();
    assert_eq!(details.len(), 101);
    assert_eq!(details[100]["message"], "and 50 more");

    // The body is bounded.
    let r = c
        .raw(
            Some(&c.admin),
            Method::POST,
            "/api/v1/subscribers/import",
            vec![b' '; (32 << 20) + 1],
            "application/x-ndjson",
        )
        .await;
    assert_eq!(r.status, StatusCode::PAYLOAD_TOO_LARGE);
    assert_eq!(code(&r), "body_too_large");

    // A big import goes through in batches.
    let text: String = (0..12_000)
        .map(|n| {
            format!(
                "{}\n",
                json!({ "username": format!("bulk{n}"), "password": "p" })
            )
        })
        .collect();
    let r = import("skip", text).await;
    assert_eq!(r.json()["data"]["created"], 12_000, "{}", r.text);
    assert_eq!(
        c.get("/api/v1/subscribers?limit=1").await.json()["data"]["total"],
        12_003
    );
}

#[tokio::test]
async fn kick_and_sessions_follow_the_subscriber() {
    let c = Ctx::start("kick", true).await;
    let a = c
        .make(json!({ "username": "ann1", "password": "pw", "packages": ["gold"], "max_connections": 3 }))
        .await;
    let b = c
        .make(json!({ "username": "bob1", "password": "pw", "packages": ["*"], "max_connections": 3 }))
        .await;
    let (a_id, b_id) = (a["id"].as_u64().unwrap(), b["id"].as_u64().unwrap());
    let one = c.connect("ann1", "pw", "192.0.2.21").await;
    let two = c.connect("ann1", "pw", "192.0.2.22").await;
    let other = c.connect("bob1", "pw", "192.0.2.23").await;

    let r = c.get(&format!("/api/v1/subscribers/{a_id}")).await;
    assert_eq!(r.json()["data"]["active_connections"], 2);
    assert!(r.json()["data"]["last_seen"].as_u64().unwrap() > 0);
    let r = c.get(&format!("/api/v1/subscribers/{a_id}/sessions")).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text);
    let sessions = r.json()["data"].clone();
    let ips: BTreeSet<&str> = sessions
        .as_array()
        .unwrap()
        .iter()
        .map(|s| s["ip"].as_str().unwrap())
        .collect();
    assert_eq!(ips, BTreeSet::from(["192.0.2.21", "192.0.2.22"]));
    assert!(
        sessions
            .as_array()
            .unwrap()
            .iter()
            .all(|s| s["user"] == "ann1")
    );
    assert_eq!(
        c.get(&format!("/api/v1/subscribers/{b_id}/sessions"))
            .await
            .json()["data"]
            .as_array()
            .unwrap()
            .len(),
        1
    );
    assert_eq!(
        c.get("/api/v1/subscribers/9999/sessions").await.status,
        StatusCode::NOT_FOUND
    );

    // Kick closes only this subscriber's sessions; they may connect again.
    let r = c
        .post(&format!("/api/v1/subscribers/{a_id}/kick"), json!({}))
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text);
    assert_eq!(r.json()["data"]["closed"], 2);
    assert_eq!(one.session().close_reason(), Some("closed_by_admin"));
    assert_eq!(two.session().close_reason(), Some("closed_by_admin"));
    assert_eq!(other.session().close_reason(), None);
    drop((one, two));
    let r = c.get(&format!("/api/v1/subscribers/{a_id}")).await;
    assert_eq!(r.json()["data"]["active_connections"], 0);
    let _again = c.connect("ann1", "pw", "192.0.2.21").await;
    let r = c
        .post(&format!("/api/v1/subscribers/{b_id}/kick"), json!({}))
        .await;
    assert_eq!(r.json()["data"]["closed"], 1);
    drop(other);
    assert_eq!(
        c.post("/api/v1/subscribers/9999/kick", json!({}))
            .await
            .status,
        StatusCode::NOT_FOUND
    );
    // Nothing to kick is fine.
    let r = c
        .post(&format!("/api/v1/subscribers/{b_id}/kick"), json!({}))
        .await;
    assert_eq!(r.json()["data"]["closed"], 0);
}

#[tokio::test]
async fn packages_merge_declared_streams_and_subscriber_names() {
    let c = Ctx::start("packages", true).await;
    c.make(json!({ "username": "p1", "packages": ["gold", "extra"] }))
        .await;
    c.make(json!({ "username": "p2", "packages": ["gold", "implicit"] }))
        .await;
    c.make(json!({ "username": "p3", "packages": ["*"] })).await;
    let r = c
        .call(&c.observer, Method::GET, "/api/v1/packages", None)
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text);
    let data = r.json()["data"].clone();
    assert_eq!(data["wildcard_subscribers"], 1);
    assert_eq!(
        data["packages"],
        json!([
            { "id": "extra", "declared": false, "streams": [], "subscribers": 1 },
            { "id": "gold", "name": "Gold", "declared": true, "streams": ["s1"], "subscribers": 2 },
            { "id": "implicit", "declared": false, "streams": ["s1"], "subscribers": 1 },
        ])
    );
}

#[tokio::test]
async fn every_mutation_is_audited_and_no_record_holds_a_password() {
    let c = Ctx::start("audit", true).await;
    let a = c
        .make(json!({ "username": "audited", "password": "PW-never-in-audit-1" }))
        .await;
    let id = a["id"].as_u64().unwrap();
    let r = c
        .put(
            &format!("/api/v1/subscribers/{id}"),
            json!({ "password": "PW-never-in-audit-2", "notes": "x" }),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK);
    c.post(
        "/api/v1/subscribers/bulk",
        json!({ "action": "create", "count": 3, "prefix": "bk", "template": { "password": "PW-never-in-audit-3" } }),
    )
    .await;
    c.post(
        "/api/v1/subscribers/bulk",
        json!({ "action": "disable", "filter": { "search": "bk" } }),
    )
    .await;
    c.post(&format!("/api/v1/subscribers/{id}/kick"), json!({}))
        .await;
    let import = format!(
        "{}\n",
        json!({ "username": "imp", "password": "PW-never-in-audit-4" })
    );
    let r = c
        .raw(
            Some(&c.admin),
            Method::POST,
            "/api/v1/subscribers/import",
            import.into_bytes(),
            "application/x-ndjson",
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.text);
    c.call(&c.admin, Method::GET, "/api/v1/subscribers/export", None)
        .await;
    c.delete(&format!("/api/v1/subscribers/{id}")).await;
    // A refused change leaves no record.
    c.post("/api/v1/subscribers", json!({ "username": "bad name" }))
        .await;

    let records = c.audit().await;
    let actions: Vec<&str> = records
        .iter()
        .filter_map(|r| r["action"].as_str())
        .filter(|a| a.starts_with("subscriber."))
        .collect();
    assert_eq!(
        actions,
        [
            "subscriber.create",
            "subscriber.update",
            "subscriber.create",
            "subscriber.disable",
            "subscriber.kick",
            "subscriber.import",
            "subscriber.export",
            "subscriber.delete",
        ]
    );
    let first = records
        .iter()
        .find(|r| r["action"] == "subscriber.create")
        .unwrap();
    assert_eq!(first["target"], "audited");
    assert_eq!(first["actor"], "token");
    assert_eq!(first["actor_name"], "ops");
    assert_eq!(first["role"], "operator");
    assert_eq!(first["detail"]["id"], id);
    let update = records
        .iter()
        .find(|r| r["action"] == "subscriber.update")
        .unwrap();
    assert_eq!(update["detail"]["changed"], json!(["password", "notes"]));
    let bulk = records
        .iter()
        .find(|r| r["action"] == "subscriber.disable")
        .unwrap();
    assert_eq!(bulk["detail"]["bulk"], true);
    assert_eq!(bulk["detail"]["count"], 3);
    assert_eq!(bulk["target"], "3 subscribers");
    let export = records
        .iter()
        .find(|r| r["action"] == "subscriber.export")
        .unwrap();
    assert_eq!(export["role"], "admin");
    assert_eq!(export["detail"]["count"], 5);
    let all = serde_json::to_string(&records).unwrap();
    assert!(
        !all.contains("PW-never-in-audit"),
        "a password reached the audit log"
    );
}
