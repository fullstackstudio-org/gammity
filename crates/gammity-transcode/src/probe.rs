//! The capability probe (AD-60, AD-64): what this node's ffmpeg and devices can really do.
//!
//! The probe reads `ffmpeg -version/-encoders/-decoders/-filters/-hwaccels`, discovers GPUs
//! (`nvidia-smi` and the render nodes under `/dev/dri`, vendor from sysfs) and runs one short
//! test graph (a few frames of a generated picture into the null muxer) for every device and
//! encoder combination, each with a timeout. A failing device or combination is recorded as such
//! and never hides the others; without ffmpeg, without a GPU or without `nvidia-smi` the probe
//! still reports what is present.
//!
//! For the hardware pipelines (task 13.5) it also runs, per device and hardware API, a decode
//! test for every source codec it can make a sample of (a few frames encoded in software, fed on
//! stdin, decoded on the device and downloaded) and a filter test for the device filters the
//! pipelines use (upload, filter, download). The selection only puts work on a device whose
//! tests did not fail.
//!
//! Everything here blocks (processes, files): callers run it through [`ProbeCache`], which uses
//! `spawn_blocking`, never on a stream worker thread.

use std::{
    ffi::OsString,
    io::Read,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::Arc,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use gammity_core::ffmpeg::find_executable;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

/// How long one probe command may run.
pub const COMMAND_TIMEOUT: Duration = Duration::from_secs(5);

/// Most bytes read from one probe command (the listings are a few tens of KiB).
const OUTPUT_LIMIT: u64 = 4 * 1024 * 1024;

/// Frame size of the test graphs: above the minimum of every hardware encoder.
const TEST_SIZE: &str = "640x360";

/// Where the probe looks.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProbeOptions {
    /// The ffmpeg executable, if one was found.
    pub ffmpeg: Option<PathBuf>,
    /// The `nvidia-smi` executable (a name is looked up in `PATH`).
    pub nvidia_smi: PathBuf,
    /// Directory with the DRM device nodes (`/dev/dri`).
    pub dri_dir: PathBuf,
    /// Directory with the DRM class entries in sysfs (`/sys/class/drm`).
    pub sysfs_drm: PathBuf,
    /// Timeout of every probe command.
    pub timeout: Duration,
}

impl ProbeOptions {
    /// Options for this machine: `settings.ffmpeg_path` (a path, a name in `PATH`, or `None`
    /// for `ffmpeg` in `PATH`) and the default device locations.
    #[must_use]
    pub fn detect(ffmpeg_path: Option<&str>) -> Self {
        Self {
            // The same detection as the preview decoder (`gammity_core::ffmpeg`).
            ffmpeg: gammity_core::ffmpeg::detect_ffmpeg(ffmpeg_path),
            nvidia_smi: find_executable("nvidia-smi")
                .unwrap_or_else(|| PathBuf::from("nvidia-smi")),
            dri_dir: PathBuf::from("/dev/dri"),
            sysfs_drm: PathBuf::from("/sys/class/drm"),
            timeout: COMMAND_TIMEOUT,
        }
    }
}

/// Kind of an ffmpeg codec entry.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum CodecKind {
    /// Video.
    Video,
    /// Audio.
    Audio,
    /// Subtitles.
    Subtitle,
    /// Anything else (data, attachments).
    Other,
}

/// One line of `ffmpeg -encoders` or `-decoders`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct CodecEntry {
    /// Name as `-c:v` takes it, for example `libx264` or `h264_nvenc`.
    pub name: String,
    /// Video, audio or subtitle.
    pub kind: CodecKind,
    /// ffmpeg's description.
    pub description: String,
}

/// What was found about ffmpeg itself.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct FfmpegInfo {
    /// The executable that was probed.
    pub path: Option<String>,
    /// Its version, for example `8.0.1`.
    pub version: Option<String>,
    /// Why ffmpeg could not be probed (not found, not running); everything below is then empty.
    pub error: Option<String>,
}

/// GPU vendor.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum GpuVendor {
    /// NVIDIA (NVENC, CUDA).
    Nvidia,
    /// Intel (QSV, VAAPI).
    Intel,
    /// AMD (VAAPI, AMF).
    Amd,
    /// Another or unknown vendor.
    Other,
}

/// A GPU the probe found.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct GpuDevice {
    /// Stable id: `nvidia:<index>` or the render node path.
    pub id: String,
    /// Vendor.
    pub vendor: GpuVendor,
    /// Model name, where known.
    pub name: Option<String>,
    /// NVIDIA device index.
    pub index: Option<u32>,
    /// DRM render node, for example `/dev/dri/renderD128`.
    pub render_node: Option<String>,
    /// Video memory in MiB, where known.
    pub memory_mb: Option<u64>,
    /// Kernel driver or driver version.
    pub driver: Option<String>,
    /// Where the entry comes from: `nvidia-smi` or `drm`.
    pub source: String,
    /// Remarks, for example why no test ran.
    pub note: Option<String>,
}

/// Hardware family of an encoder test.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum EncoderFamily {
    /// Software (`libx264` and friends).
    Software,
    /// NVIDIA NVENC.
    Nvenc,
    /// Intel Quick Sync.
    Qsv,
    /// VAAPI.
    Vaapi,
    /// AMD AMF.
    Amf,
}

impl EncoderFamily {
    fn suffix(self) -> &'static str {
        match self {
            Self::Software => "",
            Self::Nvenc => "_nvenc",
            Self::Qsv => "_qsv",
            Self::Vaapi => "_vaapi",
            Self::Amf => "_amf",
        }
    }
}

/// The result of one test graph: one encoder on one device.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct EncodeTest {
    /// `cpu`, `nvidia:<index>` or a render node path.
    pub device: String,
    /// Hardware family.
    pub family: EncoderFamily,
    /// Codec: `h264`, `hevc`, `mpeg2` or `av1`.
    pub codec: String,
    /// The ffmpeg encoder that was tested.
    pub encoder: String,
    /// Whether the encoder produced frames.
    pub ok: bool,
    /// What went wrong: the last line ffmpeg printed, or a timeout.
    pub error: Option<String>,
    /// Time the test took, in milliseconds.
    pub took_ms: u64,
}

/// Whether AV1 can be muxed into MPEG-TS (AD-64).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Av1TsMux {
    /// `supported`, `unsupported` or `untested` (no AV1 encoder to make test frames with).
    pub status: Av1TsStatus,
    /// The encoder that made the test frames.
    pub encoder: Option<String>,
    /// Why it is unsupported or untested.
    pub detail: Option<String>,
}

