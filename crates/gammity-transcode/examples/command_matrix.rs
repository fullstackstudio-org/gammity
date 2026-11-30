//! Writes the golden matrix of the command builder to a directory, for
//! `scripts/transcode-golden-e2e.sh`: per case `<name>.args` (one argument per line, the
//! `unix:` outputs written as `OUT <rendition id>`) and `<name>.json` (the source and what
//! ffprobe should say). Usage: `cargo run -p gammity-transcode --example command_matrix -- <dir>`.

#![allow(clippy::unwrap_used, clippy::print_stderr)]

#[path = "../tests/common/matrix.rs"]
mod matrix;

use std::fs;

use serde_json::json;

fn main() {
    let dir = std::env::args()
        .nth(1)
        .expect("usage: command_matrix <dir>");
    fs::create_dir_all(&dir).unwrap();
    for case in matrix::cases() {
        let command = matrix::build_case(&case).unwrap();
        let mut lines = Vec::new();
        for arg in &command.args {
            let output = command
                .renditions
                .iter()
                .find(|r| &r.url == arg)
                .map(|r| format!("OUT {}", r.id));
            lines.push(output.unwrap_or_else(|| arg.clone()));
        }
        fs::write(format!("{dir}/{}.args", case.name), lines.join("\n") + "\n").unwrap();
        let expect: Vec<_> = case
            .expect
            .iter()
            .map(|e| {
                json!({
                    "id": e.id, "codec": e.codec, "width": e.width, "height": e.height,
                    "sar": e.sar, "fps": e.fps, "field_order": e.field_order,
                    "pix_fmt": e.pix_fmt, "profile": e.profile, "level": e.level,
                    "gop": e.gop, "gop_max": e.gop_max, "cbr_kbps": e.cbr_kbps, "copy": e.copy,
                    "audio": e.audio.iter().map(|a| json!({
                        "codec": a.codec, "channels": a.channels, "sample_rate": a.sample_rate,
                        "language": a.language, "pid": a.pid, "lufs": a.lufs,
                    })).collect::<Vec<_>>(),
                    "others": e.others, "absent": e.absent, "video_pid": e.video_pid,
                    "service": e.service, "private_audio": e.private_audio,
                })
            })
            .collect();
        let doc = json!({ "name": case.name, "src": case.src.name(), "expect": expect });
        fs::write(
            format!("{dir}/{}.json", case.name),
            serde_json::to_string_pretty(&doc).unwrap(),
        )
        .unwrap();
    }
    eprintln!("wrote {} cases to {dir}", matrix::cases().len());
}
