//! `gammity cluster status`: the nodes of the cluster as the running gammity sees them, read
//! from its API (`GET /api/v1/cluster`).
//!
//! Exit code 0 when every node is up, 2 when some node is not (or the node has no cluster
//! section), 1 when the API could not be asked.
//!
//! With `--exit-code` (task 15.12, AD-57) the exit code is the role of this node of a
//! hot-standby pair instead, for keepalived's `vrrp_script`: 0 active, 3 passive, 4
//! undecided (deciding at start, or no `cluster.standby`), 1 when the API could not be
//! asked. See `packaging/keepalived.conf.example`.

use std::fmt::Write as _;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::path::PathBuf;
use std::process::ExitCode;

use gammity_api::dto::{ClusterOverview, NodeState, StandbyRole};
use gammity_config::model::ListenerRole;

/// What to ask and how to print it.
#[derive(Debug)]
pub struct StatusOptions {
    /// Config file whose api listener is asked.
    pub config: Option<PathBuf>,
    /// Base URL of the API.
    pub url: Option<String>,
    /// API token.
    pub token: Option<String>,
    /// Print JSON.
    pub json: bool,
    /// Exit with the hot-standby role (0 active, 3 passive, 4 undecided).
    pub exit_code: bool,
}

/// Exit code of `--exit-code` for an active node.
pub const EXIT_ACTIVE: u8 = 0;
/// Exit code of `--exit-code` for a passive node.
pub const EXIT_PASSIVE: u8 = 3;
/// Exit code of `--exit-code` for a node that is deciding or has no standby pair.
pub const EXIT_UNDECIDED: u8 = 4;

/// The `--exit-code` of an overview.
#[must_use]
pub fn standby_exit_code(o: &ClusterOverview) -> u8 {
    match o.standby.as_ref().map(|s| s.role) {
        Some(StandbyRole::Active) => EXIT_ACTIVE,
        Some(StandbyRole::Passive) => EXIT_PASSIVE,
        Some(StandbyRole::Init) | None => EXIT_UNDECIDED,
    }
}

/// The token in the first line of `path`.
pub fn read_token_file(path: &std::path::Path) -> Result<String, String> {
    let text = std::fs::read_to_string(path)
        .map_err(|e| format!("cannot read the token file {}: {e}", path.display()))?;
    let token = text.lines().next().unwrap_or("").trim().to_owned();
    if token.is_empty() {
        return Err(format!("the token file {} is empty", path.display()));
    }
    Ok(token)
}

/// The API base URL of a config: its first listener with the api role, with an unspecified
/// address replaced by loopback.
pub(crate) fn url_of_config(path: &std::path::Path) -> Result<String, String> {
    let config = gammity_config::load_file(path)
        .map_err(|e| {
            format!(
                "{}: {}",
                path.display(),
                e.issues()
                    .first()
                    .map_or_else(String::new, ToString::to_string)
            )
        })?
        .config;
    let listeners = gammity::http::effective(&config.http.listeners);
    let l = listeners
        .iter()
        .find(|l| l.roles.contains(&ListenerRole::Api))
        .ok_or_else(|| format!("{}: no listener has the api role", path.display()))?;
    let ip = match l.bind.ip() {
        IpAddr::V4(v4) if v4.is_unspecified() => IpAddr::V4(Ipv4Addr::LOCALHOST),
        IpAddr::V6(v6) if v6.is_unspecified() => IpAddr::V6(Ipv6Addr::LOCALHOST),
        ip => ip,
    };
    let scheme = if l.tls.is_some() { "https" } else { "http" };
    let host = match ip {
        IpAddr::V6(v6) => format!("[{v6}]"),
        IpAddr::V4(v4) => v4.to_string(),
    };
    Ok(format!("{scheme}://{host}:{}", l.bind.port()))
}

