//! Runs the capability probe and prints the result as JSON: `cargo run -p gammity-transcode
//! --example probe [path-of-ffmpeg]`. The same data as `GET /api/v1/transcoding/capabilities`.

#![allow(clippy::unwrap_used)]

fn main() {
    let ffmpeg = std::env::args().nth(1);
    let caps =
        gammity_transcode::probe(&gammity_transcode::ProbeOptions::detect(ffmpeg.as_deref()));
    println!("{}", serde_json::to_string_pretty(&caps).unwrap());
}
