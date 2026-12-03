//! Logging: the log filter, the output format (text or JSON) and the destinations (standard
//! output, a rotating file, syslog), all switchable at runtime from the `logging` section.
//!
//! Three `fmt` layers are installed once and switched on and off by flags (a per-layer
//! filter that reads an atomic), because the types of a reloadable layer stack are too
//! unwieldy to swap:
//!
//! - `tty`: coloured text, only when standard output is the only destination and a terminal;
//! - `plain`: text without colours;
//! - `json`: one JSON object per line.
//!
//! `plain` and `json` write through [`Fanout`], which sends every formatted event to the
//! destinations that are configured right now. `RUST_LOG`, when set, overrides
//! `logging.level`.

mod rotate;
mod syslog;

use std::io::{self, IsTerminal, Write};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use arc_swap::ArcSwap;
use gammity_config::model::{LogFormat, LogLevel, LogRotate, Logging};
use tracing::Level;
use tracing_subscriber::fmt::MakeWriter;
use tracing_subscriber::layer::SubscriberExt;
use tracing_subscriber::util::SubscriberInitExt;
use tracing_subscriber::{EnvFilter, Layer, Registry, filter::filter_fn, reload};

pub use rotate::{Policy, RotatingFile};
pub use syslog::SyslogSink;

/// Where the formatted events go right now.
#[derive(Debug, Default)]
struct Sinks {
    stdout: bool,
    file: Option<Arc<RotatingFile>>,
    syslog: Option<Arc<SyslogSink>>,
}

/// Flags the layer filters read.
#[derive(Debug, Default)]
struct Flags {
    json: AtomicBool,
    /// Coloured text to a terminal is the only output.
    tty: AtomicBool,
}

/// Sends formatted events to the current [`Sinks`].
#[derive(Debug, Clone)]
struct Fanout {
    sinks: Arc<ArcSwap<Sinks>>,
}

/// One event on its way to the sinks.
#[derive(Debug)]
struct FanoutWriter {
    sinks: Arc<Sinks>,
    level: Level,
}

impl<'a> MakeWriter<'a> for Fanout {
    type Writer = FanoutWriter;

    fn make_writer(&'a self) -> Self::Writer {
        FanoutWriter {
            sinks: self.sinks.load_full(),
            level: Level::INFO,
        }
    }

    fn make_writer_for(&'a self, meta: &tracing::Metadata<'_>) -> Self::Writer {
        FanoutWriter {
            sinks: self.sinks.load_full(),
            level: *meta.level(),
        }
    }
}

impl Write for FanoutWriter {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        // The destinations never fail the caller: a log line that cannot be delivered is lost.
        if self.sinks.stdout {
            let _ = io::stdout().write_all(buf);
        }
        if let Some(file) = &self.sinks.file {
            file.write_all(buf);
        }
        if let Some(syslog) = &self.sinks.syslog {
            syslog.send(self.level, buf);
        }
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

fn level_name(level: LogLevel) -> &'static str {
    match level {
        LogLevel::Error => "error",
        LogLevel::Warn => "warn",
        LogLevel::Info => "info",
        LogLevel::Debug => "debug",
        LogLevel::Trace => "trace",
    }
}

/// The logging switchboard: level, format and destinations. `RUST_LOG` overrides the level.
#[derive(Debug)]
pub struct LogControl {
    handle: reload::Handle<EnvFilter, Registry>,
    from_env: bool,
    sinks: Arc<ArcSwap<Sinks>>,
    flags: Arc<Flags>,
    stdout_is_tty: bool,
    /// The config the sinks were built from (to keep a file or socket that did not change).
    applied: std::sync::Mutex<Logging>,
}

