//! Terminal output shared by the commands people run by hand: a header, a checklist of steps with
//! live state, success or failure blocks, key/value rows and the wait for a restarted service.
//!
//! Colours and Unicode symbols are used only when stdout is a terminal and `NO_COLOR` is not set;
//! everywhere else (pipes, CI, `NO_COLOR=1`) the output is plain ASCII without escape codes, one
//! finished line per step, so scripts can parse it.

use std::future::Future;
use std::io::{IsTerminal, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// How long the restarted service gets to become healthy.
pub const WAIT_TIMEOUT: Duration = Duration::from_secs(30);
/// Pause between two health probes.
pub const WAIT_INTERVAL: Duration = Duration::from_millis(500);
/// How long the service must stay healthy before the update counts as successful.
pub const WAIT_SETTLE: Duration = Duration::from_secs(3);

/// How serious a line of a report is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Level {
    /// Fine.
    Ok,
    /// Worth knowing.
    Info,
    /// Needs a look.
    Warn,
    /// Wrong.
    Fail,
    /// Could not be checked.
    Skip,
}

/// How output is rendered.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Style {
    /// ANSI colours, Unicode symbols and in-place updates of the pending step.
    pub fancy: bool,
}

impl Style {
    /// Fancy only on a terminal without `NO_COLOR` (any non-empty value) and `TERM=dumb`.
    #[must_use]
    pub fn detect() -> Self {
        Self::for_terminal(std::io::stdout().is_terminal())
    }

    /// Like [`Style::detect`], for text written to stderr.
    #[must_use]
    pub fn detect_stderr() -> Self {
        Self::for_terminal(std::io::stderr().is_terminal())
    }

    fn for_terminal(is_terminal: bool) -> Self {
        let no_color = std::env::var_os("NO_COLOR").is_some_and(|v| !v.is_empty());
        let dumb = std::env::var("TERM").is_ok_and(|t| t == "dumb");
        Self {
            fancy: is_terminal && !no_color && !dumb,
        }
    }

    /// Plain ASCII.
    #[must_use]
    pub const fn plain() -> Self {
        Self { fancy: false }
    }

    /// Terminal output with colours.
    #[must_use]
    pub const fn fancy() -> Self {
        Self { fancy: true }
    }

    fn paint(self, code: &str, text: &str) -> String {
        if self.fancy {
            format!("\x1b[{code}m{text}\x1b[0m")
        } else {
            text.to_owned()
        }
    }

    /// Bold text.
    #[must_use]
    pub fn bold(self, text: &str) -> String {
        self.paint("1", text)
    }

    /// Dimmed text.
    #[must_use]
    pub fn dim(self, text: &str) -> String {
        self.paint("2", text)
    }

    fn green(self, text: &str) -> String {
        self.paint("32", text)
    }

    fn red(self, text: &str) -> String {
        self.paint("31", text)
    }

    fn cyan(self, text: &str) -> String {
        self.paint("36", text)
    }

    /// The colour of a line a diff adds.
    #[must_use]
    pub fn added(self, text: &str) -> String {
        self.green(text)
    }

    /// The colour of a line a diff removes.
    #[must_use]
    pub fn removed(self, text: &str) -> String {
        self.red(text)
    }

    /// The colour of the header of a diff hunk.
    #[must_use]
    pub fn hunk(self, text: &str) -> String {
        self.cyan(text)
    }

    /// Success mark.
    #[must_use]
    pub fn ok(self) -> String {
        if self.fancy {
            self.green("✓")
        } else {
            "[ok]".to_owned()
        }
    }

    /// Failure mark.
    #[must_use]
    pub fn fail(self) -> String {
        if self.fancy {
            self.red("✗")
        } else {
            "[fail]".to_owned()
        }
    }

    /// Warning mark.
    #[must_use]
    pub fn warn(self) -> String {
        if self.fancy {
            self.paint("33", "⚠")
        } else {
            "[warn]".to_owned()
        }
    }

    /// Pending mark.
    #[must_use]
    pub fn pending(self) -> String {
        if self.fancy {
            self.cyan("◦")
        } else {
            "[..]".to_owned()
        }
    }

