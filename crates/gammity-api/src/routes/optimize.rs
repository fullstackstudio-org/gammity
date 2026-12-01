//! The Optimize page: `GET /system/optimize` checks whether this host is set up well for gammity
//! and `POST /system/optimize/refresh` reads it again (and probes ffmpeg and the GPUs again).
//!
//! Every dashboard role may read the report. It names paths and driver versions but no secrets,
//! and nothing in it changes a setting: the fixes are commands for the operator to run. The
//! refresh is an operator action because it starts the capability probe. The checks live in
//! [`crate::optimize`]; this file collects what only the server knows (the config paths, the
//! probe, the GPU table) and runs them on a blocking thread.

use std::path::{Path, PathBuf};

use axum::extract::State;
use axum::response::Response;
use gammity_config::model::Config;
use gammity_transcode::ProbeOptions;

use crate::ApiState;
use crate::optimize::{self, Context, ServerFacts};
use crate::router::{fail, ok};

/// The directory of the DVR archives, like the engine resolves it.
fn dvr_dir(config: &Config, config_path: &Path) -> PathBuf {
    match &config.settings.dvr.dir {
        Some(dir) if Path::new(dir).is_absolute() => PathBuf::from(dir),
        Some(dir) => config_path
            .parent()
            .map_or_else(|| PathBuf::from("."), Path::to_path_buf)
            .join(dir),
        None => gammity_config::data_dir(config, config_path).join("dvr"),
    }
}

/// What the report needs from the running server.
async fn server_facts(api: &ApiState, reprobe: bool) -> ServerFacts {
    let config = api.config().config();
    let path = api.config().path();
    let opts = ProbeOptions::detect(config.settings.ffmpeg_path.as_deref());
    let caps = if reprobe {
        api.transcode_probe().refresh(opts).await
    } else {
        api.transcode_probe().get(opts).await
    };
    let gpus = match api.hub().transcoders() {
        Some(m) => {
            m.gpus().sync(&caps);
            m.gpus().snapshot()
        }
        None => Vec::new(),
    };
    ServerFacts {
        data_dir: Some(gammity_config::data_dir(&config, path)),
        dvr_dir: Some(dvr_dir(&config, path)),
        capabilities: Some((*caps).clone()),
        gpus,
    }
}

async fn report(api: &ApiState, force: bool) -> Response {
    if !force && let Some(cached) = api.optimize().fresh() {
        return ok(api, &cached);
    }
    let facts = server_facts(api, force).await;
    let wanted = api.config().config().settings.net.clone();
    let previous = api.optimize().previous_udp(now_ms());
    let run = tokio::task::spawn_blocking(move || {
        let ctx = Context::real(&wanted, facts, previous);
        optimize::run(&ctx)
    })
    .await;
    match run {
        Ok((report, counters)) => {
            api.optimize().store(&report, counters);
            ok(api, &report)
        }
        Err(e) => fail(
            axum::http::StatusCode::INTERNAL_SERVER_ERROR,
            "optimize_failed",
            &format!("the host checks could not run: {e}"),
            &[],
        ),
    }
}

fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
}

/// `GET /system/optimize`: the checks, cached for a few seconds.
pub(crate) async fn get(State(api): State<ApiState>) -> Response {
    report(&api, false).await
}

/// `POST /system/optimize/refresh`: reads the host again, ffmpeg and the GPUs included.
pub(crate) async fn refresh(State(api): State<ApiState>) -> Response {
    api.optimize().invalidate();
    report(&api, true).await
}
