//! A running gammity for the tests of phase 5.3: store, engine with its on-demand loop,
//! API with the policy decider, the monitoring exporters and a TCP listener.

#![allow(dead_code, clippy::unwrap_used, clippy::expect_used)]

#[path = "../test_auth/mod.rs"]
pub mod test_auth;

use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use axum::body::Body;
use axum::extract::ConnectInfo;
use axum::http::{HeaderMap, Method, Request, StatusCode};
use gammity::engine::Engine;
use gammity_api::monitoring::MonitoringManager;
use gammity_api::{ApiState, ControlCommand, LogBuffer, PlayState, Roles, router_with_api};
use gammity_config::{ConfigEvent, ConfigStore};
use gammity_core::TaskTracker;
use http_body_util::BodyExt;
use serde_json::Value;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio_util::sync::CancellationToken;
use tower::ServiceExt;

pub fn fixture(name: &str) -> String {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../../tests/fixtures")
        .join(name)
        .display()
        .to_string()
}

pub struct Server {
    pub dir: PathBuf,
    pub path: PathBuf,
    pub store: ConfigStore,
    pub api: ApiState,
    pub play: PlayState,
    pub app: axum::Router,
    pub addr: SocketAddr,
    pub cancel: CancellationToken,
    /// Lock-free view on the running streams of the engine.
    pub view: gammity_core::SupervisorView,
    /// The source registry of the engine (shared sources and their counters).
    pub sources: gammity_core::SourceRegistry,
    /// Per-stream runtime records (analyzers) of the engine.
    pub runtime: gammity_core::RuntimeRegistry,
    /// The live client sessions of the play outputs.
    pub sessions: gammity_core::SessionRegistry,
    /// The config came without users and tokens: the harness adds the test token to it and
    /// sends it with every request (there is no anonymous access).
    pub auto_auth: bool,
    /// Keep the directory when dropped ([`Server::restart`]).
    keep_files: bool,
    _watcher: gammity_config::ConfigWatcher,
}

pub struct Reply {
    pub status: StatusCode,
    pub headers: HeaderMap,
    pub text: String,
}

impl Reply {
    pub fn json(&self) -> Value {
        serde_json::from_str(&self.text).unwrap_or(Value::Null)
    }
}

impl Server {
    /// Starts gammity with `text` as its config file.
    pub async fn start(tag: &str, text: &str) -> Self {
        Self::start_inner(tag, text, false, false).await
    }

    /// Stops this server and starts a new one on the same directory (config file and data
    /// directory as they are now), like a restart of `gammity run`.
    pub async fn restart(mut self, tag: &str) -> Self {
        self.keep_files = true;
        let auth = self.api.auth().clone();
        tokio::task::spawn_blocking(move || auth.flush_remembered())
            .await
            .expect("flush");
        let auto_auth = self.auto_auth;
        drop(self);
        tokio::time::sleep(Duration::from_millis(200)).await;
        let mut server = Self::start_inner(tag, "", false, true).await;
        server.auto_auth = auto_auth;
        server
    }

    /// Like [`Server::start`], with the EPG running (sources of the config are loaded, the API
    /// and the play routes read the guide) and the DVR routes on the play router, as the real
    /// binary wires them.
    pub async fn start_with_guide(tag: &str, text: &str) -> Self {
        Self::start_inner(tag, text, true, false).await
    }