    /// Arrow between two versions.
    #[must_use]
    pub const fn arrow(self) -> &'static str {
        if self.fancy { "→" } else { "->" }
    }

    /// Dash in a sentence.
    #[must_use]
    pub const fn dash(self) -> &'static str {
        if self.fancy { "—" } else { "-" }
    }

    const fn bullet(self) -> &'static str {
        if self.fancy { "•" } else { "*" }
    }

    /// Separator between the parts of a summary line.
    #[must_use]
    pub const fn sep(self) -> &'static str {
        if self.fancy { " · " } else { ", " }
    }

    /// The mark of a report line.
    #[must_use]
    pub fn mark(self, level: Level) -> String {
        match level {
            Level::Ok => self.ok(),
            Level::Warn => self.warn(),
            Level::Fail => self.fail(),
            Level::Info => {
                if self.fancy {
                    self.cyan("•")
                } else {
                    "[info]".to_owned()
                }
            }
            Level::Skip => {
                if self.fancy {
                    self.dim("–")
                } else {
                    "[skip]".to_owned()
                }
            }
        }
    }
}

/// "1 stream", "24 streams": `noun` in the singular, a plain `s` for the plural.
#[must_use]
pub fn count(n: usize, noun: &str) -> String {
    if n == 1 {
        format!("1 {noun}")
    } else {
        format!("{n} {noun}s")
    }
}

/// One line of a report: two spaces, the mark, the text.
#[must_use]
pub fn line(style: Style, level: Level, text: &str) -> String {
    format!("  {} {text}\n", style.mark(level))
}

/// A muted line below a [`line`], aligned with its text.
#[must_use]
pub fn detail(style: Style, text: &str) -> String {
    format!("    {}\n", style.dim(text))
}

/// A bold heading of a group of lines.
#[must_use]
pub fn heading(style: Style, text: &str) -> String {
    format!("  {}\n", style.bold(text))
}

/// One finding of a diagnostic: a mark and a text, optional notes below it and the docs page
/// to read about it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Finding {
    /// How serious.
    pub level: Level,
    /// What was found.
    pub text: String,
    /// Further lines (recommended value, reason, fix), muted.
    pub notes: Vec<String>,
    /// The docs page, shown for everything that is not fine.
    pub docs: Option<&'static str>,
}

impl Finding {
    /// A finding without notes or docs.
    #[must_use]
    pub fn new(level: Level, text: impl Into<String>) -> Self {
        Self {
            level,
            text: text.into(),
            notes: Vec::new(),
            docs: None,
        }
    }

    /// With the docs page to read.
    #[must_use]
    pub fn docs(mut self, page: &'static str) -> Self {
        self.docs = Some(page);
        self
    }

    /// With a note line.
    #[must_use]
    pub fn note(mut self, text: impl Into<String>) -> Self {
        self.notes.push(text.into());
        self
    }
}

/// The checklist of a diagnostic. A finding that is fine is one line; the others carry their
/// notes and, unless they were skipped, a docs link.
#[must_use]
pub fn findings(style: Style, list: &[Finding]) -> String {
    let mut out = String::new();
    for f in list {
        out.push_str(&line(style, f.level, &f.text));
        if f.level == Level::Ok {
            continue;
        }
        for note in &f.notes {
            out.push_str(&detail(style, note));
        }
        if let (Some(page), false) = (f.docs, f.level == Level::Skip) {
            out.push_str(&format!("    {}\n", crate::docs::line(style, page)));
        }
    }
    out
}

/// The summary line of a command: a mark, then the parts joined with [`Style::sep`].
#[must_use]
pub fn summary(style: Style, level: Level, parts: &[String]) -> String {
    format!("  {} {}\n", style.mark(level), parts.join(style.sep()))
}

/// A checklist of steps written to `out`. On a terminal a pending step is shown first and
/// replaced in place by its result; otherwise only the finished line is written.
#[derive(Debug)]
pub struct Steps<W: Write> {
    out: W,
    style: Style,
    pending: bool,
}

