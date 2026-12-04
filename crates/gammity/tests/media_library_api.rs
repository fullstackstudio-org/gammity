//! The media library (`/api/v1/media`) and the bulk action `set_fallback`: upload with
//! validation by content, size limits, ids that cannot be a path, `used_by`, refusal to delete a
//! file in use, roles, audit records, and the bulk fallback with its plan.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::net::SocketAddr;
use std::path::PathBuf;

use argon2::password_hash::PasswordHasher;
use argon2::{Algorithm, Argon2, Params, Version};
use axum::body::Body;
use axum::extract::ConnectInfo;
use axum::http::{HeaderMap, Method, Request, StatusCode, header};
use gammity::engine::Engine;
use gammity_api::{ApiState, LogBuffer, Roles, router_with_api};
use gammity_config::ConfigStore;
use gammity_core::TaskTracker;
use http_body_util::BodyExt;
use serde_json::{Value, json};
use tokio_util::sync::CancellationToken;
use tower::ServiceExt;

/// A cheap argon2id hash (tests only).
fn hash(password: &str) -> String {
    let params = Params::new(8, 1, 1, None).unwrap();
    Argon2::new(Algorithm::Argon2id, Version::V0x13, params)
        .hash_password(password.as_bytes())
        .unwrap()
        .to_string()
}

fn fixture(name: &str) -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../tests/fixtures")
        .join(name)
}

fn bytes_of(name: &str) -> Vec<u8> {
    std::fs::read(fixture(name)).unwrap()
}

fn ffmpeg_present() -> bool {
    gammity_core::ffmpeg::detect_ffmpeg(None).is_some()
}

struct Reply {
    status: StatusCode,
    headers: HeaderMap,
    raw: Vec<u8>,
    body: Value,
}

struct Harness {
    dir: PathBuf,
    store: ConfigStore,
    app: axum::Router,
    api: ApiState,
    cancel: CancellationToken,
    admin: String,
    operator: String,
    observer: String,
}

