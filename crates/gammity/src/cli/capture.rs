//! `gammity capture start|list|download|stop|delete`: packet captures of a running gammity,
//! through its API (`/api/v1/captures`). See docs/packet-capture.md.

use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::Duration;

use gammity::docs;
use gammity::term::{self, Level, Style};
use gammity_api::capture_client::{self, Method};
use gammity_api::dto::{
    PacketCapture, PacketCaptureFormat, PacketCaptureList, PacketCaptureSide, PacketCaptureState,
};
use serde_json::{Value, json};

/// Where the running gammity is and who asks.
#[derive(Debug, Clone)]
pub struct Api {
    /// Base URL of the API.
    pub url: String,
    /// API token.
    pub token: Option<String>,
}

impl Api {
    /// The URL from `--url`, else the first api listener of `--config`, else the default.
    pub fn resolve(
        config: Option<&Path>,
        url: Option<String>,
        token: Option<String>,
    ) -> Result<Self, String> {
        let url = match (url, config) {
            (Some(url), _) => url,
            (None, Some(path)) => super::cluster::url_of_config(path)?,
            (None, None) => gammity::http::DEFAULT_API_URL.to_owned(),
        };
        Ok(Self {
            url,
            token: token.or_else(|| std::env::var("GAMMITY_TOKEN").ok()),
        })
    }

    async fn call(
        &self,
        method: Method,
        path: &str,
        body: Option<&Value>,
    ) -> Result<Value, String> {
        capture_client::call(&self.url, self.token.as_deref(), method, path, body).await
    }
}

/// What `capture start` asks for.
#[derive(Debug, Clone)]
pub struct StartOptions {
    /// The stream.
    pub stream: String,
    /// Input or output.
    pub side: PacketCaptureSide,
    /// The id of the input or output.
    pub target: String,
    /// The file format.
    pub format: PacketCaptureFormat,
    /// Length, in seconds.
    pub seconds: Option<u32>,
    /// Size limit, in MiB.
    pub max_mb: Option<u32>,
    /// Wait until the capture is over.
    pub wait: bool,
    /// Download the result here (implies waiting).
    pub output: Option<PathBuf>,
    /// Overwrite the output file.
    pub force: bool,
}

fn runtime() -> Result<tokio::runtime::Runtime, String> {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|e| format!("cannot start the runtime: {e}"))
}

fn fail(message: &str) -> ExitCode {
    eprintln!("error: {message}");
    ExitCode::from(1)
}

fn state_word(s: PacketCaptureState) -> &'static str {
    match s {
        PacketCaptureState::Running => "running",
        PacketCaptureState::Done => "done",
        PacketCaptureState::Stopped => "stopped",
        PacketCaptureState::Failed => "failed",
    }
}

fn what(c: &PacketCapture) -> String {
    format!("{} {} {}", c.stream, c.side.as_str(), c.target)
}

fn parse(value: &Value) -> Result<PacketCapture, String> {
    serde_json::from_value(value.clone()).map_err(|e| format!("unexpected answer: {e}"))
}