/// Outcome of the AV1-in-TS test.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Av1TsStatus {
    /// ffmpeg wrote a transport stream with AV1.
    Supported,
    /// ffmpeg refused or wrote nothing.
    Unsupported,
    /// No AV1 encoder is available to produce test frames.
    Untested,
}

/// The options one encoder or filter takes, from `ffmpeg -h encoder=<name>` or
/// `-h filter=<name>`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ComponentOptions {
    /// The encoder or filter name.
    pub name: String,
    /// Names of its options (`preset`, `cbr_padding`, `format`).
    pub options: Vec<String>,
}

/// The options of the encoders and filters whose option set differs between ffmpeg versions.
///
/// ffmpeg 4.4 (Ubuntu 22.04, the last build that still drives a Kepler GPU on the legacy 470
/// driver) lacks options that 8.x has: `scale_cuda` has no `format`, `h264_nvenc` has no
/// `cbr_padding`. The command builder asks [`Capabilities::encoder_takes`] and
/// [`Capabilities::filter_takes`] before it writes such an option.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct OptionProbe {
    /// Encoders that were probed (only those the build lists).
    pub encoders: Vec<ComponentOptions>,
    /// Filters that were probed (only those the build lists).
    pub filters: Vec<ComponentOptions>,
}

/// Encoders whose options are probed.
const PROBED_ENCODERS: [&str; 2] = ["h264_nvenc", "hevc_nvenc"];

/// Filters whose options are probed.
const PROBED_FILTERS: [&str; 1] = ["scale_cuda"];

/// Everything the probe found.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct Capabilities {
    /// When the probe ran, in milliseconds since the Unix epoch.
    pub probed_at_ms: u64,
    /// How long it took.
    pub took_ms: u64,
    /// ffmpeg.
    pub ffmpeg: FfmpegInfo,
    /// Encoders, as `ffmpeg -encoders` lists them.
    pub encoders: Vec<CodecEntry>,
    /// Decoders, as `ffmpeg -decoders` lists them.
    pub decoders: Vec<CodecEntry>,
    /// Filter names, as `ffmpeg -filters` lists them.
    pub filters: Vec<String>,
    /// Hardware acceleration methods, as `ffmpeg -hwaccels` lists them.
    pub hwaccels: Vec<String>,
    /// Options of the encoders and filters that differ between ffmpeg versions.
    #[serde(default)]
    pub options: OptionProbe,
    /// GPUs.
    pub devices: Vec<GpuDevice>,
    /// One test per device and encoder.
    pub tests: Vec<EncodeTest>,
    /// Decode and filter tests per device (task 13.5).
    #[serde(default)]
    pub device_tests: Vec<DeviceTest>,
    /// AV1 in MPEG-TS.
    pub av1_ts: Av1TsMux,
}

/// What a device test checked.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum DeviceTestKind {
    /// Decoding a source codec on the device, frames staying on the device.
    Decode,
    /// A device filter (upload, filter, download).
    Filter,
}

/// The result of one decode or filter test on a device.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct DeviceTest {
    /// `nvidia:<index>` or a render node path.
    pub device: String,
    /// The hardware API the test used: `nvenc` stands for CUDA, `qsv` and `vaapi` for theirs.
    pub family: EncoderFamily,
    /// Decode or filter.
    pub kind: DeviceTestKind,
    /// The codec (`h264`, `hevc`, `mpeg2`) or the filter (`scale_cuda`, `vpp_qsv`, ...).
    pub name: String,
    /// Whether the graph ran.
    pub ok: bool,
    /// What went wrong: the last line ffmpeg printed, or a timeout.
    pub error: Option<String>,
    /// Time the test took, in milliseconds.
    pub took_ms: u64,
}

impl Capabilities {
    /// Whether `encoder` is listed by ffmpeg.
    #[must_use]
    pub fn has_encoder(&self, encoder: &str) -> bool {
        self.encoders.iter().any(|e| e.name == encoder)
    }

    /// Whether the test of `encoder` on `device` (`cpu`, `nvidia:0`, a render node) passed.
    #[must_use]
    pub fn encoder_works(&self, device: &str, encoder: &str) -> bool {
        self.tests
            .iter()
            .any(|t| t.device == device && t.encoder == encoder && t.ok)
    }

    /// Whether ffmpeg lists the filter.
    #[must_use]
    pub fn has_filter(&self, filter: &str) -> bool {
        self.filters.iter().any(|f| f == filter)
    }

    /// Whether `encoder` takes the option `option`. An encoder whose options were not probed
    /// (not listed, `-h` failed, a test capability set) is assumed to take it: the builder
    /// writes the options of a current ffmpeg and leaves one out only when the probe saw that
    /// the build lacks it.
    #[must_use]
    pub fn encoder_takes(&self, encoder: &str, option: &str) -> bool {
        takes(&self.options.encoders, encoder, option)
    }

    /// Whether `filter` takes the option `option` (assumed when the filter was not probed, see
    /// [`Capabilities::encoder_takes`]).
    #[must_use]
    pub fn filter_takes(&self, filter: &str, option: &str) -> bool {
        takes(&self.options.filters, filter, option)
    }

    /// The version of ffmpeg as `(major, minor)`, if `ffmpeg -version` gave a release number
    /// (git builds report `N-...` or `git-...` and give `None`).
    #[must_use]
    pub fn ffmpeg_version(&self) -> Option<(u32, u32)> {
        parse_release(self.ffmpeg.version.as_deref()?)
    }

    /// Whether ffmpeg lists the decoder.
    #[must_use]
    pub fn has_decoder(&self, decoder: &str) -> bool {
        self.decoders.iter().any(|d| d.name == decoder)
    }

    /// The decode or filter test of `name` on `device` through `family`, if one ran.
    #[must_use]
    pub fn device_test(
        &self,
        device: &str,
        family: EncoderFamily,
        kind: DeviceTestKind,
        name: &str,
    ) -> Option<&DeviceTest> {
        self.device_tests
            .iter()
            .find(|t| t.device == device && t.family == family && t.kind == kind && t.name == name)
    }

    /// Whether any device runs the encoders of `codec` in `family`.
    #[must_use]
    pub fn codec_works(&self, family: EncoderFamily, codec: &str) -> bool {
        self.tests
            .iter()
            .any(|t| t.family == family && t.codec == codec && t.ok)
    }
}