/// Runs `gammity cluster status`.
pub fn status(options: &StatusOptions) -> ExitCode {
    let url = match (&options.url, &options.config) {
        (Some(url), _) => url.clone(),
        (None, Some(path)) => match url_of_config(path) {
            Ok(url) => url,
            Err(e) => {
                eprintln!("error: {e}");
                return ExitCode::from(1);
            }
        },
        (None, None) => format!("http://{}", gammity::http::DEFAULT_BIND),
    };
    let runtime = match tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
    {
        Ok(r) => r,
        Err(e) => {
            eprintln!("error: cannot start the runtime: {e}");
            return ExitCode::from(1);
        }
    };
    let overview = match runtime.block_on(gammity_api::cluster::fetch_overview(
        &url,
        options.token.as_deref(),
    )) {
        Ok(o) => o,
        Err(e) => {
            eprintln!("error: {e}");
            return ExitCode::from(1);
        }
    };
    if options.exit_code {
        let code = standby_exit_code(&overview);
        if options.json {
            println!(
                "{}",
                serde_json::to_string_pretty(&overview.standby).unwrap_or_default()
            );
        } else {
            match &overview.standby {
                Some(s) => println!("{}", standby_word(s.role)),
                None => println!("no standby pair"),
            }
        }
        return ExitCode::from(code);
    }
    if options.json {
        println!(
            "{}",
            serde_json::to_string_pretty(&overview).unwrap_or_default()
        );
    } else {
        print!("{}", render(&overview));
    }
    let all_up = overview.enabled && overview.nodes.iter().all(|n| n.state == NodeState::Up);
    if all_up {
        ExitCode::SUCCESS
    } else {
        ExitCode::from(2)
    }
}

fn standby_word(role: StandbyRole) -> &'static str {
    match role {
        StandbyRole::Init => "init",
        StandbyRole::Active => "active",
        StandbyRole::Passive => "passive",
    }
}

/// The table of `gammity cluster status`.
#[must_use]
pub fn render(o: &ClusterOverview) -> String {
    let mut out = String::new();
    if !o.enabled {
        out.push_str("this gammity has no cluster section\n");
        return out;
    }
    let _ = writeln!(
        out,
        "node {} (protocol {})",
        o.node.as_deref().unwrap_or("?"),
        o.protocol
    );
    if let Some(s) = &o.standby {
        let _ = writeln!(
            out,
            "standby {} (peer {} {}{})",
            standby_word(s.role),
            s.peer.id,
            if s.peer.up { "up" } else { "down" },
            s.peer
                .role
                .map_or_else(String::new, |r| format!(", {}", standby_word(r)))
        );
    }
    if let Some(c) = &o.controller {
        let _ = match &c.id {
            Some(id) => writeln!(
                out,
                "controller {id}{} (term {}{})",
                if c.is_self { " *" } else { "" },
                c.term,
                c.lease_remaining_ms.map_or_else(String::new, |ms| format!(
                    ", lease {:.1}s",
                    ms as f64 / 1000.0
                ))
            ),
            None => writeln!(out, "controller none (term {})", c.term),
        };
    }
    let header = ["NODE", "STATE", "ROLES", "RTT", "SKEW", "SEEN", "DETAIL"];
    let rows: Vec<[String; 7]> = o
        .nodes
        .iter()
        .map(|n| {
            let name = if n.is_self {
                format!("{} *", n.id)
            } else {
                n.id.clone()
            };
            let roles: Vec<&str> = n.roles.iter().map(|r| r.as_str()).collect();
            [
                name,
                n.state.as_str().to_owned(),
                if roles.is_empty() {
                    "-".to_owned()
                } else {
                    roles.join(",")
                },
                n.rtt_ms
                    .map_or_else(|| "-".to_owned(), |r| format!("{r:.1}ms")),
                n.clock_skew_ms.map_or_else(
                    || "-".to_owned(),
                    |s| format!("{s}ms{}", if n.clock_warning { " !" } else { "" }),
                ),
                n.last_seen_ms_ago.map_or_else(
                    || "never".to_owned(),
                    |s| format!("{:.1}s", s as f64 / 1000.0),
                ),
                n.error.clone().unwrap_or_default(),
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
                let _ = write!(l, "{cell:<w$}  ");
            }
        }
        l.trim_end().to_owned()
    };
    let _ = writeln!(out, "{}", line(&header.map(str::to_owned)));
    for r in &rows {
        let _ = writeln!(out, "{}", line(r));
    }
    out
}