    async fn start_inner(tag: &str, text: &str, guide: bool, reuse: bool) -> Self {
        let dir = std::env::temp_dir().join(format!("gammity-p53-{tag}-{}", std::process::id()));
        let path = dir.join("gammity.json");
        let auto_auth = !reuse && test_auth::needs_token(text);
        if !reuse {
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).expect("dir");
            let text = if auto_auth {
                test_auth::with_token(text)
            } else {
                text.to_owned()
            };
            std::fs::write(&path, &text).expect("write config");
        }
        let store = ConfigStore::open(&path).expect("open config");
        let tracker = TaskTracker::new();
        let mut engine = Engine::new(store.boot_settings(), tracker.clone());
        engine.set_config_path(&path);
        let mut events = store.subscribe();
        let cancel = CancellationToken::new();
        let (api, mut commands) = ApiState::new(
            engine.runtime().clone(),
            store.clone(),
            LogBuffer::new(100),
            cancel.child_token(),
        );
        engine.resolve_gate().set(api.input_resolver());
        engine
            .output_resolve_gate()
            .set(api.output_resolver() as Arc<dyn gammity_core::OutputResolver>);
        // The output list shows the state of the HTTP pushes, as in `gammity run`.
        api.hub().set_pushes(engine.play().pushes().clone());
        let mut api = api
            .with_cas(engine.cas().clone())
            .with_rtmp(engine.rtmp().clone())
            .with_sources(engine.sources().clone())
            .with_dvr(engine.dvr().clone())
            .with_transcoders(engine.transcoders().clone());
        let epg = guide
            .then(|| gammity::epg::start(&tracker, &cancel, engine.sources(), engine.runtime()));
        if let Some(epg) = &epg {
            epg.set_hooks(gammity_api::hooks::epg::provider(&api));
            api = api.with_epg(epg.clone());
        }
        let play_sessions = engine.play().sessions().clone();
        play_sessions.access().set(Arc::new(
            gammity_api::PolicyDecider::new(store.clone()).with_sessions(&play_sessions),
        ));
        api.start();
        let mut play =
            PlayState::new(engine.play().clone(), engine.view()).with_auth(api.auth().clone());
        if let Some(epg) = &epg {
            play = play
                .with_dvr(engine.dvr().clone(), store.clone())
                .with_epg_store(epg.store().clone());
            gammity::epg::apply(epg, &store.config());
        }
        play.set_trusted_proxies(store.config().http.trusted_proxies.clone());
        let mut monitoring = MonitoringManager::new(api.clone(), cancel.child_token());
        engine.apply(store.config()).await;
        let view = engine.view();
        let sources = engine.sources().clone();
        let runtime = engine.runtime().clone();
        monitoring.apply(&store.config().monitoring.exporters);
        let app = router_with_api(Roles::ALL, Some(play.clone()), Some(api.clone()));
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let addr = listener.local_addr().expect("addr");
        tokio::spawn(gammity_api::serve_router(
            listener,
            cancel.clone(),
            app.clone(),
        ));
        let loop_store = store.clone();
        let loop_api = api.clone();
        let loop_cancel = cancel.clone();
        let mut wakes = engine.take_wake_receiver().expect("wake receiver");
        tokio::spawn(async move {
            let mut idle_tick = tokio::time::interval(Duration::from_millis(100));
            loop {
                tokio::select! {
                    () = loop_cancel.cancelled() => break,
                    Some(wake) = wakes.recv() => engine.wake(&wake),
                    _ = idle_tick.tick() => engine.on_demand_tick().await,
                    event = events.recv() => {
                        if matches!(event, Ok(ConfigEvent::Changed { .. }) | Err(_)) {
                            // Like `gammity run`: sessions of changed users end first.
                            loop_api.auth().prune();
                            if let Some(epg) = &epg {
                                gammity::epg::apply(epg, &loop_store.config());
                            }
                            engine.apply(loop_store.config()).await;
                            monitoring.apply(&loop_store.config().monitoring.exporters);
                        }
                    }
                    Some(ControlCommand::RestartStream { id, reply }) = commands.recv() => {
                        let _ = reply.send(engine.restart_stream(&id).await);
                    }
                }
            }
            monitoring.shutdown();
            engine.shutdown().await;
        });
        let watcher = store.watch().expect("watch");
        Self {
            dir,
            path,
            store,
            api,
            play,
            app,
            addr,
            cancel,
            view,
            sources,
            runtime,
            sessions: play_sessions,
            auto_auth,
            keep_files: false,
            _watcher: watcher,
        }
    }

    /// One request through the router, as if from `peer`; the body is read when the
    /// response is not a stream (`read_body`).
    pub async fn call(
        &self,
        method: Method,
        uri: &str,
        peer: &str,
        headers: &[(&str, &str)],
    ) -> Reply {
        self.call_to(&self.app, method, uri, peer, headers).await
    }

    pub async fn call_to(
        &self,
        app: &axum::Router,
        method: Method,
        uri: &str,
        peer: &str,
        headers: &[(&str, &str)],
    ) -> Reply {
        let mut builder = Request::builder().method(method).uri(uri);
        for (name, value) in headers {
            builder = builder.header(*name, *value);
        }
        if self.auto_auth && test_auth::wants_token(uri, headers) {
            builder = builder.header("authorization", test_auth::BEARER);
        }
        let mut request = builder.body(Body::empty()).unwrap();
        let peer: SocketAddr = format!("{peer}:50000").parse().unwrap();
        request.extensions_mut().insert(ConnectInfo(peer));
        let response = app.clone().oneshot(request).await.unwrap();
        let status = response.status();
        let headers = response.headers().clone();
        let bytes = response.into_body().collect().await.unwrap().to_bytes();
        Reply {
            status,
            headers,
            text: String::from_utf8_lossy(&bytes).into_owned(),
        }
    }

    /// One request with a JSON body (and optionally `If-Match`) as the loopback client.
    pub async fn call_json(
        &self,
        method: Method,
        uri: &str,
        if_match: Option<&str>,
        body: &Value,
    ) -> Reply {
        let mut builder = Request::builder()
            .method(method)
            .uri(uri)
            .header("content-type", "application/json");
        if self.auto_auth {
            builder = builder.header("authorization", test_auth::BEARER);
        }
        if let Some(rev) = if_match {
            builder = builder.header("if-match", rev);
        }
        let mut request = builder.body(Body::from(body.to_string())).unwrap();
        let peer: SocketAddr = "127.0.0.1:50000".parse().unwrap();
        request.extensions_mut().insert(ConnectInfo(peer));
        let response = self.app.clone().oneshot(request).await.unwrap();
        let status = response.status();
        let headers = response.headers().clone();
        let bytes = response.into_body().collect().await.unwrap().to_bytes();
        Reply {
            status,
            headers,
            text: String::from_utf8_lossy(&bytes).into_owned(),
        }
    }

    /// One request with a raw body as the loopback client.
    pub async fn call_bytes(&self, method: Method, uri: &str, body: Vec<u8>) -> Reply {
        let mut builder = Request::builder()
            .method(method)
            .uri(uri)
            .header("content-type", "application/octet-stream");
        if self.auto_auth {
            builder = builder.header("authorization", test_auth::BEARER);
        }
        let mut request = builder.body(Body::from(body)).unwrap();
        let peer: SocketAddr = "127.0.0.1:50000".parse().unwrap();
        request.extensions_mut().insert(ConnectInfo(peer));
        let response = self.app.clone().oneshot(request).await.unwrap();
        let status = response.status();
        let headers = response.headers().clone();
        let bytes = response.into_body().collect().await.unwrap().to_bytes();
        Reply {
            status,
            headers,
            text: String::from_utf8_lossy(&bytes).into_owned(),
        }
    }

    /// The short revision of the running config.
    pub fn revision(&self) -> String {
        self.store.revision().short().to_owned()
    }

    /// `POST /api/v1/auth/login` as `peer`.
    pub async fn login(&self, peer: &str, user: &str, password: &str) -> Reply {
        let body = serde_json::json!({ "user": user, "password": password }).to_string();
        let mut request = Request::builder()
            .method(Method::POST)
            .uri("/api/v1/auth/login")
            .header("content-type", "application/json")
            .body(Body::from(body))
            .unwrap();
        let peer: SocketAddr = format!("{peer}:50000").parse().unwrap();
        request.extensions_mut().insert(ConnectInfo(peer));
        let response = self.app.clone().oneshot(request).await.unwrap();
        let status = response.status();
        let headers = response.headers().clone();
        let bytes = response.into_body().collect().await.unwrap().to_bytes();
        Reply {
            status,
            headers,
            text: String::from_utf8_lossy(&bytes).into_owned(),
        }
    }

    pub async fn get(&self, uri: &str) -> Reply {
        self.call(Method::GET, uri, "127.0.0.1", &[]).await
    }

    /// The row of a stream as `GET /api/v1/streams` shows it.
    pub async fn row(&self, id: &str) -> Value {
        let r = self.get("/api/v1/streams").await;
        r.json()["data"]
            .as_array()
            .and_then(|rows| rows.iter().find(|r| r["id"] == id).cloned())
            .unwrap_or(Value::Null)
    }

    pub async fn wait_until(&self, what: &str, mut f: impl AsyncFnMut(&Self) -> bool) {
        let deadline = Instant::now() + Duration::from_secs(20);
        while Instant::now() < deadline {
            if f(self).await {
                return;
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
        panic!("timed out waiting for: {what}");
    }

    /// Opens `path` over TCP and returns the connection after the response head and at least
    /// `want` body bytes arrived (None: just the head). Dropping it closes the session.
    pub async fn open_stream(&self, path: &str, want: usize) -> (String, TcpStream) {
        let mut tcp = TcpStream::connect(self.addr).await.unwrap();
        tcp.write_all(
            format!("GET {path} HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n")
                .as_bytes(),
        )
        .await
        .unwrap();
        let mut buf = Vec::new();
        let deadline = Instant::now() + Duration::from_secs(20);
        loop {
            let mut chunk = [0u8; 8192];
            let n = tokio::time::timeout(Duration::from_secs(20), tcp.read(&mut chunk))
                .await
                .expect("response in time")
                .unwrap();
            assert!(
                n > 0,
                "connection closed early: {}",
                String::from_utf8_lossy(&buf)
            );
            buf.extend_from_slice(&chunk[..n]);
            if let Some(i) = buf.windows(4).position(|w| w == b"\r\n\r\n")
                && buf.len() >= i + 4 + want
            {
                break;
            }
            assert!(Instant::now() < deadline, "no body in time");
        }
        (String::from_utf8_lossy(&buf).into_owned(), tcp)
    }

    pub fn write_config(&self, text: &str) {
        let text = if self.auto_auth {
            test_auth::with_token(text)
        } else {
            text.to_owned()
        };
        std::fs::write(&self.path, text).expect("write config");
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        self.cancel.cancel();
        if !self.keep_files {
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }
}