fn takes(list: &[ComponentOptions], name: &str, option: &str) -> bool {
    list.iter()
        .find(|c| c.name == name)
        .is_none_or(|c| c.options.iter().any(|o| o == option))
}

/// `(major, minor)` of a release number such as `4.4.2-0ubuntu0.22.04.1` or `8.0.1`.
#[must_use]
pub fn parse_release(version: &str) -> Option<(u32, u32)> {
    let mut parts = version.split(['.', '-']);
    let major = parts.next()?.parse().ok()?;
    let minor = parts.next().and_then(|m| m.parse().ok()).unwrap_or(0);
    Some((major, minor))
}

/// Runs the whole probe. Blocks; see the module docs.
#[must_use]
pub fn probe(opts: &ProbeOptions) -> Capabilities {
    let started = Instant::now();
    let probed_at_ms = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX));

    let devices = discover_devices(opts);
    let mut notes = Vec::new();
    let mut caps = Capabilities {
        probed_at_ms,
        took_ms: 0,
        ffmpeg: FfmpegInfo {
            path: opts.ffmpeg.as_ref().map(|p| p.display().to_string()),
            version: None,
            error: None,
        },
        encoders: Vec::new(),
        decoders: Vec::new(),
        filters: Vec::new(),
        hwaccels: Vec::new(),
        options: OptionProbe::default(),
        devices: Vec::new(),
        tests: Vec::new(),
        device_tests: Vec::new(),
        av1_ts: Av1TsMux {
            status: Av1TsStatus::Untested,
            encoder: None,
            detail: Some("ffmpeg is not available".into()),
        },
    };

    match &opts.ffmpeg {
        None => {
            caps.ffmpeg.error = Some("ffmpeg was not found (settings.ffmpeg_path or PATH)".into());
        }
        Some(ffmpeg) => match run_text(ffmpeg, &["-hide_banner", "-version"], opts.timeout) {
            Err(e) => caps.ffmpeg.error = Some(format!("cannot run ffmpeg: {e}")),
            Ok(text) => {
                caps.ffmpeg.version = parse_version(&text);
                caps.encoders = list(ffmpeg, "-encoders", opts.timeout, parse_codecs, &mut notes);
                caps.decoders = list(ffmpeg, "-decoders", opts.timeout, parse_codecs, &mut notes);
                caps.filters = list(ffmpeg, "-filters", opts.timeout, parse_filters, &mut notes);
                caps.hwaccels = list(
                    ffmpeg,
                    "-hwaccels",
                    opts.timeout,
                    parse_hwaccels,
                    &mut notes,
                );
                caps.options = probe_options(ffmpeg, &caps, opts.timeout);
                caps.tests = run_tests(ffmpeg, &caps.encoders, &devices, opts.timeout);
                caps.device_tests = run_device_tests(ffmpeg, &caps, &devices, opts.timeout);
                caps.av1_ts = test_av1_ts(ffmpeg, &caps.encoders, opts.timeout);
            }
        },
    }
    caps.devices = devices;
    caps.took_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
    for note in notes {
        tracing::warn!("transcoding probe: {note}");
    }
    caps
}

/// Reads the options of the encoders and filters in [`PROBED_ENCODERS`] and
/// [`PROBED_FILTERS`] that the build lists. A failing `-h` leaves the component out (its
/// options are then assumed, see [`Capabilities::encoder_takes`]).
fn probe_options(ffmpeg: &Path, caps: &Capabilities, timeout: Duration) -> OptionProbe {
    let read = |kind: &str, name: &str| {
        let arg = format!("{kind}={name}");
        let text = run_text(ffmpeg, &["-hide_banner", "-h", &arg], timeout).ok()?;
        let options = parse_options(&text);
        // A listing without any option is not a listing (the component may not exist).
        (!options.is_empty()).then(|| ComponentOptions {
            name: name.to_owned(),
            options,
        })
    };
    OptionProbe {
        encoders: PROBED_ENCODERS
            .iter()
            .filter(|e| caps.has_encoder(e))
            .filter_map(|e| read("encoder", e))
            .collect(),
        filters: PROBED_FILTERS
            .iter()
            .filter(|f| caps.has_filter(f))
            .filter_map(|f| read("filter", f))
            .collect(),
    }
}

/// The option names in the output of `ffmpeg -h encoder=<name>` or `-h filter=<name>`: lines
/// that start with two to four spaces (ffmpeg 4.4 indents filter options by two, 8.x by
/// three), then the name (encoders print a leading `-`, filters do not) and a `<type>`. The
/// constants of an enum option (five spaces, no `<type>`) and the filter's description line
/// (no `<type>`) do not match.
#[must_use]
pub fn parse_options(text: &str) -> Vec<String> {
    let mut names = Vec::new();
    for line in text.lines() {
        let indent = line.len() - line.trim_start_matches(' ').len();
        if !(2..=4).contains(&indent) {
            continue;
        }
        let rest = &line[indent..];
        let mut words = rest.split_whitespace();
        let (Some(name), Some(ty)) = (words.next(), words.next()) else {
            continue;
        };
        if ty.starts_with('<') && ty.ends_with('>') {
            names.push(name.trim_start_matches('-').to_owned());
        }
    }
    names.sort();
    names.dedup();
    names
}

/// Runs one listing command; a failure leaves the list empty and is logged by the caller.
fn list<T>(
    ffmpeg: &Path,
    flag: &str,
    timeout: Duration,
    parse: fn(&str) -> Vec<T>,
    notes: &mut Vec<String>,
) -> Vec<T> {
    match run_text(ffmpeg, &["-hide_banner", flag], timeout) {
        Ok(text) => parse(&text),
        Err(e) => {
            notes.push(format!("ffmpeg {flag} failed: {e}"));
            Vec::new()
        }
    }
}

/// What can go wrong running a probe command.
#[derive(Debug, thiserror::Error)]
pub enum RunError {
    /// The process could not be started.
    #[error("cannot start {0}: {1}")]
    Spawn(String, std::io::Error),
    /// The process ran longer than the timeout and was killed.
    #[error("timed out after {0} s")]
    Timeout(u64),
    /// The process exited with an error.
    #[error("{0}")]
    Failed(String),
}

/// The output of a finished probe command.
pub(crate) struct Finished {
    pub(crate) success: bool,
    pub(crate) stdout: Vec<u8>,
    pub(crate) stderr: Vec<u8>,
}

/// Runs `program args` without a shell: no stdin, both output pipes read to a limit, killed
/// after `timeout`.
pub(crate) fn run(
    program: &Path,
    args: &[OsString],
    timeout: Duration,
) -> Result<Finished, RunError> {
    run_with_input(program, args, None, timeout)
}

