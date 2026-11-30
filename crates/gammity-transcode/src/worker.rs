//! Starting and stopping one ffmpeg worker process (AD-34, AD-35).
//!
//! The manager talks to a worker through [`WorkerProcess`]: a stdin to write the source stream
//! to, a stderr to read progress and messages from, and signals to stop it. [`FfmpegLauncher`]
//! starts real processes; `crate::testing` has a fake for tests without ffmpeg.
//!
//! A real worker runs in its own process group (`process_group(0)`, no `pre_exec`), so a stop
//! reaches everything it may have started: SIGTERM to the group, SIGKILL after the grace time,
//! and the child is always awaited, so no zombie is left. `kill_on_drop` plus a group kill in
//! `Drop` cover the paths where the supervisor itself goes away (a contained panic). The nice
//! value is applied to the process right after the spawn (`setpriority`); ffmpeg starts its
//! encoder threads later, and they inherit it.

use std::fmt;
use std::io;
use std::path::PathBuf;
use std::process::Stdio;

use async_trait::async_trait;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite};

use crate::stats::MAX_LINE;

/// What a worker is started with.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LaunchRequest {
    /// The ffmpeg binary.
    pub program: PathBuf,
    /// The arguments (without the program), as the command builder made them.
    pub args: Vec<String>,
    /// The unix sockets the worker writes to, in rendition order (also inside `args`).
    pub outputs: Vec<PathBuf>,
    /// Nice value (0 to 19).
    pub nice: u32,
}

/// How a worker ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ExitInfo {
    /// The exit code, if it exited.
    pub code: Option<i32>,
    /// The signal that ended it, if a signal did.
    pub signal: Option<i32>,
}

impl fmt::Display for ExitInfo {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match (self.code, self.signal) {
            (Some(code), _) => write!(f, "exit code {code}"),
            (None, Some(sig)) => write!(f, "signal {sig}"),
            (None, None) => f.write_str("unknown exit"),
        }
    }
}

/// The input of a worker.
pub type WorkerStdin = Box<dyn AsyncWrite + Send + Unpin>;
/// The diagnostic output of a worker.
pub type WorkerStderr = Box<dyn AsyncRead + Send + Unpin>;

/// A running worker.
#[async_trait]
pub trait WorkerProcess: Send + fmt::Debug {
    /// Process id, if there is a process.
    fn id(&self) -> Option<u32>;
    /// Takes the stdin (once).
    fn take_stdin(&mut self) -> Option<WorkerStdin>;
    /// Takes the stderr (once).
    fn take_stderr(&mut self) -> Option<WorkerStderr>;
    /// Asks the worker to stop (SIGTERM to its process group).
    fn terminate(&mut self);
    /// Stops the worker at once (SIGKILL to its process group).
    fn kill(&mut self);
    /// Waits until the worker has ended. Cancel-safe.
    async fn wait(&mut self) -> io::Result<ExitInfo>;
}

/// Why a worker could not be started.
#[derive(Debug, thiserror::Error)]
pub enum LaunchError {
    /// The program does not exist.
    #[error("{0} not found")]
    NotFound(String),
    /// Any other spawn failure.
    #[error("cannot start {program}: {error}")]
    Spawn {
        /// The program.
        program: String,
        /// The error.
        error: io::Error,
    },
}

/// Starts workers.
pub trait Launcher: Send + Sync + fmt::Debug + 'static {
    /// Starts one worker with stdin and stderr piped and stdout discarded.
    ///
    /// # Errors
    /// [`LaunchError`] when the process cannot be started.
    fn launch(&self, request: &LaunchRequest) -> Result<Box<dyn WorkerProcess>, LaunchError>;
}

/// Starts real ffmpeg processes.
#[derive(Debug, Clone, Copy, Default)]
pub struct FfmpegLauncher;

impl Launcher for FfmpegLauncher {
    fn launch(&self, request: &LaunchRequest) -> Result<Box<dyn WorkerProcess>, LaunchError> {
        let mut cmd = tokio::process::Command::new(&request.program);
        cmd.args(&request.args)
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .process_group(0);
        let child = cmd.spawn().map_err(|error| {
            let program = request.program.display().to_string();
            if error.kind() == io::ErrorKind::NotFound {
                LaunchError::NotFound(program)
            } else {
                LaunchError::Spawn { program, error }
            }
        })?;
        let pid = child.id();
        if let Some(pid) = pid.and_then(raw_pid)
            && let Err(e) = rustix::process::setpriority_process(
                Some(pid),
                i32::try_from(request.nice.min(19)).unwrap_or(19),
            )
        {
            tracing::debug!(error = %e, "cannot set the nice value of ffmpeg");
        }
        Ok(Box::new(FfmpegProcess {
            child,
            pid,
            exited: None,
        }))
    }
}