/// `gammity capture start`.
pub fn start(api: &Api, options: &StartOptions) -> ExitCode {
    let rt = match runtime() {
        Ok(r) => r,
        Err(e) => return fail(&e),
    };
    if let Some(out) = &options.output
        && out.exists()
        && !options.force
    {
        return fail(&format!(
            "{} exists already (use --force to overwrite it)",
            out.display()
        ));
    }
    let mut body = json!({
        "stream": options.stream,
        "side": options.side.as_str(),
        "target": options.target,
        "format": match options.format {
            PacketCaptureFormat::Pcap => "pcap",
            PacketCaptureFormat::Ts => "ts",
        },
    });
    if let Some(s) = options.seconds {
        body["seconds"] = json!(s);
    }
    if let Some(m) = options.max_mb {
        body["max_mb"] = json!(m);
    }
    let style = Style::detect();
    rt.block_on(async {
        let started = match api
            .call(Method::POST, "/captures", Some(&body))
            .await
            .and_then(|v| parse(&v))
        {
            Ok(c) => c,
            Err(e) => return fail(&e),
        };
        let wait = options.wait || options.output.is_some();
        print!("{}", term::title(style, "gammity capture"));
        print!(
            "{}",
            term::rows(
                style,
                &[
                    ("capture", started.id.clone()),
                    ("what", what(&started)),
                    (
                        "for",
                        format!(
                            "{} s, at most {}",
                            started.seconds,
                            term::format_size(started.max_bytes)
                        )
                    ),
                ]
            )
        );
        if !wait {
            println!(
                "\n{}",
                style.dim(&format!(
                    "Recording. Later: gammity capture download {} -o {}",
                    started.id, started.file_name
                ))
            );
            return ExitCode::SUCCESS;
        }
        // Poll until it is over.
        let mut capture = started;
        while capture.state == PacketCaptureState::Running {
            tokio::time::sleep(Duration::from_millis(1000)).await;
            capture = match api
                .call(Method::GET, &format!("/captures/{}", capture.id), None)
                .await
                .and_then(|v| parse(&v))
            {
                Ok(c) => c,
                Err(e) => return fail(&e),
            };
        }
        println!();
        print!("{}", summary(style, &capture));
        if capture.state == PacketCaptureState::Failed {
            return ExitCode::from(1);
        }
        if let Some(out) = &options.output {
            match capture_client::download(&api.url, api.token.as_deref(), &capture.id, out).await {
                Ok(size) => println!(
                    "{}",
                    term::line(
                        style,
                        Level::Ok,
                        &format!("{} written ({})", out.display(), term::format_size(size))
                    )
                ),
                Err(e) => return fail(&e),
            }
        }
        println!("\n{}", docs::line(style, docs::PACKET_CAPTURE));
        ExitCode::SUCCESS
    })
}

fn summary(style: Style, c: &PacketCapture) -> String {
    let level = match c.state {
        PacketCaptureState::Failed => Level::Fail,
        PacketCaptureState::Running => Level::Info,
        _ => Level::Ok,
    };
    let mut text = term::line(
        style,
        level,
        &format!(
            "{}: {}, {} in {} records{}",
            what(c),
            state_word(c.state),
            term::format_size(c.size_bytes),
            c.records,
            if c.dropped > 0 {
                format!(", {} dropped (the disk could not keep up)", c.dropped)
            } else {
                String::new()
            }
        ),
    );
    if let Some(e) = &c.error {
        text.push_str(&term::detail(style, e));
    }
    text
}

/// `gammity capture list`.
pub fn list(api: &Api, json_out: bool) -> ExitCode {
    let rt = match runtime() {
        Ok(r) => r,
        Err(e) => return fail(&e),
    };
    rt.block_on(async {
        let value = match api.call(Method::GET, "/captures", None).await {
            Ok(v) => v,
            Err(e) => return fail(&e),
        };
        if json_out {
            println!(
                "{}",
                serde_json::to_string_pretty(&value).unwrap_or_default()
            );
            return ExitCode::SUCCESS;
        }
        let list: PacketCaptureList = match serde_json::from_value(value) {
            Ok(l) => l,
            Err(e) => return fail(&format!("unexpected answer: {e}")),
        };
        print!("{}", render(&list));
        ExitCode::SUCCESS
    })
}

/// The table of `gammity capture list`.
#[must_use]
pub fn render(list: &PacketCaptureList) -> String {
    if list.captures.is_empty() {
        return "no captures\n".to_owned();
    }
    let header = ["ID", "WHAT", "FORMAT", "STATE", "SIZE", "RECORDS"];
    let rows: Vec<[String; 6]> = list
        .captures
        .iter()
        .map(|c| {
            [
                c.id.clone(),
                what(c),
                c.format.extension().to_owned(),
                state_word(c.state).to_owned(),
                term::format_size(c.size_bytes),
                c.records.to_string(),
            ]
        })
        .collect();
    let mut widths = header.map(str::len);
    for r in &rows {
        for (w, cell) in widths.iter_mut().zip(r) {
            *w = (*w).max(cell.chars().count());
        }
    }
    let line = |cells: &[String]| {
        let mut l = String::new();
        for (i, (cell, w)) in cells.iter().zip(widths).enumerate() {
            if i + 1 == cells.len() {
                l.push_str(cell);
            } else {
                l.push_str(&format!("{cell:<w$}  "));
            }
        }
        l.trim_end().to_owned()
    };
    let mut out = format!("{}\n", line(&header.map(str::to_owned)));
    for r in &rows {
        out.push_str(&line(r));
        out.push('\n');
    }
    out.push_str(&format!(
        "\n{} of {} used, kept for {} hours\n",
        term::format_size(list.used_bytes),
        term::format_size(list.max_total_bytes),
        list.retention_hours
    ));
    out
}