/// [`run`] with `input` written to the process's stdin (then closed) on its own thread.
fn run_with_input(
    program: &Path,
    args: &[OsString],
    input: Option<Arc<Vec<u8>>>,
    timeout: Duration,
) -> Result<Finished, RunError> {
    let name = program.display().to_string();
    let spawn = || {
        Command::new(program)
            .args(args)
            .stdin(if input.is_some() {
                Stdio::piped()
            } else {
                Stdio::null()
            })
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
    };
    // `ETXTBSY`: the executable was just written and another thread's fork still holds it open
    // for writing; it clears within milliseconds.
    let mut attempt = 0;
    let mut child = loop {
        match spawn() {
            Err(e) if e.kind() == std::io::ErrorKind::ExecutableFileBusy && attempt < 5 => {
                attempt += 1;
                std::thread::sleep(Duration::from_millis(20));
            }
            other => break other.map_err(|e| RunError::Spawn(name, e))?,
        }
    };
    if let (Some(input), Some(mut stdin)) = (input, child.stdin.take()) {
        // A process that stops reading ends the writer with a broken pipe; it is not joined.
        std::thread::spawn(move || {
            use std::io::Write;
            let _ = stdin.write_all(&input);
        });
    }
    let out = spawn_reader(child.stdout.take());
    let err = spawn_reader(child.stderr.take());
    let deadline = Instant::now() + timeout;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status,
            Ok(None) if Instant::now() >= deadline => {
                let _ = child.kill();
                let _ = child.wait();
                // The reader threads end when the pipes close; they are not joined so a
                // grandchild holding a pipe cannot delay the probe.
                return Err(RunError::Timeout(timeout.as_secs().max(1)));
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(10)),
            Err(e) => return Err(RunError::Failed(e.to_string())),
        }
    };
    Ok(Finished {
        success: status.success(),
        stdout: out.join().unwrap_or_default(),
        stderr: err.join().unwrap_or_default(),
    })
}

/// Reads a pipe to the end (up to [`OUTPUT_LIMIT`]) on its own thread.
fn spawn_reader<R: Read + Send + 'static>(pipe: Option<R>) -> std::thread::JoinHandle<Vec<u8>> {
    std::thread::spawn(move || {
        let mut buf = Vec::new();
        if let Some(pipe) = pipe {
            let _ = pipe.take(OUTPUT_LIMIT).read_to_end(&mut buf);
        }
        buf
    })
}

/// Runs a command that must succeed and returns its stdout as text.
fn run_text(program: &Path, args: &[&str], timeout: Duration) -> Result<String, RunError> {
    let args: Vec<OsString> = args.iter().map(OsString::from).collect();
    let done = run(program, &args, timeout)?;
    if !done.success {
        return Err(RunError::Failed(last_line(
            &done.stderr,
            "the command failed",
        )));
    }
    Ok(String::from_utf8_lossy(&done.stdout).into_owned())
}

/// The last non-empty line of `bytes`, shortened.
fn last_line(bytes: &[u8], fallback: &str) -> String {
    let text = String::from_utf8_lossy(bytes);
    let line = text
        .lines()
        .rev()
        .map(str::trim)
        .find(|l| !l.is_empty())
        .unwrap_or(fallback);
    line.chars().take(200).collect()
}

/// The line of a failed test graph that names the cause: the first line ffmpeg's error
/// patterns recognise (a device that cannot be opened, a missing encoder), else the last line.
/// ffmpeg often ends with a generic line (`Error parsing global options`) after the real one.
fn reason_line(bytes: &[u8], fallback: &str) -> String {
    let text = String::from_utf8_lossy(bytes);
    match text
        .lines()
        .map(str::trim)
        .find(|l| crate::worker::is_permanent_error(l))
    {
        Some(line) => line.chars().take(200).collect(),
        None => last_line(bytes, fallback),
    }
}

/// The version in the first line of `ffmpeg -version`.
#[must_use]
pub fn parse_version(text: &str) -> Option<String> {
    let line = text.lines().next()?;
    let mut words = line.split_whitespace();
    words.find(|w| *w == "version")?;
    words.next().map(str::to_owned)
}

/// The entries of `ffmpeg -encoders` or `-decoders`: the lines below the `------` rule, each
/// `<six flags> <name> <description>`.
#[must_use]
pub fn parse_codecs(text: &str) -> Vec<CodecEntry> {
    let mut lines = text
        .lines()
        .skip_while(|l| !l.trim_start().starts_with("------"));
    lines.next();
    lines
        .filter_map(|line| {
            let mut parts = line.split_whitespace();
            let flags = parts.next()?;
            let name = parts.next()?;
            if flags.len() != 6 || name == "=" {
                return None;
            }
            let kind = match flags.as_bytes()[0] {
                b'V' => CodecKind::Video,
                b'A' => CodecKind::Audio,
                b'S' => CodecKind::Subtitle,
                _ => CodecKind::Other,
            };
            let description = parts.collect::<Vec<_>>().join(" ");
            Some(CodecEntry {
                name: name.to_owned(),
                kind,
                description,
            })
        })
        .collect()
}

/// The filter names of `ffmpeg -filters`: lines `<flags> <name> <in>-><out> <description>`.
///
/// Builds differ: three flag columns (`TSC`) up to ffmpeg 8, two (`TS`) from ffmpeg 9, and some
/// builds print no `------` rule under the legend. A filter line is therefore recognised by
/// its shape (flags, name, and an `in->out` signature), not by its position; the legend lines
/// (`T.. = Timeline support`) have no signature.
#[must_use]
pub fn parse_filters(text: &str) -> Vec<String> {
    text.lines()
        .filter_map(|line| {
            let mut parts = line.split_whitespace();
            let flags = parts.next()?;
            let name = parts.next()?;
            let io = parts.next()?;
            let is_flags = (2..=3).contains(&flags.len())
                && flags
                    .bytes()
                    .all(|b| matches!(b, b'.' | b'T' | b'S' | b'C'));
            (is_flags && io.contains("->")).then(|| name.to_owned())
        })
        .collect()
}

/// The methods of `ffmpeg -hwaccels`: one per line below the heading.
#[must_use]
pub fn parse_hwaccels(text: &str) -> Vec<String> {
    text.lines()
        .skip_while(|l| !l.trim_start().starts_with("Hardware acceleration methods"))
        .skip(1)
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .map(str::to_owned)
        .collect()
}

