//! Variants of media library files (`POST /api/v1/media/{id}/variants`): recipe checks, the
//! answer without ffmpeg, dedupe, a flat tree, delete rules (a variant alone, an original with
//! all its variants, 409 while one is in use), and, with a real ffmpeg, a JPEG resize and an
//! H.264 + AAC transport stream made from generated sources.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::time::Duration;

use argon2::password_hash::PasswordHasher;
use argon2::{Algorithm, Argon2, Params, Version};
use axum::body::Body;
use axum::extract::ConnectInfo;
use axum::http::{Method, Request, StatusCode, header};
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

fn real_ffmpeg() -> Option<PathBuf> {
    gammity_core::ffmpeg::detect_ffmpeg(None)
}

struct Reply {
    status: StatusCode,
    body: Value,
}

struct Harness {
    dir: PathBuf,
    store: ConfigStore,
    app: axum::Router,
    cancel: CancellationToken,
    operator: String,
    admin: String,
    observer: String,
}

impl Harness {
    /// `ffmpeg`: `settings.ffmpeg_path` (`None`: found in `PATH`).
    async fn start(tag: &str, ffmpeg: Option<&str>) -> Self {
        let dir =
            std::env::temp_dir().join(format!("gammity-variants-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("gammity.json");
        let (admin, admin_hash) = gammity_api::auth::new_api_token().unwrap();
        let (operator, operator_hash) = gammity_api::auth::new_api_token().unwrap();
        let (observer, observer_hash) = gammity_api::auth::new_api_token().unwrap();
        let input = json!([{ "type": "file", "id": "f", "path": fixture("h264_aac_spts.ts") }]);
        let mut settings = json!({ "media": { "max_video_mb": 20 } });
        if let Some(f) = ffmpeg {
            settings["ffmpeg_path"] = json!(f);
        }
        let config = json!({
            "version": 1,
            "settings": settings,
            "users": [{ "name": "ann", "role": "admin", "password_hash": hash("pw-for-tests-1") }],
            "api_tokens": [
                { "name": "t-admin", "role": "admin", "token_hash": admin_hash },
                { "name": "t-operator", "role": "operator", "token_hash": operator_hash },
                { "name": "t-observer", "role": "observer", "token_hash": observer_hash },
            ],
            "streams": [
                { "id": "a", "enabled": false, "inputs": input, "outputs": [{ "type": "http_ts", "id": "http" }] },
            ]
        });
        std::fs::write(&path, serde_json::to_string_pretty(&config).unwrap()).unwrap();
        let store = ConfigStore::open_with(&path, false).expect("open config");
        let mut engine = Engine::new(store.boot_settings(), TaskTracker::new());
        engine.apply(store.config()).await;
        let cancel = CancellationToken::new();
        let (api, _commands): (ApiState, _) = ApiState::new(
            engine.runtime().clone(),
            store.clone(),
            LogBuffer::new(100),
            cancel.child_token(),
        );
        api.audit().start(&cancel);
        let app = router_with_api(Roles::ALL, None, Some(api));
        let keep = cancel.clone();
        tokio::spawn(async move {
            keep.cancelled().await;
            engine.shutdown().await;
        });
        Self {
            dir,
            store,
            app,
            cancel,
            operator,
            admin,
            observer,
        }
    }

    async fn send(
        &self,
        token: &str,
        method: Method,
        uri: &str,
        content_type: &str,
        body: Vec<u8>,
    ) -> Reply {
        let rev = self.store.revision().short().to_owned();
        let mut request = Request::builder()
            .method(method)
            .uri(uri)
            .header("authorization", format!("Bearer {token}"))
            .header(header::CONTENT_TYPE, content_type)
            .header("if-match", rev)
            .body(Body::from(body))
            .unwrap();
        let peer: SocketAddr = "192.0.2.10:50000".parse().unwrap();
        request.extensions_mut().insert(ConnectInfo(peer));
        let response = self.app.clone().oneshot(request).await.unwrap();
        let status = response.status();
        let raw = response.into_body().collect().await.unwrap().to_bytes();
        Reply {
            status,
            body: serde_json::from_slice(&raw).unwrap_or(Value::Null),
        }
    }

    async fn json(&self, token: &str, method: Method, uri: &str, body: Option<Value>) -> Reply {
        self.send(
            token,
            method,
            uri,
            "application/json",
            body.map(|b| b.to_string().into_bytes()).unwrap_or_default(),
        )
        .await
    }

    async fn upload(&self, name: &str, data: &[u8]) -> String {
        let boundary = "----gammity-variant-boundary";
        let mut body = format!(
            "--{boundary}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"{name}\"\r\nContent-Type: application/octet-stream\r\n\r\n"
        )
        .into_bytes();
        body.extend_from_slice(data);
        body.extend_from_slice(format!("\r\n--{boundary}--\r\n").as_bytes());
        let r = self
            .send(
                &self.operator,
                Method::POST,
                "/api/v1/media",
                &format!("multipart/form-data; boundary={boundary}"),
                body,
            )
            .await;
        assert_eq!(r.status, StatusCode::OK, "{}", r.body);
        r.body["data"]["uploaded"][0]["id"]
            .as_str()
            .unwrap()
            .to_owned()
    }

    async fn variant(&self, id: &str, body: Value) -> Reply {
        self.json(
            &self.operator,
            Method::POST,
            &format!("/api/v1/media/{id}/variants"),
            Some(body),
        )
        .await
    }

    async fn item(&self, id: &str) -> Value {
        let r = self
            .json(
                &self.observer,
                Method::GET,
                &format!("/api/v1/media/{id}"),
                None,
            )
            .await;
        assert_eq!(r.status, StatusCode::OK, "{}", r.body);
        r.body["data"].clone()
    }

    /// Polls the item until it is no longer `processing`.
    async fn settled(&self, id: &str) -> Value {
        for _ in 0..600 {
            let item = self.item(id).await;
            if item["status"] != "processing" {
                return item;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        panic!("variant {id} is still processing");
    }

    fn media_dir(&self) -> PathBuf {
        self.dir.join("data").join("media")
    }

    fn stored_files(&self) -> Vec<String> {
        let mut names: Vec<String> = std::fs::read_dir(self.media_dir())
            .map(|d| {
                d.filter_map(Result::ok)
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

/// A stand-in for ffmpeg: it answers thumbnail requests with a JPEG and otherwise takes a long
/// time, so a variant stays `processing` for as long as a test needs. Probes (`-hide_banner`)
/// see a small video.
fn slow_ffmpeg(dir: &Path) -> PathBuf {
    use std::os::unix::fs::PermissionsExt;
    std::fs::create_dir_all(dir).unwrap();
    let script = dir.join("slow-ffmpeg");
    let jpeg = fixture("media_slate.jpg");
    std::fs::write(
        &script,
        format!(
            "#!/bin/sh\ncase \"$*\" in\n*image2pipe*) cat '{}'; exit 0;;\n-hide_banner*) echo '  Duration: 00:00:02.00, start: 0.0' >&2; echo '  Stream #0:0: Video: h264, yuv420p, 160x120' >&2; exit 1;;\nesac\nsleep 30\nexit 1\n",
            jpeg.display()
        ),
    )
    .unwrap();
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
    script
}

fn scripts_dir(tag: &str) -> PathBuf {
    std::env::temp_dir().join(format!("gammity-variants-bin-{tag}-{}", std::process::id()))
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn without_ffmpeg_a_variant_is_refused() {
    let h = Harness::start("noffmpeg", Some("/nonexistent/ffmpeg")).await;
    let id = h
        .upload(
            "slate.png",
            &std::fs::read(fixture("media_slate.png")).unwrap(),
        )
        .await;
    let r = h
        .variant(
            &id,
            json!({ "recipe": { "kind": "picture", "format": "jpeg" } }),
        )
        .await;
    assert_eq!(r.status, StatusCode::UNPROCESSABLE_ENTITY, "{}", r.body);
    assert_eq!(r.body["error"]["code"], "ffmpeg_missing");
    // The recipe is checked first: a bad one is 400 even without ffmpeg.
    let r = h
        .variant(
            &id,
            json!({ "kind": "picture", "format": "png", "quality": 50 }),
        )
        .await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST, "{}", r.body);
    assert_eq!(r.body["error"]["code"], "recipe_invalid");
    // An original lists no variants, and old fields stay as they were.
    let item = h.item(&id).await;
    assert_eq!(item["status"], "ready");
    assert_eq!(item["variants"], json!([]));
    assert_eq!(item["used_by_variants"], 0);
    assert_eq!(item["variant_items"], json!([]));
    assert!(item.get("parent").is_none());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn recipes_are_checked_dedupe_and_the_tree_stays_flat() {
    let bin = scripts_dir("dedupe");
    let ffmpeg = slow_ffmpeg(&bin);
    let h = Harness::start("dedupe", Some(ffmpeg.to_str().unwrap())).await;
    let png = h
        .upload(
            "slate.png",
            &std::fs::read(fixture("media_slate.png")).unwrap(),
        )
        .await;
    let ts = h
        .upload(
            "loop.ts",
            &std::fs::read(fixture("h264_aac_spts.ts")).unwrap(),
        )
        .await;

    for (id, bad) in [
        (
            &png,
            json!({ "recipe": { "kind": "video", "video": "h264" } }),
        ),
        (
            &ts,
            json!({ "recipe": { "kind": "picture", "format": "png" } }),
        ),
        (
            &ts,
            json!({ "recipe": { "kind": "video", "video": "copy", "height": 720 } }),
        ),
        (
            &ts,
            json!({ "recipe": { "kind": "video", "video": "h264", "height": 721 } }),
        ),
        (
            &png,
            json!({ "recipe": { "kind": "picture", "format": "jpeg", "width": 8 } }),
        ),
        (
            &png,
            json!({ "recipe": { "kind": "picture", "format": "bmp" } }),
        ),
        (
            &png,
            json!({ "recipe": { "kind": "picture", "format": "png" }, "extra": 1 }),
        ),
        (&png, json!("text")),
    ] {
        let r = h.variant(id, bad.clone()).await;
        assert_eq!(r.status, StatusCode::BAD_REQUEST, "{bad}: {}", r.body);
        assert_eq!(r.body["error"]["code"], "recipe_invalid");
    }
    let r = h
        .variant(
            "m000000000000",
            json!({ "kind": "picture", "format": "png" }),
        )
        .await;
    assert_eq!(r.status, StatusCode::NOT_FOUND);

    // Observers cannot make variants.
    let r = h
        .json(
            &h.observer,
            Method::POST,
            &format!("/api/v1/media/{png}/variants"),
            Some(json!({ "recipe": { "kind": "picture", "format": "jpeg" } })),
        )
        .await;
    assert_eq!(r.status, StatusCode::FORBIDDEN);

    let recipe = json!({ "kind": "picture", "format": "jpeg", "width": 32 });
    let r = h.variant(&png, json!({ "recipe": recipe })).await;
    assert_eq!(r.status, StatusCode::ACCEPTED, "{}", r.body);
    let v1 = r.body["data"].clone();
    let v1_id = v1["id"].as_str().unwrap().to_owned();
    assert_eq!(v1["status"], "processing");
    assert_eq!(v1["parent"], json!(png));
    assert_eq!(v1["source"], json!(png));
    assert_eq!(v1["kind"], "picture");
    assert_eq!(v1["format"], "jpeg");
    assert_eq!(v1["name"], "slate.png (32 wide JPEG)");
    assert_eq!(
        v1["recipe"],
        json!({ "kind": "picture", "format": "jpeg", "width": 32, "fit": "contain" })
    );
    assert!(v1["path"].as_str().unwrap().ends_with(".jpg"));

    // The same recipe again (flat form, `fit` that does not count): the existing one, 200.
    let r = h
        .variant(
            &png,
            json!({ "kind": "picture", "format": "jpeg", "width": 32, "fit": "cover", "name": "x" }),
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    assert_eq!(r.body["data"]["id"], json!(v1_id));

    // A variant of a variant needs a ready source.
    let r = h
        .variant(
            &v1_id,
            json!({ "recipe": { "kind": "picture", "format": "png" } }),
        )
        .await;
    assert_eq!(r.status, StatusCode::CONFLICT, "{}", r.body);
    assert_eq!(r.body["error"]["code"], "media_not_ready");

    let r = h
        .variant(
            &png,
            json!({ "recipe": { "kind": "picture", "format": "png", "height": 18 }, "name": "Small" }),
        )
        .await;
    assert_eq!(r.status, StatusCode::ACCEPTED, "{}", r.body);
    let v2_id = r.body["data"]["id"].as_str().unwrap().to_owned();
    assert_eq!(r.body["data"]["name"], "Small");

    // The original lists both; `?originals=true` leaves the variants out.
    let item = h.item(&png).await;
    let ids: Vec<&str> = item["variants"]
        .as_array()
        .unwrap()
        .iter()
        .map(|v| v.as_str().unwrap())
        .collect();
    assert_eq!(ids.len(), 2);
    assert!(ids.contains(&v1_id.as_str()) && ids.contains(&v2_id.as_str()));
    assert_eq!(item["variant_items"].as_array().unwrap().len(), 2);
    let r = h
        .json(&h.observer, Method::GET, "/api/v1/media", None)
        .await;
    assert_eq!(r.body["data"]["items"].as_array().unwrap().len(), 4);
    let r = h
        .json(
            &h.observer,
            Method::GET,
            "/api/v1/media?originals=true",
            None,
        )
        .await;
    assert_eq!(r.body["data"]["items"].as_array().unwrap().len(), 2);

    // A variant that is being made has no file: download and use are not possible yet.
    let r = h
        .json(
            &h.observer,
            Method::GET,
            &format!("/api/v1/media/{v1_id}/file"),
            None,
        )
        .await;
    assert_eq!(r.status, StatusCode::NOT_FOUND);
    let ask = json!({ "action": "set_fallback", "ids": ["a"], "fallback": { "kind": "picture", "media": v1_id } });
    let r = h
        .json(&h.admin, Method::POST, "/api/v1/bulk/streams", Some(ask))
        .await;
    assert_eq!(r.status, StatusCode::CONFLICT, "{}", r.body);

    // Deleting a variant stops its job; the original and the other variant stay.
    let r = h
        .json(
            &h.operator,
            Method::DELETE,
            &format!("/api/v1/media/{v1_id}"),
            None,
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    assert_eq!(h.item(&png).await["variants"], json!([v2_id]));

    // Deleting the original takes its variants along.
    let r = h
        .json(
            &h.operator,
            Method::DELETE,
            &format!("/api/v1/media/{png}"),
            None,
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    assert_eq!(r.body["data"]["variants"], json!([v2_id]));
    let r = h
        .json(
            &h.observer,
            Method::GET,
            &format!("/api/v1/media/{v2_id}"),
            None,
        )
        .await;
    assert_eq!(r.status, StatusCode::NOT_FOUND);
    // Only the video and its files are left; no temporary files.
    tokio::time::sleep(Duration::from_millis(300)).await;
    let left = h.stored_files();
    assert!(left.iter().all(|n| n.starts_with(&ts)), "{left:?}");
    let _ = std::fs::remove_dir_all(&bin);
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_original_in_use_cannot_go_and_an_interrupted_variant_fails() {
    let bin = scripts_dir("inuse");
    let ffmpeg = slow_ffmpeg(&bin);
    let h = Harness::start("inuse", Some(ffmpeg.to_str().unwrap())).await;
    let png = h
        .upload(
            "slate.png",
            &std::fs::read(fixture("media_slate.png")).unwrap(),
        )
        .await;
    let r = h
        .variant(
            &png,
            json!({ "recipe": { "kind": "picture", "format": "jpeg" } }),
        )
        .await;
    assert_eq!(r.status, StatusCode::ACCEPTED, "{}", r.body);
    let v = r.body["data"]["id"].as_str().unwrap().to_owned();

    let ask = json!({ "action": "set_fallback", "ids": ["a"], "fallback": { "kind": "picture", "media": png } });
    let r = h
        .json(&h.admin, Method::POST, "/api/v1/bulk/streams", Some(ask))
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    let r = h
        .json(
            &h.operator,
            Method::DELETE,
            &format!("/api/v1/media/{png}"),
            None,
        )
        .await;
    assert_eq!(r.status, StatusCode::CONFLICT, "{}", r.body);
    assert_eq!(r.body["error"]["code"], "media_in_use");
    // The variant itself is not in use: it can go.
    let r = h
        .json(
            &h.operator,
            Method::DELETE,
            &format!("/api/v1/media/{v}"),
            None,
        )
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);

    // A record left `processing` by a process that stopped reads as failed / interrupted, and
    // posting the same recipe again starts it anew (202, same id).
    let r = h
        .variant(
            &png,
            json!({ "recipe": { "kind": "picture", "format": "png" } }),
        )
        .await;
    let w = r.body["data"]["id"].as_str().unwrap().to_owned();
    let meta_path = h.media_dir().join(format!("{w}.json"));
    let record: Value = serde_json::from_slice(&std::fs::read(&meta_path).unwrap()).unwrap();
    // A second id with the same record, as if written by an earlier run.
    let stale = "m0000000000aa";
    let mut copy = record.clone();
    copy["id"] = json!(stale);
    copy["recipe"] = json!({ "kind": "picture", "format": "jpeg", "quality": 50 });
    std::fs::write(
        h.media_dir().join(format!("{stale}.json")),
        serde_json::to_vec(&copy).unwrap(),
    )
    .unwrap();
    let item = h.item(stale).await;
    assert_eq!(item["status"], "failed");
    assert_eq!(item["error"], "interrupted");
    let r = h
        .variant(
            &png,
            json!({ "recipe": { "kind": "picture", "format": "jpeg", "quality": 50 } }),
        )
        .await;
    assert_eq!(r.status, StatusCode::ACCEPTED, "{}", r.body);
    assert_eq!(r.body["data"]["id"], stale);
    assert_eq!(r.body["data"]["status"], "processing");
    assert!(r.body["data"].get("error").is_none());
    let _ = std::fs::remove_dir_all(&bin);
}

fn generate(ffmpeg: &Path, args: &[&str]) {
    let status = std::process::Command::new(ffmpeg)
        .args(["-nostdin", "-v", "error", "-y"])
        .args(args)
        .status()
        .unwrap();
    assert!(status.success(), "ffmpeg {args:?}");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn ffmpeg_makes_a_jpeg_resize_and_an_h264_aac_stream() {
    let Some(ffmpeg) = real_ffmpeg() else {
        eprintln!("skipped: no ffmpeg");
        return;
    };
    let h = Harness::start("real", None).await;
    let src = h.dir.join("src");
    std::fs::create_dir_all(&src).unwrap();
    let png_path = src.join("test.png");
    let ts_path = src.join("test.ts");
    generate(
        &ffmpeg,
        &[
            "-f",
            "lavfi",
            "-i",
            "testsrc=size=320x240:rate=1",
            "-frames:v",
            "1",
            png_path.to_str().unwrap(),
        ],
    );
    generate(
        &ffmpeg,
        &[
            "-f",
            "lavfi",
            "-i",
            "testsrc=size=320x240:rate=25",
            "-f",
            "lavfi",
            "-i",
            "sine=frequency=440:sample_rate=48000",
            "-t",
            "2",
            "-c:v",
            "mpeg2video",
            "-q:v",
            "8",
            "-c:a",
            "mp2",
            "-f",
            "mpegts",
            ts_path.to_str().unwrap(),
        ],
    );
    let png = h
        .upload("test.png", &std::fs::read(&png_path).unwrap())
        .await;
    let ts = h.upload("test.ts", &std::fs::read(&ts_path).unwrap()).await;

    // A JPEG of 160x160, padded (contain).
    let r = h
        .variant(
            &png,
            json!({ "recipe": { "kind": "picture", "format": "jpeg", "width": 160, "height": 160, "quality": 85 } }),
        )
        .await;
    assert_eq!(r.status, StatusCode::ACCEPTED, "{}", r.body);
    let jpeg = h.settled(r.body["data"]["id"].as_str().unwrap()).await;
    assert_eq!(jpeg["status"], "ready", "{jpeg}");
    assert_eq!(jpeg["width"], 160);
    assert_eq!(jpeg["height"], 160);
    let data = std::fs::read(jpeg["path"].as_str().unwrap()).unwrap();
    assert!(data.starts_with(&[0xFF, 0xD8]));

    // A variant of that variant: made from the JPEG, belongs to the PNG.
    let r = h
        .variant(
            jpeg["id"].as_str().unwrap(),
            json!({ "recipe": { "kind": "picture", "format": "png", "height": 80 } }),
        )
        .await;
    assert_eq!(r.status, StatusCode::ACCEPTED, "{}", r.body);
    assert_eq!(r.body["data"]["parent"], json!(png));
    assert_eq!(r.body["data"]["source"], jpeg["id"]);
    let small = h.settled(r.body["data"]["id"].as_str().unwrap()).await;
    assert_eq!(small["status"], "ready", "{small}");
    assert_eq!(
        (small["width"].clone(), small["height"].clone()),
        (json!(80), json!(80))
    );

    // H.264 + AAC at 240p (only the height: the width keeps the aspect ratio).
    let r = h
        .variant(
            &ts,
            json!({ "recipe": { "kind": "video", "video": "h264", "height": 120, "video_bitrate_kbps": 300, "audio": "aac", "audio_bitrate_kbps": 64 } }),
        )
        .await;
    assert_eq!(r.status, StatusCode::ACCEPTED, "{}", r.body);
    let video = h.settled(r.body["data"]["id"].as_str().unwrap()).await;
    assert_eq!(video["status"], "ready", "{video}");
    assert_eq!(video["format"], "ts");
    assert_eq!(video["width"], 160);
    assert_eq!(video["height"], 120);
    assert!(video["duration_s"].as_f64().unwrap() > 1.0);
    let out = std::process::Command::new(&ffmpeg)
        .args([
            "-hide_banner",
            "-nostdin",
            "-i",
            video["path"].as_str().unwrap(),
        ])
        .output()
        .unwrap();
    let info = String::from_utf8_lossy(&out.stderr);
    assert!(info.contains("Video: h264"), "{info}");
    assert!(info.contains("Audio: aac"), "{info}");
    let r = h
        .json(
            &h.observer,
            Method::GET,
            &format!("/api/v1/media/{}/thumbnail", video["id"].as_str().unwrap()),
            None,
        )
        .await;
    assert_eq!(r.status, StatusCode::OK);

    // A ready variant in use keeps its original (and itself) from being deleted.
    let ask = json!({ "action": "set_fallback", "ids": ["a"], "fallback": { "kind": "video", "media": video["id"] } });
    let r = h
        .json(&h.admin, Method::POST, "/api/v1/bulk/streams", Some(ask))
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    assert_eq!(h.item(&ts).await["used_by_variants"], 1);
    let r = h
        .json(
            &h.operator,
            Method::DELETE,
            &format!("/api/v1/media/{ts}"),
            None,
        )
        .await;
    assert_eq!(r.status, StatusCode::CONFLICT, "{}", r.body);
    assert!(
        r.body["error"]["message"]
            .as_str()
            .unwrap()
            .contains("a variant of the file"),
        "{}",
        r.body
    );
    let r = h
        .json(
            &h.operator,
            Method::DELETE,
            &format!("/api/v1/media/{}", video["id"].as_str().unwrap()),
            None,
        )
        .await;
    assert_eq!(r.status, StatusCode::CONFLICT, "{}", r.body);
    assert!(h.stored_files().iter().all(|n| !n.starts_with('.')));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn ffmpeg_converts_between_a_picture_and_a_video() {
    let Some(ffmpeg) = real_ffmpeg() else {
        eprintln!("skipped: no ffmpeg");
        return;
    };
    let h = Harness::start("convert", None).await;
    let src = h.dir.join("src");
    std::fs::create_dir_all(&src).unwrap();
    let png_path = src.join("slate.png");
    generate(
        &ffmpeg,
        &[
            "-f",
            "lavfi",
            "-i",
            "testsrc=size=320x240:rate=1",
            "-frames:v",
            "1",
            png_path.to_str().unwrap(),
        ],
    );
    let png = h
        .upload("slate.png", &std::fs::read(&png_path).unwrap())
        .await;

    // Only a picture can become a video, and the bounds are checked.
    for bad in [
        json!({ "recipe": { "kind": "picture_to_video", "video": "h264", "duration_s": 0 } }),
        json!({ "recipe": { "kind": "picture_to_video", "video": "h264", "width": 321 } }),
        json!({ "recipe": { "kind": "video_to_picture", "format": "png" } }),
    ] {
        let r = h.variant(&png, bad.clone()).await;
        assert_eq!(r.status, StatusCode::BAD_REQUEST, "{bad}: {}", r.body);
    }

    // A 10 s H.264 loop with silent AAC, 320x240.
    let ask = json!({ "recipe": { "kind": "picture_to_video", "video": "h264", "duration_s": 10, "width": 320, "height": 240 } });
    let r = h.variant(&png, ask.clone()).await;
    assert_eq!(r.status, StatusCode::ACCEPTED, "{}", r.body);
    assert_eq!(r.body["data"]["kind"], "video");
    assert_eq!(r.body["data"]["parent"], json!(png));
    let video = h.settled(r.body["data"]["id"].as_str().unwrap()).await;
    assert_eq!(video["status"], "ready", "{video}");
    assert_eq!(video["format"], "ts");
    assert_eq!(video["kind"], "video");
    let seconds = video["duration_s"].as_f64().unwrap();
    assert!((9.0..=11.0).contains(&seconds), "{seconds}");
    let out = std::process::Command::new(&ffmpeg)
        .args([
            "-hide_banner",
            "-nostdin",
            "-i",
            video["path"].as_str().unwrap(),
        ])
        .output()
        .unwrap();
    let info = String::from_utf8_lossy(&out.stderr);
    assert!(info.contains("Video: h264"), "{info}");
    assert!(info.contains("Audio: aac"), "{info}");
    // The same recipe again is the same variant.
    let r = h.variant(&png, ask).await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    assert_eq!(r.body["data"]["id"], video["id"]);

    // A still frame of that video, as a JPEG.
    let r = h
        .variant(
            video["id"].as_str().unwrap(),
            json!({ "recipe": { "kind": "video_to_picture", "at_s": 3, "format": "jpeg", "width": 160, "height": 120 } }),
        )
        .await;
    assert_eq!(r.status, StatusCode::ACCEPTED, "{}", r.body);
    assert_eq!(r.body["data"]["kind"], "picture");
    let frame = h.settled(r.body["data"]["id"].as_str().unwrap()).await;
    assert_eq!(frame["status"], "ready", "{frame}");
    assert_eq!(
        (frame["width"].clone(), frame["height"].clone()),
        (json!(160), json!(120))
    );
    assert!(
        std::fs::read(frame["path"].as_str().unwrap())
            .unwrap()
            .starts_with(&[0xFF, 0xD8])
    );
    // A frame beyond the end of the video is refused.
    let r = h
        .variant(
            video["id"].as_str().unwrap(),
            json!({ "recipe": { "kind": "video_to_picture", "at_s": 600, "format": "png" } }),
        )
        .await;
    assert_eq!(r.status, StatusCode::BAD_REQUEST, "{}", r.body);

    // The video is usable as a video fallback; its original is then kept.
    let ask = json!({ "action": "set_fallback", "ids": ["a"], "fallback": { "kind": "video", "media": video["id"] } });
    let r = h
        .json(&h.admin, Method::POST, "/api/v1/bulk/streams", Some(ask))
        .await;
    assert_eq!(r.status, StatusCode::OK, "{}", r.body);
    assert_eq!(h.item(&png).await["used_by_variants"], 1);
}