fn raw_pid(pid: u32) -> Option<rustix::process::Pid> {
    rustix::process::Pid::from_raw(i32::try_from(pid).ok()?)
}

/// A real ffmpeg process.
#[derive(Debug)]
struct FfmpegProcess {
    child: tokio::process::Child,
    /// The pid, which is also the process group id.
    pid: Option<u32>,
    exited: Option<ExitInfo>,
}

impl FfmpegProcess {
    fn signal_group(&self, signal: rustix::process::Signal) {
        if self.exited.is_some() {
            return;
        }
        if let Some(pid) = self.pid.and_then(raw_pid) {
            // The group may be gone already (ESRCH); that is the goal.
            let _ = rustix::process::kill_process_group(pid, signal);
        }
    }
}

#[async_trait]
impl WorkerProcess for FfmpegProcess {
    fn id(&self) -> Option<u32> {
        self.pid
    }

    fn take_stdin(&mut self) -> Option<WorkerStdin> {
        self.child
            .stdin
            .take()
            .map(|s| Box::new(s) as Box<dyn AsyncWrite + Send + Unpin>)
    }

    fn take_stderr(&mut self) -> Option<WorkerStderr> {
        self.child
            .stderr
            .take()
            .map(|s| Box::new(s) as Box<dyn AsyncRead + Send + Unpin>)
    }

    fn terminate(&mut self) {
        self.signal_group(rustix::process::Signal::TERM);
    }

    fn kill(&mut self) {
        self.signal_group(rustix::process::Signal::KILL);
        // The child itself, in case it left its group.
        let _ = self.child.start_kill();
    }

    async fn wait(&mut self) -> io::Result<ExitInfo> {
        if let Some(info) = self.exited {
            return Ok(info);
        }
        let status = self.child.wait().await?;
        let info = exit_info(status);
        self.exited = Some(info);
        // Whatever the worker left behind in its group goes with it.
        if let Some(pid) = self.pid.and_then(raw_pid) {
            let _ = rustix::process::kill_process_group(pid, rustix::process::Signal::KILL);
        }
        Ok(info)
    }
}

impl Drop for FfmpegProcess {
    fn drop(&mut self) {
        // `kill_on_drop` kills the child; this takes the rest of its group too. tokio reaps a
        // child that is dropped before it was awaited.
        self.signal_group(rustix::process::Signal::KILL);
    }
}

fn exit_info(status: std::process::ExitStatus) -> ExitInfo {
    use std::os::unix::process::ExitStatusExt;
    ExitInfo {
        code: status.code(),
        signal: status.signal(),
    }
}

/// Reads lines from a byte stream with a bounded buffer: a line longer than [`MAX_LINE`] is
/// cut and the rest of it discarded, so a worker that prints garbage cannot make gammity
/// allocate without limit. `\r` also ends a line (ffmpeg's status line uses it).
#[derive(Debug)]
pub struct LineReader<R> {
    inner: R,
    buf: Vec<u8>,
    pending: Vec<u8>,
    /// Bytes of the current (unfinished) line in `pending`.
    current: usize,
    /// The current line is being discarded up to its end.
    skipping: bool,
    eof: bool,
}

impl<R: AsyncRead + Unpin> LineReader<R> {
    /// Wraps a reader.
    pub fn new(inner: R) -> Self {
        Self {
            inner,
            buf: vec![0; 4096],
            pending: Vec::with_capacity(MAX_LINE),
            current: 0,
            skipping: false,
            eof: false,
        }
    }

    /// The next non-empty line (lossy UTF-8, trimmed), or `None` at the end.
    ///
    /// # Errors
    /// The read error of the underlying stream.
    pub async fn next_line(&mut self) -> io::Result<Option<String>> {
        loop {
            if let Some(line) = self.take_line() {
                if line.trim().is_empty() {
                    continue;
                }
                return Ok(Some(line));
            }
            if self.eof {
                if self.pending.is_empty() {
                    return Ok(None);
                }
                let line = String::from_utf8_lossy(&self.pending).trim().to_owned();
                self.pending.clear();
                self.current = 0;
                if line.is_empty() {
                    return Ok(None);
                }
                return Ok(Some(line));
            }
            let n = self.inner.read(&mut self.buf).await?;
            if n == 0 {
                self.eof = true;
                continue;
            }
            self.absorb(n);
        }
    }