/// The rows of `nvidia-smi --query-gpu=index,name,memory.total,driver_version
/// --format=csv,noheader,nounits`.
#[must_use]
pub fn parse_nvidia_smi(text: &str) -> Vec<GpuDevice> {
    text.lines()
        .filter_map(|line| {
            let mut cols = line.splitn(4, ',').map(str::trim);
            let index: u32 = cols.next()?.parse().ok()?;
            let name = cols.next()?.to_owned();
            let memory_mb = cols.next().and_then(|m| m.parse().ok());
            let driver = cols.next().filter(|d| !d.is_empty()).map(str::to_owned);
            Some(GpuDevice {
                id: format!("nvidia:{index}"),
                vendor: GpuVendor::Nvidia,
                name: Some(name),
                index: Some(index),
                render_node: None,
                memory_mb,
                driver,
                source: "nvidia-smi".into(),
                note: None,
            })
        })
        .collect()
}

/// Reads a one-line sysfs file.
fn read_trimmed(path: &Path) -> Option<String> {
    std::fs::read_to_string(path)
        .ok()
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
}

/// The DRM render nodes below `opts.dri_dir`, with vendor and driver from sysfs.
fn render_nodes(opts: &ProbeOptions) -> Vec<GpuDevice> {
    let Ok(entries) = std::fs::read_dir(&opts.dri_dir) else {
        return Vec::new();
    };
    let mut names: Vec<String> = entries
        .filter_map(|e| e.ok()?.file_name().into_string().ok())
        .filter(|n| n.starts_with("renderD") && n[7..].bytes().all(|b| b.is_ascii_digit()))
        .collect();
    names.sort();
    names
        .into_iter()
        .map(|name| {
            let device_dir = opts.sysfs_drm.join(&name).join("device");
            let vendor = match read_trimmed(&device_dir.join("vendor")).as_deref() {
                Some("0x10de") => GpuVendor::Nvidia,
                Some("0x8086") => GpuVendor::Intel,
                Some("0x1002" | "0x1022") => GpuVendor::Amd,
                _ => GpuVendor::Other,
            };
            let driver = std::fs::read_link(device_dir.join("driver"))
                .ok()
                .and_then(|p| p.file_name().map(|n| n.to_string_lossy().into_owned()));
            let pci_id = read_trimmed(&device_dir.join("device"));
            let node = opts.dri_dir.join(&name).display().to_string();
            GpuDevice {
                id: node.clone(),
                vendor,
                name: pci_id.map(|id| format!("PCI device {id}")),
                index: None,
                render_node: Some(node),
                memory_mb: None,
                driver,
                source: "drm".into(),
                note: None,
            }
        })
        .collect()
}

/// NVIDIA GPUs from `nvidia-smi` plus the render nodes of the other vendors.
fn discover_devices(opts: &ProbeOptions) -> Vec<GpuDevice> {
    let smi_args: Vec<OsString> = [
        "--query-gpu=index,name,memory.total,driver_version",
        "--format=csv,noheader,nounits",
    ]
    .iter()
    .map(OsString::from)
    .collect();
    let mut devices = match run(&opts.nvidia_smi, &smi_args, opts.timeout) {
        Ok(done) if done.success => parse_nvidia_smi(&String::from_utf8_lossy(&done.stdout)),
        _ => Vec::new(),
    };
    let have_smi = !devices.is_empty();
    for mut node in render_nodes(opts) {
        if node.vendor == GpuVendor::Nvidia {
            // The same card as an nvidia-smi entry; without nvidia-smi it is listed but not
            // tested, because the CUDA index of a render node is not known.
            if have_smi {
                continue;
            }
            node.note = Some("nvidia-smi is not available: NVENC was not tested".into());
        }
        devices.push(node);
    }
    devices
}

/// One planned test.
struct Plan {
    device: String,
    family: EncoderFamily,
    codec: &'static str,
    encoder: String,
    args: Vec<OsString>,
}

const CODECS: [(&str, &str); 4] = [
    ("h264", "libx264"),
    ("hevc", "libx265"),
    ("mpeg2", "mpeg2video"),
    ("av1", "libsvtav1"),
];

/// The software AV1 encoders, in the order they are preferred.
const AV1_SOFTWARE: [&str; 3] = ["libsvtav1", "libaom-av1", "librav1e"];

fn os(args: &[&str]) -> Vec<OsString> {
    args.iter().map(OsString::from).collect()
}

/// The arguments every test graph starts with: a few frames of a generated picture.
fn test_input() -> Vec<OsString> {
    os(&[
        "-hide_banner",
        "-nostdin",
        "-loglevel",
        "error",
        "-f",
        "lavfi",
        "-i",
        &format!("color=c=black:s={TEST_SIZE}:r=25"),
        "-frames:v",
        "5",
        "-an",
    ])
}

fn plans_for(devices: &[GpuDevice], encoders: &[CodecEntry]) -> Vec<Plan> {
    let has = |name: &str| encoders.iter().any(|e| e.name == name);
    let mut plans = Vec::new();
    // Software encoders: one per codec that the build has (AV1: each of the known encoders).
    for (codec, default) in CODECS {
        let names: Vec<&str> = if codec == "av1" {
            AV1_SOFTWARE.to_vec()
        } else {
            vec![default]
        };
        for name in names.into_iter().filter(|n| has(n)) {
            let mut args = test_input();
            args.extend(os(&["-c:v", name, "-f", "null", "-"]));
            plans.push(Plan {
                device: "cpu".into(),
                family: EncoderFamily::Software,
                codec,
                encoder: name.to_owned(),
                args,
            });
        }
    }
    for device in devices {
        for codec in ["h264", "hevc", "mpeg2", "av1"] {
            let candidates: &[EncoderFamily] = match device.vendor {
                GpuVendor::Nvidia => &[EncoderFamily::Nvenc],
                GpuVendor::Intel => &[EncoderFamily::Qsv, EncoderFamily::Vaapi],
                GpuVendor::Amd => &[EncoderFamily::Vaapi, EncoderFamily::Amf],
                GpuVendor::Other => &[EncoderFamily::Vaapi],
            };
            for &family in candidates {
                let encoder = format!("{codec}{}", family.suffix());
                if !has(&encoder) {
                    continue;
                }
                let mut args = test_input();
                match (family, device.index, device.render_node.as_deref()) {
                    (EncoderFamily::Nvenc, Some(index), _) => {
                        args.extend(os(&["-c:v", &encoder, "-gpu", &index.to_string()]));
                    }
                    (EncoderFamily::Vaapi, _, Some(node)) => {
                        args.extend(os(&["-vaapi_device", node, "-vf", "format=nv12,hwupload"]));
                        args.extend(os(&["-c:v", &encoder]));
                    }
                    (EncoderFamily::Qsv, _, Some(node)) => {
                        let va = format!("vaapi=va:{node}");
                        args.extend(os(&[
                            "-init_hw_device",
                            &va,
                            "-init_hw_device",
                            "qsv=qs@va",
                            "-filter_hw_device",
                            "qs",
                            "-vf",
                            "format=nv12,hwupload=extra_hw_frames=64",
                            "-c:v",
                            &encoder,
                        ]));
                    }
                    (EncoderFamily::Amf, _, _) => args.extend(os(&["-c:v", &encoder])),
                    // A combination without the handle it needs (for example NVENC on a DRM
                    // node of unknown index) is not tested.
                    _ => continue,
                }
                args.extend(os(&["-f", "null", "-"]));
                plans.push(Plan {
                    device: device.id.clone(),
                    family,
                    codec,
                    encoder,
                    args,
                });
            }
        }
    }
    plans
}

