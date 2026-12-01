//! `GET /capture/devices` (AD-74): the V4L2 video devices and ALSA capture devices of this host,
//! for the device picker of a `capture` input.
//!
//! The listing reads sysfs and `/dev/v4l`, and asks ffmpeg for the formats of each video device
//! and for the ALSA capture devices (`-list_formats all`, `-sources alsa`): no ioctl FFI. A
//! device that a running capture input holds is listed as `in_use_by` and is not opened again.
//! Opening devices and starting ffmpeg makes it an administrator route, like the input probe.

use std::path::PathBuf;

use axum::extract::State;
use axum::response::Response;
use gammity_transcode::ProbeOptions;
use gammity_transcode::capture::discovery::{Probe, ProcessRunner, Roots, discover};
use gammity_transcode::capture::locks::DeviceLocks;

use crate::ApiState;
use crate::router::ok;

/// `GET /capture/devices`.
pub(crate) async fn devices(State(api): State<ApiState>) -> Response {
    let options = {
        let config = api.config().config();
        ProbeOptions::detect(config.settings.ffmpeg_path.as_deref())
    };
    let caps = api.transcode_probe().get(options).await;
    let ffmpeg = caps.ffmpeg.path.as_deref().map(PathBuf::from);
    let locks = api
        .hub()
        .transcoders()
        .map(|m| m.device_locks().clone())
        .unwrap_or_else(DeviceLocks::default);
    let listing = discover(&Probe {
        roots: &Roots::default(),
        ffmpeg: ffmpeg.as_deref(),
        runner: &ProcessRunner,
        locks: &locks,
        supported: cfg!(target_os = "linux"),
    })
    .await;
    ok(&api, &listing)
}