    /// Moves `n` freshly read bytes into the pending line, honouring the length limit.
    fn absorb(&mut self, n: usize) {
        let data = self.buf.get(..n).unwrap_or_default();
        let mut rest = data;
        while !rest.is_empty() {
            let end = rest.iter().position(|&b| b == b'\n' || b == b'\r');
            let (part, tail) = match end {
                Some(i) => (
                    rest.get(..i).unwrap_or_default(),
                    rest.get(i..).unwrap_or_default(),
                ),
                None => (rest, &[][..]),
            };
            if !self.skipping {
                let room = MAX_LINE.saturating_sub(self.current);
                if part.len() > room {
                    self.pending
                        .extend_from_slice(part.get(..room).unwrap_or_default());
                    self.current += room;
                    self.skipping = true;
                } else {
                    self.pending.extend_from_slice(part);
                    self.current += part.len();
                }
            }
            if let Some(&sep) = tail.first() {
                // Keep the separator as a marker; `take_line` splits on it.
                self.pending.push(sep);
                self.current = 0;
                self.skipping = false;
                rest = tail.get(1..).unwrap_or_default();
            } else {
                rest = tail;
            }
        }
    }

    fn take_line(&mut self) -> Option<String> {
        let i = self
            .pending
            .iter()
            .position(|&b| b == b'\n' || b == b'\r')?;
        let line = String::from_utf8_lossy(self.pending.get(..i).unwrap_or_default())
            .trim()
            .to_owned();
        self.pending.drain(..=i);
        Some(line)
    }
}

/// Whether an ffmpeg message says the worker cannot run with this configuration or device, so
/// restarting it right away will not help (AD-35: `failed`, retried every 60 s).
#[must_use]
pub fn is_permanent_error(line: &str) -> bool {
    const PATTERNS: &[&str] = &[
        "Unknown encoder",
        "Encoder not found",
        "Unknown decoder",
        "No such filter",
        "Unrecognized option",
        "Option not found",
        "Cannot load libcuda",
        "Cannot load libnvidia-encode",
        "No NVENC capable devices found",
        "OpenEncodeSessionEx failed",
        "Device creation failed",
        "Failed to initialise VAAPI",
        "No VA display found",
        "Error creating a MFX session",
        "Failed to create a VAAPI device",
        "No device available for decoder",
        "Failed to set value",
        "Error initializing output stream",
        "Could not open encoder",
    ];
    PATTERNS.iter().any(|p| line.contains(p))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn lines_are_split_and_bounded() {
        let long = "x".repeat(MAX_LINE * 3);
        let input = format!("first\r\nsecond\rthird\n{long}\nlast");
        let mut r = LineReader::new(input.as_bytes());
        assert_eq!(r.next_line().await.unwrap().as_deref(), Some("first"));
        assert_eq!(r.next_line().await.unwrap().as_deref(), Some("second"));
        assert_eq!(r.next_line().await.unwrap().as_deref(), Some("third"));
        let cut = r.next_line().await.unwrap().unwrap();
        assert_eq!(cut.len(), MAX_LINE);
        assert_eq!(r.next_line().await.unwrap().as_deref(), Some("last"));
        assert_eq!(r.next_line().await.unwrap(), None);
    }

    #[test]
    fn permanent_errors_are_recognised() {
        assert!(is_permanent_error("Unknown encoder 'h264_nvenc'"));
        assert!(is_permanent_error(
            "[h264_nvenc @ 0x1] Cannot load libcuda.so.1"
        ));
        assert!(!is_permanent_error("[mpegts @ 0x1] Packet corrupt"));
    }

    #[tokio::test]
    async fn a_real_process_is_stopped_with_its_group_and_awaited() {
        // `sh` starts a child of its own in the same group and ignores SIGTERM, so only the
        // SIGKILL to the group ends both.
        let req = LaunchRequest {
            program: PathBuf::from("/bin/sh"),
            args: vec![
                "-c".into(),
                "trap '' TERM; sleep 30 & sleep 30; wait".into(),
            ],
            outputs: Vec::new(),
            nice: 5,
        };
        let mut p = FfmpegLauncher.launch(&req).unwrap();
        let pid = p.id().unwrap();
        tokio::time::sleep(std::time::Duration::from_millis(200)).await;
        p.terminate();
        let early = tokio::time::timeout(std::time::Duration::from_millis(300), p.wait()).await;
        assert!(early.is_err(), "SIGTERM is ignored by the script");
        p.kill();
        let info = tokio::time::timeout(std::time::Duration::from_secs(5), p.wait())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(info.signal, Some(9));
        // The group is gone (its orphan may need a moment to be reaped by init).
        let mut gone = false;
        for _ in 0..40 {
            if rustix::process::kill_process_group(
                raw_pid(pid).unwrap(),
                rustix::process::Signal::KILL,
            )
            .is_err()
            {
                gone = true;
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
        assert!(gone, "the process group is still there");
    }

    #[test]
    fn a_missing_binary_is_not_found() {
        let req = LaunchRequest {
            program: PathBuf::from("/nonexistent/ffmpeg"),
            args: Vec::new(),
            outputs: Vec::new(),
            nice: 0,
        };
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let _guard = rt.enter();
        assert!(matches!(
            FfmpegLauncher.launch(&req),
            Err(LaunchError::NotFound(_))
        ));
    }
}