impl LogControl {
    /// Installs the global subscriber (once per process) with `logging` applied, plus the
    /// dashboard's log buffer.
    pub fn init(logging: &Logging, logs: &gammity_api::LogBuffer) -> Self {
        let (filter, from_env) = match EnvFilter::try_from_default_env() {
            Ok(f) => (f, true),
            Err(_) => (EnvFilter::new(level_name(logging.level)), false),
        };
        let (filter_layer, handle) = reload::Layer::new(filter);
        let sinks = Arc::new(ArcSwap::from_pointee(Sinks::default()));
        let flags = Arc::new(Flags::default());
        let fanout = Fanout {
            sinks: Arc::clone(&sinks),
        };

        let tty_flags = Arc::clone(&flags);
        let tty = tracing_subscriber::fmt::layer()
            .with_ansi(true)
            .with_writer(io::stdout)
            .with_filter(filter_fn(move |_| tty_flags.tty.load(Ordering::Relaxed)));
        let plain_flags = Arc::clone(&flags);
        let plain = tracing_subscriber::fmt::layer()
            .with_ansi(false)
            .with_writer(fanout.clone())
            .with_filter(filter_fn(move |_| {
                !plain_flags.tty.load(Ordering::Relaxed)
                    && !plain_flags.json.load(Ordering::Relaxed)
            }));
        let json_flags = Arc::clone(&flags);
        let json = tracing_subscriber::fmt::layer()
            .json()
            .flatten_event(true)
            .with_ansi(false)
            .with_writer(fanout)
            .with_filter(filter_fn(move |_| json_flags.json.load(Ordering::Relaxed)));

        let control = Self {
            handle,
            from_env,
            sinks,
            flags,
            stdout_is_tty: io::stdout().is_terminal(),
            // Nothing is open yet: not the default file either.
            applied: std::sync::Mutex::new(Logging {
                file: None,
                ..Logging::default()
            }),
        };
        // Destinations first: events during `init` (an unusable log file) must not be lost.
        let problems = control.set_outputs(logging);
        tracing_subscriber::registry()
            .with(filter_layer)
            .with(tty)
            .with(plain)
            .with(json)
            .with(logs.layer())
            .init();
        for p in problems {
            tracing::warn!("{p}");
        }
        control
    }

    /// Applies a changed `logging` section: level, format, file and syslog.
    pub fn apply(&self, logging: &Logging) {
        for p in self.set_outputs(logging) {
            tracing::warn!("{p}");
        }
        if self.from_env {
            tracing::info!("logging.level changed, but RUST_LOG is set and takes precedence");
            return;
        }
        match self
            .handle
            .reload(EnvFilter::new(level_name(logging.level)))
        {
            Ok(()) => tracing::info!(level = level_name(logging.level), "log level changed"),
            Err(e) => tracing::warn!("cannot change the log level: {e}"),
        }
    }

    /// Rebuilds the destinations from `logging`; returns what could not be set up.
    fn set_outputs(&self, logging: &Logging) -> Vec<String> {
        let mut problems = Vec::new();
        let mut applied = self
            .applied
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let old = self.sinks.load();
        let file = match &logging.file {
            None => None,
            // Unchanged: keep the open file. A file that could not be opened stays closed (and
            // was reported once) until the setting changes or gammity restarts.
            Some(f) if applied.file.as_ref() == Some(f) => old.file.clone(),
            Some(f) => {
                let max = u64::from(f.max_size_mb).saturating_mul(1024 * 1024);
                let policy = match f.rotate {
                    LogRotate::Daily => Policy::Daily {
                        max_age_days: f.max_age_days,
                    },
                    LogRotate::Size => Policy::Size { keep: f.keep },
                };
                match RotatingFile::open(&f.path, max, policy) {
                    Ok(file) => Some(Arc::new(file)),
                    Err(e) => {
                        problems.push(format!(
                            "cannot write the log file {}: {e}; logging goes on without it (set logging.file to null to stop this warning, or fix the permissions)",
                            f.path
                        ));
                        None
                    }
                }
            }
        };
        let syslog = match &logging.syslog {
            None => None,
            Some(s) if applied.syslog.as_ref() == Some(s) && old.syslog.is_some() => {
                old.syslog.clone()
            }
            Some(s) => match SyslogSink::connect(s) {
                Ok(sink) => Some(Arc::new(sink)),
                Err(e) => {
                    problems.push(format!("cannot set up syslog ({}): {e}", s.address));
                    None
                }
            },
        };
        let json = logging.format == LogFormat::Json;
        let tty =
            !json && logging.stdout && self.stdout_is_tty && file.is_none() && syslog.is_none();
        // Never end up without any destination: a file that cannot be written falls back to
        // standard output when nothing else is left (the file is on by default, `stdout` may
        // have been turned off for it).
        let file_failed = logging.file.is_some() && file.is_none();
        let stdout = logging.stdout || (file_failed && syslog.is_none());
        self.sinks.store(Arc::new(Sinks {
            stdout: stdout && !tty,
            file,
            syslog,
        }));
        self.flags.json.store(json, Ordering::Relaxed);
        self.flags.tty.store(tty, Ordering::Relaxed);
        applied.clone_from(logging);
        problems
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn level_names_match_env_filter_directives() {
        for l in [
            LogLevel::Error,
            LogLevel::Warn,
            LogLevel::Info,
            LogLevel::Debug,
            LogLevel::Trace,
        ] {
            assert!(EnvFilter::try_new(level_name(l)).is_ok());
        }
    }
}