impl<W: Write> Steps<W> {
    /// A checklist writing to `out`.
    pub const fn new(out: W, style: Style) -> Self {
        Self {
            out,
            style,
            pending: false,
        }
    }

    /// The style in use.
    pub const fn style(&self) -> Style {
        self.style
    }

    /// Begins a step.
    pub fn start(&mut self, text: &str) {
        if self.style.fancy {
            let _ = write!(self.out, "  {} {text}", self.style.pending());
            let _ = self.out.flush();
            self.pending = true;
        }
    }

    fn finish(&mut self, mark: &str, text: &str) {
        if self.pending {
            let _ = write!(self.out, "\r\x1b[2K");
            self.pending = false;
        }
        let _ = writeln!(self.out, "  {mark} {text}");
        let _ = self.out.flush();
    }

    /// Ends the current step successfully.
    pub fn done(&mut self, text: &str) {
        let mark = self.style.ok();
        self.finish(&mark, text);
    }

    /// Ends the current step with a failure.
    pub fn failed(&mut self, text: &str) {
        let mark = self.style.fail();
        self.finish(&mark, text);
    }

    /// Ends the current step with a warning.
    pub fn warned(&mut self, text: &str) {
        let mark = self.style.warn();
        self.finish(&mark, text);
    }

    /// A line without a mark, aligned with the step text.
    pub fn note(&mut self, text: &str) {
        if self.pending {
            let _ = write!(self.out, "\r\x1b[2K");
            self.pending = false;
        }
        let _ = writeln!(self.out, "    {}", self.style.dim(text));
        let _ = self.out.flush();
    }
}

/// A command title: bold, followed by a blank line.
#[must_use]
pub fn title(style: Style, text: &str) -> String {
    format!("{}\n\n", style.bold(text))
}

/// Up to `max` highlight lines from release notes: the bullet items, without Markdown
/// emphasis, cut at the first sentence end or at 100 characters.
#[must_use]
pub fn highlights(body: &str, max: usize) -> Vec<String> {
    body.lines()
        .filter_map(|line| {
            let line = line.trim();
            let item = line
                .strip_prefix("- ")
                .or_else(|| line.strip_prefix("* "))?;
            let item = item.replace(['*', '`'], "");
            let item = item.trim();
            let item = item
                .split_once(". ")
                .map_or(item, |(first, _)| first)
                .trim_end_matches('.');
            if item.is_empty() {
                return None;
            }
            Some(truncate(item, 100))
        })
        .take(max)
        .collect()
}

fn truncate(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        return text.to_owned();
    }
    let cut: String = text.chars().take(max.saturating_sub(3)).collect();
    format!("{}...", cut.trim_end())
}

/// "12.3 MB" (decimal megabytes, like the release page).
#[must_use]
pub fn format_size(bytes: u64) -> String {
    #[allow(clippy::cast_precision_loss)]
    let mb = bytes as f64 / 1_000_000.0;
    if mb >= 1.0 {
        format!("{mb:.1} MB")
    } else {
        format!("{} kB", bytes.div_ceil(1000))
    }
}

/// "120.4 Mbit/s" for a bit rate.
#[must_use]
pub fn format_bps(bps: u64) -> String {
    #[allow(clippy::cast_precision_loss)]
    let b = bps as f64;
    if b >= 1e9 {
        format!("{:.2} Gbit/s", b / 1e9)
    } else if b >= 1e6 {
        format!("{:.1} Mbit/s", b / 1e6)
    } else if b >= 1e3 {
        format!("{:.0} kbit/s", b / 1e3)
    } else {
        format!("{bps} bit/s")
    }
}

/// "48.2 MiB" for a memory size.
#[must_use]
pub fn format_mem(bytes: u64) -> String {
    #[allow(clippy::cast_precision_loss)]
    let b = bytes as f64;
    if b >= 1_073_741_824.0 {
        format!("{:.1} GiB", b / 1_073_741_824.0)
    } else {
        format!("{:.1} MiB", b / 1_048_576.0)
    }
}