/// `gammity capture download`.
pub fn download(api: &Api, id: &str, output: &Path, force: bool) -> ExitCode {
    let rt = match runtime() {
        Ok(r) => r,
        Err(e) => return fail(&e),
    };
    if output.exists() && !force {
        return fail(&format!(
            "{} exists already (use --force to overwrite it)",
            output.display()
        ));
    }
    let style = Style::detect();
    rt.block_on(async {
        match capture_client::download(&api.url, api.token.as_deref(), id, output).await {
            Ok(size) => {
                println!(
                    "{}",
                    term::line(
                        style,
                        Level::Ok,
                        &format!("{} written ({})", output.display(), term::format_size(size))
                    )
                );
                ExitCode::SUCCESS
            }
            Err(e) => fail(&e),
        }
    })
}

/// `gammity capture stop` and `delete`.
pub fn act(api: &Api, id: &str, delete: bool) -> ExitCode {
    let rt = match runtime() {
        Ok(r) => r,
        Err(e) => return fail(&e),
    };
    let style = Style::detect();
    rt.block_on(async {
        let result = if delete {
            api.call(Method::DELETE, &format!("/captures/{id}"), None)
                .await
        } else {
            api.call(Method::POST, &format!("/captures/{id}/stop"), None)
                .await
        };
        match result {
            Ok(_) => {
                println!(
                    "{}",
                    term::line(
                        style,
                        Level::Ok,
                        &format!(
                            "capture {id} {}",
                            if delete { "deleted" } else { "is stopping" }
                        )
                    )
                );
                ExitCode::SUCCESS
            }
            Err(e) => fail(&e),
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn capture(id: &str, state: PacketCaptureState) -> PacketCapture {
        serde_json::from_value(json!({
            "id": id, "stream": "news", "side": "input", "target": "udp",
            "format": "pcap", "state": match state {
                PacketCaptureState::Running => "running",
                PacketCaptureState::Done => "done",
                PacketCaptureState::Stopped => "stopped",
                PacketCaptureState::Failed => "failed",
            },
            "content": null, "file_name": format!("{id}.pcap"), "started_ms": 1, "finished_ms": null,
            "seconds": 30, "max_bytes": 1000, "size_bytes": 2_500_000, "records": 1900,
            "dropped": 0, "ended_by": null, "error": null, "by": null,
        }))
        .unwrap()
    }

    #[test]
    fn the_list_is_a_table_with_the_disk_use() {
        let list = PacketCaptureList {
            captures: vec![capture("a-1", PacketCaptureState::Done)],
            dir: "/var/lib/gammity/captures".into(),
            max_running: 3,
            max_seconds: 600,
            max_total_bytes: 4 << 30,
            used_bytes: 2_500_000,
            retention_hours: 24,
        };
        let text = render(&list);
        assert!(text.starts_with("ID   WHAT"), "{text}");
        assert!(text.contains("news input udp"), "{text}");
        assert!(text.contains("done"), "{text}");
        assert!(text.contains("kept for 24 hours"), "{text}");
        let empty = render(&PacketCaptureList {
            captures: vec![],
            ..list
        });
        assert_eq!(empty, "no captures\n");
    }

    #[test]
    fn the_summary_names_drops_and_errors() {
        let mut c = capture("a-1", PacketCaptureState::Failed);
        c.dropped = 7;
        c.error = Some("disk full".into());
        let text = summary(Style::plain(), &c);
        assert!(text.contains("[fail]"), "{text}");
        assert!(text.contains("7 dropped"), "{text}");
        assert!(text.contains("disk full"), "{text}");
    }
}