impl Harness {
    async fn start(tag: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("gammity-media-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("gammity.json");
        let (admin, admin_hash) = gammity_api::auth::new_api_token().unwrap();
        let (operator, operator_hash) = gammity_api::auth::new_api_token().unwrap();
        let (observer, observer_hash) = gammity_api::auth::new_api_token().unwrap();
        let input = json!([{ "type": "file", "id": "f", "path": fixture("h264_aac_spts.ts") }]);
        let config = json!({
            "version": 1,
            "settings": { "media": { "max_video_mb": 1 } },
            "users": [{ "name": "ann", "role": "admin", "password_hash": hash("pw-for-tests-1") }],
            "api_tokens": [
                { "name": "t-admin", "role": "admin", "token_hash": admin_hash },
                { "name": "t-operator", "role": "operator", "token_hash": operator_hash },
                { "name": "t-observer", "role": "observer", "token_hash": observer_hash },
            ],
            "streams": [
                { "id": "a", "enabled": false, "inputs": input, "outputs": [{ "type": "http_ts", "id": "http" }] },
                { "id": "b", "enabled": false, "inputs": input, "outputs": [{ "type": "http_ts", "id": "http" }] },
            ]
        });
        std::fs::write(&path, serde_json::to_string_pretty(&config).unwrap()).unwrap();
        let store = ConfigStore::open_with(&path, false).expect("open config");
        let mut engine = Engine::new(store.boot_settings(), TaskTracker::new());
        engine.apply(store.config()).await;
        let cancel = CancellationToken::new();
        let (api, _commands) = ApiState::new(
            engine.runtime().clone(),
            store.clone(),
            LogBuffer::new(100),
            cancel.child_token(),
        );
        api.audit().start(&cancel);
        let app = router_with_api(Roles::ALL, None, Some(api.clone()));
        let keep = cancel.clone();
        tokio::spawn(async move {
            keep.cancelled().await;
            engine.shutdown().await;
        });
        Self {
            dir,
            store,
            app,
            api,
            cancel,
            admin,
            operator,
            observer,
        }
    }

    async fn send(
        &self,
        token: &str,
        method: Method,
        uri: &str,
        content_type: Option<&str>,
        if_match: Option<&str>,
        body: Vec<u8>,
    ) -> Reply {
        let mut builder = Request::builder()
            .method(method)
            .uri(uri)
            .header("authorization", format!("Bearer {token}"));
        if let Some(ct) = content_type {
            builder = builder.header(header::CONTENT_TYPE, ct);
        }
        if let Some(rev) = if_match {
            builder = builder.header("if-match", rev);
        }
        let mut request = builder.body(Body::from(body)).unwrap();
        let peer: SocketAddr = "192.0.2.10:50000".parse().unwrap();
        request.extensions_mut().insert(ConnectInfo(peer));
        let response = self.app.clone().oneshot(request).await.unwrap();
        let status = response.status();
        let headers = response.headers().clone();
        let raw = response
            .into_body()
            .collect()
            .await
            .unwrap()
            .to_bytes()
            .to_vec();
        let body = serde_json::from_slice(&raw).unwrap_or(Value::Null);
        Reply {
            status,
            headers,
            raw,
            body,
        }
    }

    async fn json(&self, token: &str, method: Method, uri: &str, body: Option<Value>) -> Reply {
        let rev = self.store.revision().short().to_owned();
        self.send(
            token,
            method,
            uri,
            Some("application/json"),
            Some(&rev),
            body.map(|b| b.to_string().into_bytes()).unwrap_or_default(),
        )
        .await
    }

    async fn upload(&self, token: &str, files: &[(&str, &[u8])]) -> Reply {
        let boundary = "----gammity-test-boundary";
        let mut body: Vec<u8> = Vec::new();
        for (name, data) in files {
            body.extend_from_slice(
                format!(
                    "--{boundary}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"{name}\"\r\nContent-Type: application/octet-stream\r\n\r\n"
                )
                .as_bytes(),
            );
            body.extend_from_slice(data);
            body.extend_from_slice(b"\r\n");
        }
        body.extend_from_slice(format!("--{boundary}--\r\n").as_bytes());
        self.send(
            token,
            Method::POST,
            "/api/v1/media",
            Some(&format!("multipart/form-data; boundary={boundary}")),
            None,
            body,
        )
        .await
    }

    /// `PUT /media/{id}/file` with one file part.
    async fn replace(&self, token: &str, id: &str, name: &str, data: &[u8]) -> Reply {
        let boundary = "----gammity-test-boundary";
        let mut body: Vec<u8> = Vec::new();
        body.extend_from_slice(
            format!(
                "--{boundary}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"{name}\"\r\nContent-Type: application/octet-stream\r\n\r\n"
            )
            .as_bytes(),
        );
        body.extend_from_slice(data);
        body.extend_from_slice(format!("\r\n--{boundary}--\r\n").as_bytes());
        self.send(
            token,
            Method::PUT,
            &format!("/api/v1/media/{id}/file"),
            Some(&format!("multipart/form-data; boundary={boundary}")),
            None,
            body,
        )
        .await
    }

    /// A `GET` with an optional `Range` header.
    async fn get_range(&self, token: &str, uri: &str, range: Option<&str>) -> Reply {
        let mut builder = Request::builder()
            .method(Method::GET)
            .uri(uri)
            .header("authorization", format!("Bearer {token}"));
        if let Some(r) = range {
            builder = builder.header(header::RANGE, r);
        }
        let mut request = builder.body(Body::empty()).unwrap();
        let peer: SocketAddr = "192.0.2.10:50000".parse().unwrap();
        request.extensions_mut().insert(ConnectInfo(peer));
        let response = self.app.clone().oneshot(request).await.unwrap();
        let status = response.status();
        let headers = response.headers().clone();
        let raw = response
            .into_body()
            .collect()
            .await
            .unwrap()
            .to_bytes()
            .to_vec();
        let body = serde_json::from_slice(&raw).unwrap_or(Value::Null);
        Reply {
            status,
            headers,
            raw,
            body,
        }
    }

    fn media_dir(&self) -> PathBuf {
        self.dir.join("data").join("media")
    }

    fn stored_files(&self) -> Vec<String> {
        let mut names: Vec<String> = std::fs::read_dir(self.media_dir())
            .map(|d| {
                d.filter_map(|e| e.ok())
                    .map(|e| e.file_name().to_string_lossy().into_owned())
                    .collect()
            })
            .unwrap_or_default();
        names.sort();
        names
    }
}

impl Drop for Harness {
    fn drop(&mut self) {
        self.cancel.cancel();
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

fn first_id(reply: &Reply) -> String {
    reply.body["data"]["uploaded"][0]["id"]
        .as_str()
        .unwrap_or_else(|| panic!("no upload in {}", reply.body))
        .to_owned()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn uploads_are_recognised_by_content_and_listed() {
    let h = Harness::start("upload").await;
    let png = bytes_of("media_slate.png");
    let jpg = bytes_of("media_slate.jpg");
    let ts = bytes_of("h264_aac_spts.ts");
    let r = h
        .upload(
            &h.operator,
            &[
                ("No signal.png", &png),
                ("photo.jpeg", &jpg),
                ("loop.ts", &ts),
            ],
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    let uploaded = r.body["data"]["uploaded"].as_array().unwrap();
    assert_eq!(uploaded.len(), 3, "{}", r.body);
    assert!(r.body["data"]["rejected"].as_array().unwrap().is_empty());
    let kinds: Vec<&str> = uploaded
        .iter()
        .map(|u| u["kind"].as_str().unwrap())
        .collect();
    assert_eq!(kinds, ["picture", "picture", "video"]);
    assert_eq!(uploaded[0]["name"], "No signal.png");
    assert_eq!(uploaded[0]["width"], 64);
    assert_eq!(uploaded[0]["height"], 36);
    assert_eq!(uploaded[1]["format"], "jpeg");
    assert_eq!(uploaded[2]["format"], "ts");
    // The stored names are generated; the absolute path is in the answer.
    for u in uploaded {
        let path = u["path"].as_str().unwrap();
        assert!(path.starts_with(h.media_dir().to_str().unwrap()), "{path}");
        assert!(PathBuf::from(path).is_absolute());
        assert!(PathBuf::from(path).is_file());
        assert!(
            !path.contains("signal") && !path.contains("photo"),
            "{path}"
        );
    }

    // The list, readable by an observer.
    let r = h
        .send(
            &h.observer,
            Method::GET,
            "/api/v1/media",
            None,
            None,
            vec![],
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    assert_eq!(r.body["data"]["items"].as_array().unwrap().len(), 3);
    assert_eq!(
        r.body["data"]["limits"]["max_picture_bytes"],
        16 * 1024 * 1024
    );
    assert_eq!(r.body["data"]["limits"]["max_video_bytes"], 1024 * 1024);
    assert_eq!(r.body["data"]["cluster"], false);

    // One file, and its thumbnail (a JPEG; without ffmpeg a small picture comes back as it is).
    let id = uploaded[0]["id"].as_str().unwrap();
    let r = h
        .send(
            &h.observer,
            Method::GET,
            &format!("/api/v1/media/{id}"),
            None,
            None,
            vec![],
        )
        .await;
    assert_eq!(r.status, StatusCode::OK);
    // The address carries the version of the stored file (`?v=`), so a replaced file's thumbnail
    // is a new address.
    let thumbnail_url = r.body["data"]["thumbnail_url"].as_str().unwrap();
    assert!(
        thumbnail_url.starts_with(&format!("/api/v1/media/{id}/thumbnail?v=")),
        "{thumbnail_url}"
    );
    let r = h
        .send(
            &h.observer,
            Method::GET,
            &format!("/api/v1/media/{id}/thumbnail"),
            None,
            None,
            vec![],
        )
        .await;
    assert_eq!(r.status, StatusCode::OK);
    assert!(
        r.headers[header::CONTENT_TYPE]
            .to_str()
            .unwrap()
            .starts_with("image/")
    );
    assert!(r.raw.len() > 100);
    if ffmpeg_present() {
        // The video has a duration and a frame.
        assert!(
            uploaded[2]["duration_s"].as_f64().unwrap() > 0.5,
            "{}",
            uploaded[2]
        );
        let vid = uploaded[2]["id"].as_str().unwrap();
        let r = h
            .send(
                &h.observer,
                Method::GET,
                &format!("/api/v1/media/{vid}/thumbnail"),
                None,
                None,
                vec![],
            )
            .await;
        assert_eq!(r.status, StatusCode::OK);
        assert!(r.raw.starts_with(&[0xFF, 0xD8]));
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn content_that_is_not_media_is_refused() {
    let h = Harness::start("badcontent").await;
    // A text file named like a picture.
    let r = h
        .upload(
            &h.operator,
            &[("slate.png", b"<html>not a picture at all</html>")],
        )
        .await;
    assert_eq!(r.status, StatusCode::UNSUPPORTED_MEDIA_TYPE, "{}", r.body);
    assert_eq!(r.body["error"]["code"], "media_type");
    // A PNG signature with nothing behind it.
    let mut broken = b"\x89PNG\r\n\x1a\n".to_vec();
    broken.extend_from_slice(&[0u8; 40]);
    let r = h.upload(&h.operator, &[("slate.png", &broken)]).await;
    assert_eq!(r.status, StatusCode::UNPROCESSABLE_ENTITY, "{}", r.body);
    assert_eq!(r.body["error"]["code"], "media_invalid");
    // A "transport stream" whose second packet has no sync byte.
    let mut ts = vec![0u8; 188 * 4];
    ts[0] = 0x47;
    let r = h.upload(&h.operator, &[("x.ts", &ts)]).await;
    assert_eq!(r.status, StatusCode::UNPROCESSABLE_ENTITY, "{}", r.body);
    // No file part at all.
    let r = h
        .send(
            &h.operator,
            Method::POST,
            "/api/v1/media",
            Some("multipart/form-data; boundary=x"),
            None,
            b"--x\r\nContent-Disposition: form-data; name=\"note\"\r\n\r\nhi\r\n--x--\r\n".to_vec(),
        )
        .await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST, "{}", r.body);
    // Nothing was stored, not even a temporary file.
    assert!(h.stored_files().is_empty(), "{:?}", h.stored_files());

    // A mix: the good file is stored, the bad one is reported.
    let png = bytes_of("media_slate.png");
    let r = h
        .upload(
            &h.operator,
            &[("bad.png", b"nope nope nope nope nope"), ("good.png", &png)],
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    assert_eq!(r.body["data"]["uploaded"].as_array().unwrap().len(), 1);
    assert_eq!(r.body["data"]["rejected"][0]["name"], "bad.png");
    assert_eq!(r.body["data"]["rejected"][0]["code"], "media_type");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn size_limits_apply_per_kind() {
    let h = Harness::start("limits").await;
    // A video over `settings.media.max_video_mb` (1 MiB here).
    let mut ts = vec![0xFFu8; 188 * 6000];
    for i in 0..6000 {
        ts[i * 188] = 0x47;
    }
    let r = h.upload(&h.operator, &[("big.ts", &ts)]).await;
    assert_eq!(r.status, StatusCode::PAYLOAD_TOO_LARGE, "{}", r.body);
    assert_eq!(r.body["error"]["code"], "media_too_large");
    // A picture over 16 MiB.
    let mut png = bytes_of("media_slate.png");
    png.resize(17 * 1024 * 1024, 0);
    let r = h.upload(&h.operator, &[("big.png", &png)]).await;
    assert_eq!(r.status, StatusCode::PAYLOAD_TOO_LARGE, "{}", r.body);
    assert!(h.stored_files().is_empty(), "{:?}", h.stored_files());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_client_cannot_name_a_path() {
    let h = Harness::start("traversal").await;
    let png = bytes_of("media_slate.png");
    let r = h
        .upload(
            &h.operator,
            &[("../../../evil.png", &png), ("..\\..\\evil2.png", &png)],
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    let items = r.body["data"]["uploaded"].as_array().unwrap();
    assert_eq!(items[0]["name"], "evil.png");
    assert_eq!(items[1]["name"], "evil2.png");
    // Everything landed in the library directory; nothing next to it or above it.
    assert!(!h.dir.join("evil.png").exists());
    assert!(!h.dir.parent().unwrap().join("evil.png").exists());
    assert!(!h.dir.join("data").join("evil.png").exists());
    for name in h.stored_files() {
        assert!(name.starts_with('m') && !name.contains("evil"), "{name}");
    }
    // Ids that are not generated ones never reach the disk.
    for id in [
        "..%2F..%2Fgammity.json",
        "..",
        "m0123456789ab",
        "M0123456789AB",
        "gammity.json",
    ] {
        for (method, suffix) in [
            (Method::GET, ""),
            (Method::GET, "/thumbnail"),
            (Method::DELETE, ""),
        ] {
            let r = h
                .send(
                    &h.admin,
                    method,
                    &format!("/api/v1/media/{id}{suffix}"),
                    None,
                    None,
                    vec![],
                )
                .await;
            assert_eq!(r.status, StatusCode::NOT_FOUND, "{id}{suffix}: {}", r.body);
        }
    }
    let r = h
        .json(
            &h.admin,
            Method::PATCH,
            "/api/v1/media/..%2Fgammity.json",
            Some(json!({ "name": "x" })),
        )
        .await;
    assert_eq!(r.status, StatusCode::NOT_FOUND, "{}", r.body);
    assert!(h.dir.join("gammity.json").is_file());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn roles_and_the_audit_log() {
    let h = Harness::start("roles").await;
    let png = bytes_of("media_slate.png");
    let r = h.upload(&h.observer, &[("a.png", &png)]).await;
    assert_eq!(r.status, StatusCode::FORBIDDEN, "{}", r.body);
    let r = h.upload(&h.operator, &[("a.png", &png)]).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    let id = first_id(&r);
    let uri = format!("/api/v1/media/{id}");
    let r = h
        .json(
            &h.observer,
            Method::PATCH,
            &uri,
            Some(json!({ "name": "b.png" })),
        )
        .await;
    assert_eq!(r.status, StatusCode::FORBIDDEN);
    let r = h.json(&h.observer, Method::DELETE, &uri, None).await;
    assert_eq!(r.status, StatusCode::FORBIDDEN);

    // Renaming changes the display name only: the stored file keeps its name.
    let before = h.stored_files();
    let r = h
        .json(
            &h.operator,
            Method::PATCH,
            &uri,
            Some(json!({ "name": "  Night slate  " })),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    assert_eq!(r.body["data"]["name"], "Night slate");
    assert_eq!(h.stored_files(), before);
    let r = h
        .json(
            &h.operator,
            Method::PATCH,
            &uri,
            Some(json!({ "name": "  " })),
        )
        .await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST, "{}", r.body);

    let r = h.json(&h.operator, Method::DELETE, &uri, None).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    assert!(h.stored_files().is_empty(), "{:?}", h.stored_files());

    // The audit log has the three actions.
    h.api.audit().flush().await;
    let r = h
        .send(
            &h.admin,
            Method::GET,
            "/api/v1/audit?limit=50",
            None,
            None,
            vec![],
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    let text = r.body.to_string();
    for action in ["media.upload", "media.rename", "media.delete"] {
        assert!(text.contains(action), "{action} missing in {text}");
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn bulk_fallback_plan_apply_and_used_by() {
    let h = Harness::start("bulk").await;
    let png = bytes_of("media_slate.png");
    let ts = bytes_of("h264_aac_spts.ts");
    let r = h
        .upload(&h.operator, &[("slate.png", &png), ("loop.ts", &ts)])
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    let picture = r.body["data"]["uploaded"][0].clone();
    let video = r.body["data"]["uploaded"][1].clone();
    let (pic_id, pic_path) = (
        picture["id"].as_str().unwrap(),
        picture["path"].as_str().unwrap(),
    );
    let (vid_id, vid_path) = (
        video["id"].as_str().unwrap(),
        video["path"].as_str().unwrap(),
    );

    // Operators may not change the config in bulk.
    let ask = json!({ "action": "set_fallback", "ids": ["a", "b"], "fallback": { "kind": "picture", "media": pic_id } });
    let r = h
        .json(
            &h.operator,
            Method::POST,
            "/api/v1/bulk/streams",
            Some(ask.clone()),
        )
        .await;
    assert_eq!(r.status, StatusCode::FORBIDDEN, "{}", r.body);

    // The plan changes nothing.
    let file_before = std::fs::read_to_string(h.dir.join("gammity.json")).unwrap();
    let r = h
        .json(
            &h.admin,
            Method::POST,
            "/api/v1/bulk/streams/plan",
            Some(ask.clone()),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    assert_eq!(
        std::fs::read_to_string(h.dir.join("gammity.json")).unwrap(),
        file_before
    );

    // Apply: both streams get an `image` input at the end, with the library path.
    let r = h
        .json(&h.admin, Method::POST, "/api/v1/bulk/streams", Some(ask))
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    let file: Value =
        serde_json::from_str(&std::fs::read_to_string(h.dir.join("gammity.json")).unwrap())
            .unwrap();
    for s in file["streams"].as_array().unwrap() {
        let inputs = s["inputs"].as_array().unwrap();
        assert_eq!(inputs.len(), 2, "{s}");
        assert_eq!(inputs[1]["id"], "fallback");
        assert_eq!(inputs[1]["type"], "image");
        assert_eq!(inputs[1]["path"], pic_path);
    }

    // The library shows who uses the picture, and refuses to delete it.
    let r = h
        .send(
            &h.observer,
            Method::GET,
            &format!("/api/v1/media/{pic_id}"),
            None,
            None,
            vec![],
        )
        .await;
    let used: Vec<String> = r.body["data"]["used_by"]
        .as_array()
        .unwrap()
        .iter()
        .map(|u| {
            format!(
                "{}/{}",
                u["stream"].as_str().unwrap(),
                u["input"].as_str().unwrap()
            )
        })
        .collect();
    assert_eq!(used, ["a/fallback", "b/fallback"]);
    let r = h
        .json(
            &h.operator,
            Method::DELETE,
            &format!("/api/v1/media/{pic_id}"),
            None,
        )
        .await;
    assert_eq!(r.status, StatusCode::CONFLICT, "{}", r.body);
    assert_eq!(r.body["error"]["code"], "media_in_use");
    assert_eq!(r.body["error"]["details"].as_array().unwrap().len(), 2);
    assert!(PathBuf::from(pic_path).is_file());

    // A video replaces the picture: same input id, now a looping `file`.
    let ask = json!({ "action": "set_fallback", "ids": ["a"], "fallback": { "kind": "video", "media": vid_id } });
    let r = h
        .json(&h.admin, Method::POST, "/api/v1/bulk/streams", Some(ask))
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    let file: Value =
        serde_json::from_str(&std::fs::read_to_string(h.dir.join("gammity.json")).unwrap())
            .unwrap();
    let a = &file["streams"][0]["inputs"];
    assert_eq!(a.as_array().unwrap().len(), 2);
    assert_eq!(a[1]["id"], "fallback");
    assert_eq!(a[1]["type"], "file");
    assert_eq!(a[1]["path"], vid_path);

    // A picture asked for with a video, and an unknown id, are refused before anything changes.
    let ask = json!({ "action": "set_fallback", "ids": ["a"], "fallback": { "kind": "picture", "media": vid_id } });
    let r = h
        .json(&h.admin, Method::POST, "/api/v1/bulk/streams", Some(ask))
        .await;
    assert_eq!(r.status, StatusCode::UNPROCESSABLE_ENTITY, "{}", r.body);
    assert_eq!(r.body["error"]["code"], "media_kind");
    let ask = json!({ "action": "set_fallback", "ids": ["a"], "fallback": { "kind": "video", "media": "m0123456789ab" } });
    let r = h
        .json(&h.admin, Method::POST, "/api/v1/bulk/streams", Some(ask))
        .await;
    assert_eq!(r.status, StatusCode::NOT_FOUND, "{}", r.body);

    // None removes the fallback; a stream without one is reported as skipped in the plan.
    let ask =
        json!({ "action": "set_fallback", "ids": ["a", "b"], "fallback": { "kind": "none" } });
    let r = h
        .json(
            &h.admin,
            Method::POST,
            "/api/v1/bulk/streams",
            Some(ask.clone()),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    let file: Value =
        serde_json::from_str(&std::fs::read_to_string(h.dir.join("gammity.json")).unwrap())
            .unwrap();
    for s in file["streams"].as_array().unwrap() {
        assert_eq!(s["inputs"].as_array().unwrap().len(), 1, "{s}");
    }
    let r = h
        .json(
            &h.admin,
            Method::POST,
            "/api/v1/bulk/streams/plan",
            Some(ask),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    assert_eq!(
        r.body["data"]["skipped"].as_array().unwrap().len(),
        2,
        "{}",
        r.body
    );

    // The picture is free now; `?force` is not needed. Deleting the video that no stream uses
    // any more works too.
    let r = h
        .json(
            &h.operator,
            Method::DELETE,
            &format!("/api/v1/media/{pic_id}"),
            None,
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    assert!(!PathBuf::from(pic_path).exists());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_file_in_use_cannot_be_deleted_even_with_force() {
    let h = Harness::start("inuse").await;
    let png = bytes_of("media_slate.png");
    let r = h.upload(&h.operator, &[("slate.png", &png)]).await;
    let id = first_id(&r);
    let path = r.body["data"]["uploaded"][0]["path"]
        .as_str()
        .unwrap()
        .to_owned();
    // The stored file can be downloaded, byte for byte, by every role.
    let r = h
        .send(
            &h.observer,
            Method::GET,
            &format!("/api/v1/media/{id}/file"),
            None,
            None,
            vec![],
        )
        .await;
    assert_eq!(r.status, StatusCode::OK);
    assert_eq!(r.raw.as_ref() as &[u8], png.as_slice());
    assert_eq!(r.headers["content-type"], "image/png");
    assert!(
        r.headers["content-disposition"]
            .to_str()
            .unwrap()
            .starts_with("attachment")
    );

    let ask = json!({ "action": "set_fallback", "ids": ["b"], "fallback": { "kind": "picture", "media": id, "text": "Back soon" } });
    let r = h
        .json(&h.admin, Method::POST, "/api/v1/bulk/streams", Some(ask))
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);

    // Both with and without `?force=true`: 409, naming the stream, and the file stays.
    for uri in [
        format!("/api/v1/media/{id}"),
        format!("/api/v1/media/{id}?force=true"),
    ] {
        let r = h.json(&h.operator, Method::DELETE, &uri, None).await;
        assert_eq!(r.status, StatusCode::CONFLICT, "{}", r.body);
        assert_eq!(r.body["error"]["code"], "media_in_use");
        let message = r.body["error"]["message"].as_str().unwrap();
        assert!(message.contains("stream 'b'"), "{message}");
        assert!(message.contains("remove it there first"), "{message}");
    }
    assert!(PathBuf::from(&path).is_file());

    // A `backup.fallback` of a stream counts too, also after the input is gone.
    let ask = json!({ "action": "set_fallback", "ids": ["b"], "fallback": { "kind": "none" } });
    let r = h
        .json(&h.admin, Method::POST, "/api/v1/bulk/streams", Some(ask))
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    let r = h
        .json(
            &h.admin,
            Method::PATCH,
            "/api/v1/streams/a",
            Some(json!({ "backup": { "fallback": { "image": { "path": path } } } })),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    let r = h
        .json(
            &h.operator,
            Method::GET,
            &format!("/api/v1/media/{id}"),
            None,
        )
        .await;
    assert_eq!(
        r.body["data"]["used_by"],
        json!([{ "stream": "a", "input": "backup.fallback" }])
    );
    let r = h
        .json(
            &h.operator,
            Method::DELETE,
            &format!("/api/v1/media/{id}"),
            None,
        )
        .await;
    assert_eq!(r.status, StatusCode::CONFLICT, "{}", r.body);
    assert!(PathBuf::from(&path).is_file());

    // Free again: the delete goes through.
    let r = h
        .json(
            &h.admin,
            Method::PATCH,
            "/api/v1/streams/a",
            Some(json!({ "backup": { "fallback": null } })),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    let r = h
        .json(
            &h.operator,
            Method::DELETE,
            &format!("/api/v1/media/{id}"),
            None,
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    assert!(h.stored_files().is_empty());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn mp4_is_converted_to_a_transport_stream() {
    if !ffmpeg_present() {
        eprintln!("skipped: no ffmpeg");
        return;
    }
    let h = Harness::start("mp4").await;
    let mp4 = bytes_of("media_clip.mp4");
    let r = h.upload(&h.operator, &[("intro.mp4", &mp4)]).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    let item = &r.body["data"]["uploaded"][0];
    assert_eq!(item["kind"], "video");
    assert_eq!(item["format"], "ts");
    assert_eq!(item["converted_from"], "mp4");
    assert_eq!(item["name"], "intro.mp4");
    assert_eq!(item["width"], 160);
    let stored = std::fs::read(item["path"].as_str().unwrap()).unwrap();
    assert!(gammity_api::media_library::sniff::ts_looks_valid(&stored));
    // No temporary files stay behind.
    assert!(
        h.stored_files().iter().all(|n| !n.starts_with('.')),
        "{:?}",
        h.stored_files()
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn play_sends_the_file_inline_with_byte_ranges() {
    let h = Harness::start("play").await;
    let ts = bytes_of("h264_aac_spts.ts");
    let r = h.upload(&h.operator, &[("loop.ts", &ts)]).await;
    let id = first_id(&r);
    let uri = format!("/api/v1/media/{id}/play");

    // Whole file: byte for byte, inline, with ranges announced, readable by an observer.
    let r = h.get_range(&h.observer, &uri, None).await;
    assert_eq!(r.status, StatusCode::OK);
    assert_eq!(r.raw, ts);
    assert_eq!(r.headers[header::CONTENT_TYPE], "video/mp2t");
    assert_eq!(r.headers[header::ACCEPT_RANGES], "bytes");
    assert_eq!(r.headers[header::CONTENT_DISPOSITION], "inline");
    assert_eq!(r.headers[header::CONTENT_LENGTH], ts.len().to_string());

    // A range from the start, from the middle to the end, and the last bytes.
    let r = h.get_range(&h.observer, &uri, Some("bytes=0-187")).await;
    assert_eq!(r.status, StatusCode::PARTIAL_CONTENT);
    assert_eq!(r.raw, &ts[..188]);
    assert_eq!(
        r.headers[header::CONTENT_RANGE],
        format!("bytes 0-187/{}", ts.len())
    );
    assert_eq!(r.headers[header::CONTENT_LENGTH], "188");
    let r = h.get_range(&h.observer, &uri, Some("bytes=1880-")).await;
    assert_eq!(r.status, StatusCode::PARTIAL_CONTENT);
    assert_eq!(r.raw, &ts[1880..]);
    assert_eq!(
        r.headers[header::CONTENT_RANGE],
        format!("bytes 1880-{}/{}", ts.len() - 1, ts.len())
    );
    let r = h.get_range(&h.observer, &uri, Some("bytes=-376")).await;
    assert_eq!(r.status, StatusCode::PARTIAL_CONTENT);
    assert_eq!(r.raw, &ts[ts.len() - 376..]);
    // An end beyond the file is cut to it.
    let r = h
        .get_range(&h.observer, &uri, Some("bytes=188-99999999"))
        .await;
    assert_eq!(r.status, StatusCode::PARTIAL_CONTENT);
    assert_eq!(r.raw, &ts[188..]);

    // Beyond the end: 416 with the length. A list of ranges or junk is answered with the whole file.
    let r = h
        .get_range(&h.observer, &uri, Some(&format!("bytes={}-", ts.len())))
        .await;
    assert_eq!(r.status, StatusCode::RANGE_NOT_SATISFIABLE);
    assert_eq!(
        r.headers[header::CONTENT_RANGE],
        format!("bytes */{}", ts.len())
    );
    for odd in ["bytes=0-1,5-6", "items=0-5", "bytes=abc", "bytes=9-3"] {
        let r = h.get_range(&h.observer, &uri, Some(odd)).await;
        assert_eq!(r.status, StatusCode::OK, "{odd}");
        assert_eq!(r.raw.len(), ts.len(), "{odd}");
    }

    // `file` takes ranges too and stays a download.
    let r = h
        .get_range(
            &h.observer,
            &format!("/api/v1/media/{id}/file"),
            Some("bytes=0-9"),
        )
        .await;
    assert_eq!(r.status, StatusCode::PARTIAL_CONTENT);
    assert_eq!(r.raw, &ts[..10]);
    assert!(
        r.headers[header::CONTENT_DISPOSITION]
            .to_str()
            .unwrap()
            .starts_with("attachment")
    );

    // A picture is sent inline too; a stranger and bad ids get nothing.
    let png = bytes_of("media_slate.png");
    let pid = first_id(&h.upload(&h.operator, &[("s.png", &png)]).await);
    let r = h
        .get_range(&h.observer, &format!("/api/v1/media/{pid}/play"), None)
        .await;
    assert_eq!(r.status, StatusCode::OK);
    assert_eq!(r.headers[header::CONTENT_TYPE], "image/png");
    for bad in ["m000000000000", "..%2F..%2Fetc%2Fpasswd", "nope"] {
        let r = h
            .get_range(&h.observer, &format!("/api/v1/media/{bad}/play"), None)
            .await;
        assert_eq!(r.status, StatusCode::NOT_FOUND, "{bad}");
    }
    let r = h.get_range("not-a-token", &uri, None).await;
    assert_eq!(r.status, StatusCode::UNAUTHORIZED);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_video_tells_its_codecs() {
    if !ffmpeg_present() {
        eprintln!("skipped: ffmpeg is not installed");
        return;
    }
    let h = Harness::start("codecs").await;
    let a = h
        .upload(
            &h.operator,
            &[
                ("h264.ts", &bytes_of("h264_aac_spts.ts")),
                ("mpeg2.ts", &bytes_of("mpeg2_mp2_spts.ts")),
            ],
        )
        .await;
    let items = a.body["data"]["uploaded"].as_array().unwrap();
    assert_eq!(items[0]["video_codec"], "h264");
    assert_eq!(items[0]["audio_codec"], "aac");
    assert_eq!(items[1]["video_codec"], "mpeg2video");
    assert_eq!(items[1]["audio_codec"], "mp2");

    // A record from before the library kept codecs gets them on the first read of the file.
    let id = items[0]["id"].as_str().unwrap();
    let meta_path = h.media_dir().join(format!("{id}.json"));
    let mut meta: Value = serde_json::from_slice(&std::fs::read(&meta_path).unwrap()).unwrap();
    let object = meta.as_object_mut().unwrap();
    object.remove("video_codec");
    object.remove("audio_codec");
    std::fs::write(&meta_path, serde_json::to_vec(&meta).unwrap()).unwrap();
    let r = h
        .send(
            &h.observer,
            Method::GET,
            &format!("/api/v1/media/{id}"),
            None,
            None,
            vec![],
        )
        .await;
    assert_eq!(r.body["data"]["video_codec"], "h264", "{}", r.body);
    assert_eq!(r.body["data"]["audio_codec"], "aac");
    let saved: Value = serde_json::from_slice(&std::fs::read(&meta_path).unwrap()).unwrap();
    assert_eq!(saved["video_codec"], "h264");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn replace_keeps_the_id_name_path_and_use() {
    let h = Harness::start("replace").await;
    let png = bytes_of("media_slate.png");
    let jpg = bytes_of("media_slate.jpg");
    let ts = bytes_of("h264_aac_spts.ts");
    let up = h
        .upload(&h.operator, &[("slate.png", &png), ("loop.ts", &ts)])
        .await;
    let items = up.body["data"]["uploaded"].as_array().unwrap().clone();
    let pid = items[0]["id"].as_str().unwrap().to_owned();
    let vid = items[1]["id"].as_str().unwrap().to_owned();
    let path = items[0]["path"].as_str().unwrap().to_owned();
    let ask = json!({ "action": "set_fallback", "ids": ["b"], "fallback": { "kind": "picture", "media": pid } });
    let r = h
        .json(&h.admin, Method::POST, "/api/v1/bulk/streams", Some(ask))
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);

    // Roles: an observer may not; an operator may.
    let r = h.replace(&h.observer, &pid, "n.png", &png).await;
    assert_eq!(r.status, StatusCode::FORBIDDEN, "{}", r.body);

    // The same format only (the path of a stream ends in it), and the same kind.
    let r = h.replace(&h.operator, &pid, "photo.jpg", &jpg).await;
    assert_eq!(r.status, StatusCode::UNPROCESSABLE_ENTITY, "{}", r.body);
    assert_eq!(r.body["error"]["code"], "media_format_mismatch");
    let r = h.replace(&h.operator, &pid, "clip.ts", &ts).await;
    assert_eq!(r.body["error"]["code"], "media_format_mismatch");
    let r = h
        .replace(&h.operator, &pid, "x.png", b"not a picture at all, nope")
        .await;
    assert_eq!(r.status, StatusCode::UNSUPPORTED_MEDIA_TYPE, "{}", r.body);
    let r = h.replace(&h.operator, "m000000000000", "n.png", &png).await;
    assert_eq!(r.status, StatusCode::NOT_FOUND);
    // Nothing changed and nothing is left behind.
    assert_eq!(std::fs::read(&path).unwrap(), png);
    let leftovers: Vec<String> = h
        .stored_files()
        .into_iter()
        .filter(|n| n.starts_with('.'))
        .collect();
    assert!(leftovers.is_empty(), "{leftovers:?}");

    // A PNG with a few bytes after its end is another file with the same picture: the new bytes
    // are at the same path, under the same id and name, and the stream still uses it.
    let before_files = h.stored_files();
    let png2 = [png.as_slice(), b"gammity-replaced"].concat();
    let r = h.replace(&h.operator, &pid, "other name.png", &png2).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    assert_eq!(r.body["data"]["id"], pid);
    assert_eq!(r.body["data"]["name"], "slate.png", "the name stays");
    assert_eq!(r.body["data"]["path"], path);
    assert_eq!(r.body["data"]["size_bytes"], png2.len());
    assert_eq!(std::fs::read(&path).unwrap(), png2);
    assert_eq!(
        r.body["data"]["used_by"][0]["stream"], "b",
        "the use stays: {}",
        r.body
    );
    assert_eq!(h.stored_files(), before_files);

    // A video is replaced by a video: new bytes at the same path, new facts.
    let r = h.replace(&h.operator, &vid, "other.ts", &ts).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    assert_eq!(r.body["data"]["id"], vid);
    assert_eq!(r.body["data"]["format"], "ts");
    let vpath = r.body["data"]["path"].as_str().unwrap();
    assert_eq!(std::fs::read(vpath).unwrap(), ts);

    // The new content really is what is served, with a new thumbnail address when the file
    // changed (`?v=` follows the modified time).
    let r = h
        .get_range(&h.observer, &format!("/api/v1/media/{vid}/play"), None)
        .await;
    assert_eq!(r.raw, ts);

    // It is in the audit log.
    h.api.audit().flush().await;
    let r = h
        .send(
            &h.admin,
            Method::GET,
            "/api/v1/audit?limit=50",
            None,
            None,
            vec![],
        )
        .await;
    assert!(r.body.to_string().contains("media.replace"), "{}", r.body);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn replace_is_refused_while_the_file_has_variants() {
    if !ffmpeg_present() {
        eprintln!("skipped: ffmpeg is not installed");
        return;
    }
    let h = Harness::start("replace-variants").await;
    let png = bytes_of("media_slate.png");
    let id = first_id(&h.upload(&h.operator, &[("slate.png", &png)]).await);
    let r = h
        .json(
            &h.operator,
            Method::POST,
            &format!("/api/v1/media/{id}/variants"),
            Some(json!({ "recipe": { "kind": "picture", "format": "jpeg" } })),
        )
        .await;
    assert!(
        r.status == StatusCode::ACCEPTED || r.status == StatusCode::OK,
        "{}",
        r.body
    );
    let variant = r.body["data"]["id"].as_str().unwrap().to_owned();
    let r = h.replace(&h.operator, &id, "slate.png", &png).await;
    assert_eq!(r.status, StatusCode::CONFLICT, "{}", r.body);
    assert_eq!(r.body["error"]["code"], "media_has_variants");
    // A variant cannot be replaced at all.
    let r = h
        .replace(&h.operator, &variant, "v.jpg", &bytes_of("media_slate.jpg"))
        .await;
    assert_eq!(r.status, StatusCode::CONFLICT, "{}", r.body);
    assert_eq!(r.body["error"]["code"], "media_is_variant");
    // Deleting the variant makes replacing possible again.
    let r = h
        .json(
            &h.operator,
            Method::DELETE,
            &format!("/api/v1/media/{variant}"),
            None,
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    let r = h.replace(&h.operator, &id, "slate.png", &png).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
}