/// "2d 3h", "5h 12m", "3m 4s" for a duration in seconds.
#[must_use]
pub fn format_uptime(secs: u64) -> String {
    let (d, h, m, s) = (
        secs / 86_400,
        secs % 86_400 / 3600,
        secs % 3600 / 60,
        secs % 60,
    );
    if d > 0 {
        format!("{d}d {h}h")
    } else if h > 0 {
        format!("{h}h {m}m")
    } else if m > 0 {
        format!("{m}m {s}s")
    } else {
        format!("{s}s")
    }
}

/// What the header of an update shows.
#[derive(Debug)]
pub struct Header<'a> {
    /// Running version, without `v`.
    pub from: &'a str,
    /// Target version, without `v`.
    pub to: &'a str,
    /// Installed binary.
    pub path: &'a Path,
    /// Release page (may be empty).
    pub notes_url: &'a str,
    /// Highlights of the release notes.
    pub highlights: &'a [String],
    /// Going to an older version.
    pub downgrade: bool,
}

/// The header block printed before the confirmation.
#[must_use]
pub fn header(style: Style, h: &Header<'_>) -> String {
    let mut out = format!("{}\n\n", style.bold("gammity update"));
    let mut versions = format!(
        "{} {} {}",
        style.dim(h.from),
        style.arrow(),
        style.bold(h.to)
    );
    if h.downgrade {
        versions.push_str(&style.dim("  (downgrade)"));
    }
    out.push_str(&format!("  {versions}\n"));
    out.push_str(&format!("  {}\n", style.dim(&h.path.display().to_string())));
    if !h.notes_url.is_empty() {
        out.push_str(&format!("\n  Release notes  {}\n", h.notes_url));
    }
    if !h.highlights.is_empty() {
        out.push_str("\n  Highlights\n");
        for line in h.highlights {
            out.push_str(&format!("    {} {line}\n", style.bullet()));
        }
    }
    out.push('\n');
    out
}

/// The question before installing.
#[must_use]
pub fn prompt(to: &str, downgrade: bool) -> String {
    let verb = if downgrade {
        "Downgrade to"
    } else {
        "Update to"
    };
    format!("{verb} {to}? [y/N] ")
}

/// A one-line box (plain: one line with a mark).
#[must_use]
pub fn boxed(style: Style, ok: bool, text: &str) -> String {
    let mark = if ok { style.ok() } else { style.fail() };
    if !style.fancy {
        return format!("{mark} {text}\n");
    }
    let width = text.chars().count() + 4;
    let line = "─".repeat(width);
    let (top, bottom) = ("╭", "╰");
    let color = |s: &str| if ok { style.green(s) } else { style.red(s) };
    format!(
        "{}\n{} {mark} {} {}\n{}\n",
        color(&format!("{top}{line}╮")),
        color("│"),
        style.bold(text),
        color("│"),
        color(&format!("{bottom}{line}╯")),
    )
}

/// Aligned "label  value" lines for next steps.
#[must_use]
pub fn rows(style: Style, rows: &[(&str, String)]) -> String {
    let width = rows.iter().map(|(l, _)| l.len()).max().unwrap_or(0);
    let mut out = String::new();
    for (label, value) in rows {
        out.push_str(&format!(
            "  {}  {value}\n",
            style.dim(&format!("{label:<width$}"))
        ));
    }
    out
}

/// The `-c`/`--config` path in `systemctl show --property=ExecStart --value` output
/// (`{ path=... ; argv[]=/usr/local/bin/gammity run -c /etc/gammity/gammity.json ; ... }`).
#[must_use]
pub fn config_from_exec_start(show: &str) -> Option<PathBuf> {
    let start = show.find("argv[]=")? + "argv[]=".len();
    let rest = &show[start..];
    let argv = rest.split(" ;").next().unwrap_or(rest);
    let mut args = argv.split_whitespace();
    while let Some(arg) = args.next() {
        if arg == "-c" || arg == "--config" {
            return args.next().map(PathBuf::from);
        }
        if let Some(path) = arg.strip_prefix("--config=") {
            return Some(PathBuf::from(path));
        }
    }
    None
}