/// Runs the test graph of every device and encoder; devices run in parallel, the tests of one
/// device one after the other.
fn run_tests(
    ffmpeg: &Path,
    encoders: &[CodecEntry],
    devices: &[GpuDevice],
    timeout: Duration,
) -> Vec<EncodeTest> {
    let plans = plans_for(devices, encoders);
    let mut groups: Vec<(String, Vec<Plan>)> = Vec::new();
    for plan in plans {
        match groups.iter_mut().find(|(d, _)| *d == plan.device) {
            Some((_, list)) => list.push(plan),
            None => groups.push((plan.device.clone(), vec![plan])),
        }
    }
    let results: Vec<Vec<EncodeTest>> = std::thread::scope(|scope| {
        let handles: Vec<_> = groups
            .into_iter()
            .map(|(_, plans)| {
                scope.spawn(move || {
                    plans
                        .into_iter()
                        .map(|plan| run_plan(ffmpeg, plan, timeout))
                        .collect::<Vec<_>>()
                })
            })
            .collect();
        handles
            .into_iter()
            .map(|h| h.join().unwrap_or_default())
            .collect()
    });
    results.into_iter().flatten().collect()
}

fn run_plan(ffmpeg: &Path, plan: Plan, timeout: Duration) -> EncodeTest {
    let started = Instant::now();
    let outcome = match run(ffmpeg, &plan.args, timeout) {
        Ok(done) if done.success => Ok(()),
        Ok(done) => Err(reason_line(&done.stderr, "ffmpeg failed")),
        Err(e) => Err(e.to_string()),
    };
    EncodeTest {
        device: plan.device,
        family: plan.family,
        codec: plan.codec.to_owned(),
        encoder: plan.encoder,
        ok: outcome.is_ok(),
        error: outcome.err(),
        took_ms: u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX),
    }
}

/// The hardware APIs the pipelines (task 13.5) use.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum HwApi {
    /// CUDA (NVDEC, CUDA filters, NVENC).
    Cuda,
    /// Intel Quick Sync, initialised on top of VAAPI.
    Qsv,
    /// VAAPI.
    Vaapi,
}

impl HwApi {
    /// The encoder family the API belongs to, as the tests record it.
    pub(crate) fn family(self) -> EncoderFamily {
        match self {
            Self::Cuda => EncoderFamily::Nvenc,
            Self::Qsv => EncoderFamily::Qsv,
            Self::Vaapi => EncoderFamily::Vaapi,
        }
    }

    /// The `-hwaccel` and `-hwaccel_output_format` value.
    pub(crate) fn hwaccel(self) -> &'static str {
        match self {
            Self::Cuda => "cuda",
            Self::Qsv => "qsv",
            Self::Vaapi => "vaapi",
        }
    }

    /// The upload filter (QSV needs a fixed pool).
    pub(crate) fn upload(self) -> &'static str {
        match self {
            Self::Qsv => "hwupload=extra_hw_frames=64",
            Self::Cuda | Self::Vaapi => "hwupload",
        }
    }
}

/// The handle of a device as the hardware APIs take it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum DeviceHandle<'a> {
    /// A CUDA device index.
    Index(u32),
    /// A DRM render node.
    Node(&'a str),
}

/// The options that create the device `hw` (for QSV on top of the VAAPI device `va`) and make
/// it the device of the filter graph; `None` when the API cannot use the handle. The builder
/// emits exactly these, so a passing probe test means the same initialisation works in the
/// worker.
pub(crate) fn hw_device_args(api: HwApi, device: DeviceHandle<'_>) -> Option<Vec<String>> {
    let mut args: Vec<String> = match (api, device) {
        (HwApi::Cuda, DeviceHandle::Index(i)) => {
            vec!["-init_hw_device".into(), format!("cuda=hw:{i}")]
        }
        (HwApi::Vaapi, DeviceHandle::Node(node)) => {
            vec!["-init_hw_device".into(), format!("vaapi=hw:{node}")]
        }
        (HwApi::Qsv, DeviceHandle::Node(node)) => vec![
            "-init_hw_device".into(),
            format!("vaapi=va:{node}"),
            "-init_hw_device".into(),
            "qsv=hw@va".into(),
        ],
        _ => return None,
    };
    args.extend(["-filter_hw_device".into(), "hw".into()]);
    Some(args)
}

/// The QSV decoder of a source codec (`h264`, `hevc`, `mpeg2`).
pub(crate) fn qsv_decoder(codec: &str) -> Option<&'static str> {
    match codec {
        "h264" => Some("h264_qsv"),
        "hevc" => Some("hevc_qsv"),
        "mpeg2" => Some("mpeg2_qsv"),
        _ => None,
    }
}

/// Options that decode the input on the device `hw`, frames staying on the device.
pub(crate) fn hw_decode_args(api: HwApi, codec: Option<&str>) -> Vec<String> {
    let mut args: Vec<String> = [
        "-hwaccel",
        api.hwaccel(),
        "-hwaccel_device",
        "hw",
        "-hwaccel_output_format",
        api.hwaccel(),
    ]
    .map(String::from)
    .to_vec();
    if api != HwApi::Cuda {
        // VAAPI and QSV decoders have fixed surface pools; leave room for the filters, the
        // split and the encoders' look-ahead.
        args.extend(["-extra_hw_frames".into(), "16".into()]);
    }
    if api == HwApi::Qsv
        && let Some(decoder) = codec.and_then(qsv_decoder)
    {
        args.extend(["-c:v".into(), decoder.into()]);
    }
    args
}