/// Polls `probe` until it succeeds, then waits `settle` and checks once more (so a binary that
/// starts and crashes at once is caught). Gives up after `timeout` with the last problem.
///
/// # Errors
///
/// A message for people: the last probe error.
pub async fn wait_for_healthy<F, Fut>(
    mut probe: F,
    timeout: Duration,
    interval: Duration,
    settle: Duration,
) -> Result<(), String>
where
    F: FnMut() -> Fut,
    Fut: Future<Output = Result<(), String>>,
{
    let deadline = Instant::now() + timeout;
    loop {
        let last = match probe().await {
            Ok(()) => {
                tokio::time::sleep(settle).await;
                match probe().await {
                    Ok(()) => return Ok(()),
                    Err(e) => format!("healthy at first, then: {e}"),
                }
            }
            Err(e) => e,
        };
        if Instant::now() >= deadline {
            return Err(format!(
                "not healthy within {} s: {last}",
                timeout.as_secs()
            ));
        }
        tokio::time::sleep(interval).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    fn steps(style: Style) -> Steps<Vec<u8>> {
        Steps::new(Vec::new(), style)
    }

    fn text(s: Steps<Vec<u8>>) -> String {
        String::from_utf8(s.out).expect("utf8")
    }

    #[test]
    fn plain_steps_print_finished_lines_only() {
        let mut s = steps(Style::plain());
        s.start("Downloading");
        s.done("Downloaded (12.3 MB)");
        s.failed("Checksum mismatch");
        let out = text(s);
        assert_eq!(
            out,
            "  [ok] Downloaded (12.3 MB)\n  [fail] Checksum mismatch\n"
        );
        assert!(!out.contains('\x1b'));
    }

    #[test]
    fn fancy_steps_replace_the_pending_line() {
        let mut s = steps(Style::fancy());
        s.start("Downloading");
        s.done("Downloaded");
        let out = text(s);
        assert!(out.contains("◦"), "{out}");
        assert!(out.contains("\r\x1b[2K"), "{out}");
        assert!(out.contains("✓"), "{out}");
        assert!(out.ends_with('\n'));
    }

    #[test]
    fn header_plain_and_fancy() {
        let h = Header {
            from: "0.4.0",
            to: "0.7.0",
            path: Path::new("/usr/local/bin/gammity"),
            notes_url: "https://example.invalid/r/v0.7.0",
            highlights: &["Faster start".to_owned()],
            downgrade: false,
        };
        let plain = header(Style::plain(), &h);
        assert_eq!(
            plain,
            "gammity update\n\n  0.4.0 -> 0.7.0\n  /usr/local/bin/gammity\n\n  Release notes  https://example.invalid/r/v0.7.0\n\n  Highlights\n    * Faster start\n\n"
        );
        let fancy = header(Style::fancy(), &h);
        assert!(fancy.contains('→') && fancy.contains('\x1b') && fancy.contains('•'));
        let h = Header {
            downgrade: true,
            notes_url: "",
            highlights: &[],
            ..h
        };
        assert!(header(Style::plain(), &h).contains("(downgrade)"));
        assert!(!header(Style::plain(), &h).contains("Release notes"));
    }

    #[test]
    fn prompt_names_the_target() {
        assert_eq!(prompt("0.7.0", false), "Update to 0.7.0? [y/N] ");
        assert_eq!(prompt("0.4.0", true), "Downgrade to 0.4.0? [y/N] ");
    }

    #[test]
    fn boxes() {
        assert_eq!(
            boxed(
                Style::plain(),
                true,
                "Update successful - gammity 0.7.0 is running"
            ),
            "[ok] Update successful - gammity 0.7.0 is running\n"
        );
        let fancy = boxed(Style::fancy(), true, "Done");
        let lines: Vec<&str> = fancy.lines().collect();
        assert_eq!(lines.len(), 3);
        assert!(lines[0].contains('╭') && lines[2].contains('╯') && lines[1].contains("Done"));
        assert!(boxed(Style::plain(), false, "No").starts_with("[fail]"));
    }

    #[test]
    fn rows_are_aligned() {
        let out = rows(
            Style::plain(),
            &[("Logs", "a".to_owned()), ("Roll back", "b".to_owned())],
        );
        assert_eq!(out, "  Logs       a\n  Roll back  b\n");
    }

    #[test]
    fn highlights_from_release_notes() {
        let body = "## What's new\n\n- **Dashboard**: new adapter form. Second sentence.\n* `SRT` stats per client\n- \n\ntext\n- third\n- fourth";
        assert_eq!(
            highlights(body, 3),
            vec![
                "Dashboard: new adapter form".to_owned(),
                "SRT stats per client".to_owned(),
                "third".to_owned()
            ]
        );
        assert!(highlights("no bullets", 3).is_empty());
        let long = format!("- {}", "x".repeat(300));
        assert_eq!(highlights(&long, 1)[0].chars().count(), 100);
    }

    #[test]
    fn rates_memory_and_durations() {
        assert_eq!(format_bps(120_400_000), "120.4 Mbit/s");
        assert_eq!(format_bps(2_500_000_000), "2.50 Gbit/s");
        assert_eq!(format_bps(900), "900 bit/s");
        assert_eq!(format_mem(50_536_038), "48.2 MiB");
        assert_eq!(format_uptime(90_000), "1d 1h");
        assert_eq!(format_uptime(7500), "2h 5m");
        assert_eq!(format_uptime(5), "5s");
    }

    #[test]
    fn sizes() {
        assert_eq!(format_size(12_345_678), "12.3 MB");
        assert_eq!(format_size(500), "1 kB");
    }

    #[test]
    fn config_path_from_exec_start() {
        let show = "{ path=/usr/local/bin/gammity ; argv[]=/usr/local/bin/gammity run -c /etc/gammity/gammity.json ; ignore_errors=no }";
        assert_eq!(
            config_from_exec_start(show),
            Some(PathBuf::from("/etc/gammity/gammity.json"))
        );
        let long = "{ path=/x ; argv[]=/x run --config=/etc/g.json ; ignore_errors=no }";
        assert_eq!(
            config_from_exec_start(long),
            Some(PathBuf::from("/etc/g.json"))
        );
        assert_eq!(
            config_from_exec_start("{ path=/x ; argv[]=/x run ; }"),
            None
        );
        assert_eq!(config_from_exec_start(""), None);
    }

    #[tokio::test]
    async fn waits_until_the_probe_succeeds() {
        let calls = AtomicUsize::new(0);
        let result = wait_for_healthy(
            || {
                let n = calls.fetch_add(1, Ordering::SeqCst);
                async move {
                    if n < 3 {
                        Err("connection refused".to_owned())
                    } else {
                        Ok(())
                    }
                }
            },
            Duration::from_secs(5),
            Duration::from_millis(1),
            Duration::from_millis(1),
        )
        .await;
        assert_eq!(result, Ok(()));
        // Three failures, the first success and the check after the settle time.
        assert_eq!(calls.load(Ordering::SeqCst), 5);
    }

    #[tokio::test]
    async fn gives_up_with_the_last_error() {
        let result = wait_for_healthy(
            || async { Err("HTTP 503".to_owned()) },
            Duration::from_millis(20),
            Duration::from_millis(5),
            Duration::from_millis(1),
        )
        .await;
        let err = result.expect_err("never healthy");
        assert!(
            err.contains("not healthy within") && err.contains("HTTP 503"),
            "{err}"
        );
    }

    #[tokio::test]
    async fn a_crash_after_the_first_success_is_caught() {
        let calls = AtomicUsize::new(0);
        let result = wait_for_healthy(
            || {
                let n = calls.fetch_add(1, Ordering::SeqCst);
                async move {
                    if n == 0 {
                        Ok(())
                    } else {
                        Err("connection refused".to_owned())
                    }
                }
            },
            Duration::from_millis(20),
            Duration::from_millis(5),
            Duration::from_millis(1),
        )
        .await;
        assert!(result.expect_err("crashed").contains("not healthy within"));
    }
}