/// The source codecs a decode test covers and the software encoder that makes the sample.
const DECODE_SAMPLES: [(&str, &str); 3] = [
    ("h264", "libx264"),
    ("hevc", "libx265"),
    ("mpeg2", "mpeg2video"),
];

/// The device filters the pipelines use, per API, with the graph that tests each (between the
/// upload and the download).
fn filter_checks(api: HwApi, caps: &Capabilities) -> Vec<(&'static str, String)> {
    let fixed = |list: &[(&'static str, &str)]| {
        list.iter()
            .map(|(name, graph)| (*name, (*graph).to_owned()))
            .collect()
    };
    match api {
        HwApi::Cuda => {
            // ffmpeg 4.4's `scale_cuda` cannot convert the pixel format (no `format` option):
            // the test then checks what the builder will write.
            let scale = if caps.filter_takes("scale_cuda", "format") {
                "scale_cuda=w=320:h=180:format=nv12"
            } else {
                "scale_cuda=w=320:h=180"
            };
            let mut list: Vec<(&'static str, String)> = fixed(&[
                ("bwdif_cuda", "bwdif_cuda=deint=all"),
                ("yadif_cuda", "yadif_cuda=deint=all"),
                ("pad_cuda", "pad_cuda=w=704:h=396:x=32:y=18"),
            ]);
            list.insert(0, ("scale_cuda", scale.to_owned()));
            list
        }
        HwApi::Vaapi => fixed(&[
            ("scale_vaapi", "scale_vaapi=w=320:h=180:format=nv12"),
            ("deinterlace_vaapi", "deinterlace_vaapi"),
            ("pad_vaapi", "pad_vaapi=w=704:h=396:x=32:y=18"),
        ]),
        HwApi::Qsv => fixed(&[
            ("vpp_qsv", "vpp_qsv=w=320:h=180:format=nv12"),
            (
                "hwmap",
                "hwmap=derive_device=vaapi,scale_vaapi=w=320:h=180:format=nv12,hwmap=derive_device=qsv,format=qsv",
            ),
        ]),
    }
}

/// The hardware APIs worth testing on a device.
fn apis_for(device: &GpuDevice) -> Vec<(HwApi, DeviceHandle<'_>)> {
    match (device.vendor, device.index, device.render_node.as_deref()) {
        (GpuVendor::Nvidia, Some(i), _) => vec![(HwApi::Cuda, DeviceHandle::Index(i))],
        (GpuVendor::Intel, _, Some(node)) => vec![
            (HwApi::Qsv, DeviceHandle::Node(node)),
            (HwApi::Vaapi, DeviceHandle::Node(node)),
        ],
        (GpuVendor::Amd | GpuVendor::Other, _, Some(node)) => {
            vec![(HwApi::Vaapi, DeviceHandle::Node(node))]
        }
        _ => Vec::new(),
    }
}

/// One planned decode or filter test.
struct DevicePlan {
    device: String,
    family: EncoderFamily,
    kind: DeviceTestKind,
    name: String,
    args: Vec<OsString>,
    input: Option<Arc<Vec<u8>>>,
}

/// A few frames of each codec the build can encode in software, as MPEG-TS.
fn make_samples(
    ffmpeg: &Path,
    caps: &Capabilities,
    timeout: Duration,
) -> Vec<(&'static str, Arc<Vec<u8>>)> {
    DECODE_SAMPLES
        .iter()
        .filter(|(_, encoder)| caps.has_encoder(encoder))
        .filter_map(|(codec, encoder)| {
            let mut args = test_input();
            args.extend(os(&["-c:v", encoder, "-f", "mpegts", "pipe:1"]));
            match run(ffmpeg, &args, timeout) {
                Ok(done) if done.success && done.stdout.first() == Some(&0x47) => {
                    Some((*codec, Arc::new(done.stdout)))
                }
                _ => None,
            }
        })
        .collect()
}

fn device_plans(
    devices: &[GpuDevice],
    caps: &Capabilities,
    samples: &[(&'static str, Arc<Vec<u8>>)],
) -> Vec<DevicePlan> {
    let mut plans = Vec::new();
    for device in devices {
        for (api, handle) in apis_for(device) {
            let Some(init) = hw_device_args(api, handle) else {
                continue;
            };
            let base = || {
                let mut args = os(&["-hide_banner", "-nostdin", "-loglevel", "error"]);
                args.extend(init.iter().map(OsString::from));
                args
            };
            for (codec, sample) in samples {
                if api == HwApi::Qsv && !qsv_decoder(codec).is_some_and(|d| caps.has_decoder(d)) {
                    continue;
                }
                let mut args = base();
                args.extend(hw_decode_args(api, Some(codec)).iter().map(OsString::from));
                // The download fails on software frames, so a decoder that silently fell back
                // to the CPU does not pass.
                args.extend(os(&[
                    "-f",
                    "mpegts",
                    "-i",
                    "pipe:0",
                    "-vf",
                    "hwdownload,format=nv12",
                    "-f",
                    "null",
                    "-",
                ]));
                plans.push(DevicePlan {
                    device: device.id.clone(),
                    family: api.family(),
                    kind: DeviceTestKind::Decode,
                    name: (*codec).to_owned(),
                    args,
                    input: Some(Arc::clone(sample)),
                });
            }
            for (filter, graph) in filter_checks(api, caps) {
                if !caps.has_filter(filter) {
                    continue;
                }
                let mut args = base();
                // The generated picture, without the leading log options.
                args.extend(test_input().into_iter().skip(4));
                let vf = format!(
                    "format=nv12,{},{graph},hwdownload,format=nv12",
                    api.upload()
                );
                args.extend(os(&["-vf", &vf, "-f", "null", "-"]));
                plans.push(DevicePlan {
                    device: device.id.clone(),
                    family: api.family(),
                    kind: DeviceTestKind::Filter,
                    name: filter.to_owned(),
                    args,
                    input: None,
                });
            }
        }
    }
    plans
}

/// How many times longer a CUDA device test may take the second time it runs after it timed
/// out. The first use of a CUDA filter on a GPU compiles its kernels for the architecture
/// (PTX JIT, about 7 s for `scale_cuda` on a GTX 1080 Ti) and caches them in
/// `~/.nv/ComputeCache`; that is far above the normal timeout once, and never again.
const CUDA_COLD_START_FACTOR: u32 = 6;

fn run_device_plan(ffmpeg: &Path, plan: DevicePlan, timeout: Duration) -> DeviceTest {
    let started = Instant::now();
    let mut result = run_with_input(ffmpeg, &plan.args, plan.input.clone(), timeout);
    if plan.family == EncoderFamily::Nvenc && matches!(result, Err(RunError::Timeout(_))) {
        result = run_with_input(
            ffmpeg,
            &plan.args,
            plan.input.clone(),
            timeout * CUDA_COLD_START_FACTOR,
        );
    }
    let outcome = match result {
        Ok(done) if done.success => Ok(()),
        Ok(done) => Err(reason_line(&done.stderr, "ffmpeg failed")),
        Err(e) => Err(e.to_string()),
    };
    DeviceTest {
        device: plan.device,
        family: plan.family,
        kind: plan.kind,
        name: plan.name,
        ok: outcome.is_ok(),
        error: outcome.err(),
        took_ms: u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX),
    }
}

/// Runs the decode and filter tests; devices in parallel, the tests of one device in turn.
fn run_device_tests(
    ffmpeg: &Path,
    caps: &Capabilities,
    devices: &[GpuDevice],
    timeout: Duration,
) -> Vec<DeviceTest> {
    if devices.is_empty() {
        return Vec::new();
    }
    let samples = make_samples(ffmpeg, caps, timeout);
    let mut groups: Vec<(String, Vec<DevicePlan>)> = Vec::new();
    for plan in device_plans(devices, caps, &samples) {
        match groups.iter_mut().find(|(d, _)| *d == plan.device) {
            Some((_, list)) => list.push(plan),
            None => groups.push((plan.device.clone(), vec![plan])),
        }
    }
    let results: Vec<Vec<DeviceTest>> = std::thread::scope(|scope| {
        let handles: Vec<_> = groups
            .into_iter()
            .map(|(_, plans)| {
                scope.spawn(move || {
                    plans
                        .into_iter()
                        .map(|plan| run_device_plan(ffmpeg, plan, timeout))
                        .collect::<Vec<_>>()
                })
            })
            .collect();
        handles
            .into_iter()
            .map(|h| h.join().unwrap_or_default())
            .collect()
    });
    results.into_iter().flatten().collect()
}

/// Test-muxes a few AV1 frames into MPEG-TS (AD-64).
fn test_av1_ts(ffmpeg: &Path, encoders: &[CodecEntry], timeout: Duration) -> Av1TsMux {
    let Some(encoder) = AV1_SOFTWARE
        .iter()
        .find(|name| encoders.iter().any(|e| e.name == **name))
    else {
        return Av1TsMux {
            status: Av1TsStatus::Untested,
            encoder: None,
            detail: Some("ffmpeg has no software AV1 encoder to make test frames with".into()),
        };
    };
    let mut args = test_input();
    args.extend(os(&["-c:v", encoder, "-f", "mpegts", "pipe:1"]));
    let (status, detail) = match run(ffmpeg, &args, timeout) {
        Ok(done)
            if done.success && done.stdout.first() == Some(&0x47) && done.stdout.len() >= 188 =>
        {
            (Av1TsStatus::Supported, None)
        }
        Ok(done) if done.success => (
            Av1TsStatus::Unsupported,
            Some("ffmpeg wrote no transport stream packets".to_owned()),
        ),
        Ok(done) => (
            Av1TsStatus::Unsupported,
            Some(last_line(&done.stderr, "ffmpeg failed")),
        ),
        Err(e) => (Av1TsStatus::Unsupported, Some(e.to_string())),
    };
    Av1TsMux {
        status,
        encoder: Some((*encoder).to_owned()),
        detail,
    }
}

/// The probe result, cached for the life of the process and refreshable on demand.
///
/// The cache is keyed on the probe options: a changed `settings.ffmpeg_path` probes again.
#[derive(Debug, Clone, Default)]
pub struct ProbeCache {
    inner: Arc<tokio::sync::Mutex<Slot>>,
}

/// The cached probe and the options it ran with.
type Slot = Option<(ProbeOptions, Arc<Capabilities>)>;

impl ProbeCache {
    /// An empty cache.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// The cached result for `opts`, probing first when there is none (or the options differ).
    /// Concurrent callers share one probe.
    pub async fn get(&self, opts: ProbeOptions) -> Arc<Capabilities> {
        let mut slot = self.inner.lock().await;
        if let Some((cached, caps)) = slot.as_ref()
            && *cached == opts
        {
            return Arc::clone(caps);
        }
        Self::fill(&mut slot, opts).await
    }

    /// Probes again and replaces the cached result.
    pub async fn refresh(&self, opts: ProbeOptions) -> Arc<Capabilities> {
        let mut slot = self.inner.lock().await;
        Self::fill(&mut slot, opts).await
    }

    /// The cached result, if a probe has run.
    pub async fn cached(&self) -> Option<Arc<Capabilities>> {
        self.inner.lock().await.as_ref().map(|(_, c)| Arc::clone(c))
    }

    /// Like [`ProbeCache::cached`] without waiting: `None` while a probe is running (the
    /// cache is locked for its whole duration) and when none has run.
    #[must_use]
    pub fn try_cached(&self) -> Option<Arc<Capabilities>> {
        self.inner
            .try_lock()
            .ok()?
            .as_ref()
            .map(|(_, c)| Arc::clone(c))
    }

    async fn fill(slot: &mut Slot, opts: ProbeOptions) -> Arc<Capabilities> {
        let for_probe = opts.clone();
        let caps = tokio::task::spawn_blocking(move || probe(&for_probe))
            .await
            .unwrap_or_else(|e| {
                // The probe thread panicked: report it as an ffmpeg problem instead of failing.
                Capabilities {
                    probed_at_ms: 0,
                    took_ms: 0,
                    ffmpeg: FfmpegInfo {
                        path: None,
                        version: None,
                        error: Some(format!("the probe failed: {e}")),
                    },
                    encoders: Vec::new(),
                    decoders: Vec::new(),
                    filters: Vec::new(),
                    hwaccels: Vec::new(),
                    options: OptionProbe::default(),
                    devices: Vec::new(),
                    tests: Vec::new(),
                    device_tests: Vec::new(),
                    av1_ts: Av1TsMux {
                        status: Av1TsStatus::Untested,
                        encoder: None,
                        detail: None,
                    },
                }
            });
        let caps = Arc::new(caps);
        *slot = Some((opts, Arc::clone(&caps)));
        caps
    }
}
