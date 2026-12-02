//! XMLTV exports (`epg.exports[]`): any combination of the sources in the store, written to a
//! file and/or kept ready to be served over HTTP.
//!
//! [`ExportManager`] runs one task per export, outside the packet path. A task builds its
//! export when the store changes (at most every `write_interval_s`), when the export's own
//! settings change (at once; a changed `id_map` or `channel_id` template reaches the output
//! within a moment, no stream restarts), and now and then so the window moves on. A build
//! runs on the blocking pool and streams the document ([`crate::xmltv_write`]) through a
//! hasher into a gzip buffer and, for a plain file, a temporary file. Nothing larger than the
//! gzip buffer is kept in memory.
//!
//! # What is in an export
//!
//! - The channels of the export's sources, in the order of `sources` (all sources in config
//!   order when empty) and by id inside a source, optionally limited to a list of channel ids
//!   (as they are in the store: after the `id_map` of the source and the global one).
//! - The programmes that end after the start of the current hour and start before that hour
//!   plus `days`. The window moves per hour, so an unchanged guide gives an unchanged
//!   document within the hour and is not written again.
//!
//! # The id of a channel in the output
//!
//! In this order, the first that applies:
//!
//! 1. the `xmltv_id` of a stream whose `epg` section points at the channel;
//! 2. for a channel of an `eit` source, when the export has a `channel_id` template: the
//!    template (`{service_id}`, `{tsid}`, `{onid}`, `{service_name}` slugified, `{stream_id}`
//!    of the stream that uses the channel; a template that needs a stream id the channel has
//!    none of falls back to `{service_id}.{tsid}.{onid}`);
//! 3. the id in the store (for an `eit` source that is `{service_id}.{tsid}.{onid}` after the
//!    source's and the global `id_map`).
//!
//! The `id_map` of the export is applied last, to the result of those steps. The same id is
//! written in `channel@id` and in every `programme@channel`.
//!
//! Two channels that end up with the same output id cannot both be exported: the first (in
//! source order) wins and the export reports a warning naming both.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::fs::{self, File};
use std::io::{self, BufWriter, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError, RwLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use bytes::Bytes;
use flate2::Compression;
use flate2::write::GzEncoder;
use gammity_config::Config;
use gammity_config::model::{EpgChannels, EpgExport};
use sha2::{Digest, Sha256};
use tokio::sync::watch;
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;
use tokio_util::task::TaskTracker;

use crate::idmap::IdTable;
use crate::model::{ChannelSnapshot, DvbService, LangText};
use crate::store::{EpgStore, SourceState};
use crate::xmltv_write::XmltvWriter;

/// Name written in `generator-info-name`.
const GENERATOR: &str = "gammity";
/// Template used for EIT channels when the export has none.
const DEFAULT_TEMPLATE: &str = "{service_id}.{tsid}.{onid}";
/// The window of an export moves per hour (see the module documentation).
const WINDOW_STEP_S: i64 = 3600;
/// The longest an export waits for its sources to settle before it builds anyway.
const SETTLE_WAIT: Duration = Duration::from_secs(120);
/// An export is built again at least this often, so the window moves on.
const PERIODIC: Duration = Duration::from_secs(300);
/// Most warnings kept per export.
const MAX_WARNINGS: usize = 50;
/// The gzip level of the stored and written document.
const GZIP_LEVEL: u32 = 6;

/// Which channels an export contains.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ChannelFilter {
    /// Every channel of the sources.
    All,
    /// Only these channel ids (as in the store).
    List(BTreeSet<String>),
    /// Only these channels, as (source id, channel id in the store).
    Pairs(BTreeSet<(String, String)>),
}

/// A stream with an `epg` section, as far as exports care.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StreamLink {
    /// Stream id.
    pub stream: String,
    /// `epg.source`.
    pub source: String,
    /// `epg.channel` (store id).
    pub channel: String,
    /// `epg.xmltv_id`.
    pub xmltv_id: Option<String>,
    /// The display name written for the channel instead of the ones of the source (only
    /// with [`ExportSpec::fan_out`], where the stream is what the document is about).
    pub name: Option<String>,
}

/// The settings one export runs with. A task follows changes of its spec without restarting.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExportSpec {
    /// Export id.
    pub id: String,
    /// Source ids, in output order.
    pub sources: Vec<String>,
    /// Channel selection.
    pub channels: ChannelFilter,
    /// `channel_id` template for EIT channels.
    pub channel_id: Option<String>,
    /// The export's own `id_map`, applied last.
    pub id_map: IdTable,
    /// Days of programmes.
    pub days: u32,
    /// Gzip the written file.
    pub gzip: bool,
    /// Path of the file to write.
    pub file: Option<PathBuf>,
    /// Minimum time between two builds caused by new data.
    pub write_interval: Duration,
    /// Served over HTTP at `/epg/{id}.xml(.gz)`.
    pub http: bool,
    /// Streams that use channels, for `xmltv_id` and `{stream_id}`.
    pub streams: Vec<StreamLink>,
    /// A channel used by several streams is written once per stream (under the `xmltv_id`
    /// of each) instead of once under the first one.
    pub fan_out: bool,
}

impl ExportSpec {
    /// The spec of `export` in `config`.
    #[must_use]
    pub fn from_config(config: &Config, export: &EpgExport) -> Self {
        Self::from_config_excluding(config, export, &HashSet::new())
    }

    /// Like [`ExportSpec::from_config`], without the streams in `hidden`: the internal parts
    /// of streams that are transcoded inline are no channels of their own (AD-75).
    #[must_use]
    pub fn from_config_excluding(
        config: &Config,
        export: &EpgExport,
        hidden: &HashSet<String>,
    ) -> Self {
        let sources = if export.sources.is_empty() {
            config.epg.sources.iter().map(|s| s.id.clone()).collect()
        } else {
            export.sources.clone()
        };
        let streams = config
            .streams
            .iter()
            .filter(|s| !hidden.contains(&s.id))
            .filter_map(|s| {
                let epg = s.epg.as_ref()?;
                Some(StreamLink {
                    stream: s.id.clone(),
                    source: epg.source.clone(),
                    channel: epg.channel.clone(),
                    xmltv_id: epg.xmltv_id.clone().filter(|id| !id.is_empty()),
                    name: None,
                })
            })
            .collect();
        Self {
            id: export.id.clone(),
            sources,
            channels: match &export.channels {
                EpgChannels::All(_) => ChannelFilter::All,
                EpgChannels::List(list) => ChannelFilter::List(list.iter().cloned().collect()),
            },
            channel_id: export.channel_id.clone(),
            id_map: export.id_map.clone(),
            days: export.days,
            gzip: export.gzip,
            file: export.file.as_ref().map(PathBuf::from),
            write_interval: Duration::from_secs(u64::from(export.write_interval_s)),
            http: export.http,
            streams,
            fan_out: false,
        }
    }

    /// The spec of a document that holds exactly the channels of `links`: channel
    /// `links[i].source` / `links[i].channel` of the store is written as `links[i].xmltv_id`
    /// (every stream that uses a channel gets its own copy), for `days` days, gzip only, no
    /// file, no id maps or templates. The gammity link publishes the guide of the streams a
    /// peer may see this way.
    #[must_use]
    pub fn for_links(id: &str, links: &[StreamLink], days: u32) -> Self {
        let mut sources: Vec<String> = Vec::new();
        for l in links {
            if !sources.contains(&l.source) {
                sources.push(l.source.clone());
            }
        }
        Self {
            id: id.to_owned(),
            sources,
            channels: ChannelFilter::Pairs(
                links
                    .iter()
                    .map(|l| (l.source.clone(), l.channel.clone()))
                    .collect(),
            ),
            channel_id: None,
            id_map: IdTable::default(),
            days,
            gzip: true,
            file: None,
            write_interval: Duration::from_secs(60),
            http: false,
            streams: links.to_vec(),
            fan_out: true,
        }
    }
}

/// Lowercase letters and digits of `name` with single dashes between the other characters.
#[must_use]
pub fn slugify(name: &str) -> String {
    let mut out = String::new();
    let mut dash = false;
    for c in name.chars() {
        if c.is_alphanumeric() {
            if dash && !out.is_empty() {
                out.push('-');
            }
            dash = false;
            out.extend(c.to_lowercase());
        } else {
            dash = true;
        }
    }
    out
}

/// Fills in a `channel_id` template for a DVB service. `None` when the template needs a
/// stream id and none is given.
#[must_use]
pub fn render_template(
    template: &str,
    service: &DvbService,
    stream: Option<&str>,
) -> Option<String> {
    let mut out = String::new();
    let mut rest = template;
    while let Some(open) = rest.find('{') {
        out.push_str(&rest[..open]);
        let after = &rest[open + 1..];
        let Some(close) = after.find('}') else {
            // Validation refuses an unclosed brace; keep the text as it is.
            out.push_str(&rest[open..]);
            return Some(out);
        };
        match &after[..close] {
            "service_id" => out.push_str(&service.service_id.to_string()),
            "tsid" => out.push_str(&service.tsid.to_string()),
            "onid" => out.push_str(&service.onid.to_string()),
            "service_name" => {
                let slug = service.name.as_deref().map(slugify).unwrap_or_default();
                if slug.is_empty() {
                    out.push_str(&service.service_id.to_string());
                } else {
                    out.push_str(&slug);
                }
            }
            "stream_id" => out.push_str(stream?),
            other => {
                out.push('{');
                out.push_str(other);
                out.push('}');
            }
        }
        rest = &after[close + 1..];
    }
    out.push_str(rest);
    Some(out)
}

/// A document that was built, ready to be served.
#[derive(Debug, Clone)]
pub struct Rendered {
    /// The gzip-compressed document (deterministic: the same document gives the same bytes).
    pub gz: Bytes,
    /// Size of the uncompressed document.
    pub plain_len: u64,
    /// Hex digest of the uncompressed document; the basis of the ETag.
    pub etag: String,
    /// Unix time the content last changed.
    pub modified: i64,
}

impl Rendered {
    /// A reader over the uncompressed document, decompressing as it is read.
    #[must_use]
    pub fn plain_reader(&self) -> impl io::Read + Send + 'static {
        flate2::read::GzDecoder::new(io::Cursor::new(self.gz.clone()))
    }
}

/// What a build produced.
#[derive(Debug)]
pub struct Built {
    /// Hex digest of the uncompressed document.
    pub hash: String,
    /// Size of the uncompressed document.
    pub plain_len: u64,
    /// The gzip-compressed document.
    pub gz: Bytes,
    /// The uncompressed document in a temporary file (only when the export writes a plain
    /// file); renamed into place by [`commit_file`] or removed by [`Built::discard`].
    pub temp: Option<PathBuf>,
    /// Channels written.
    pub channels: usize,
    /// Programmes written.
    pub programmes: usize,
    /// Things worth knowing: conflicts, sources without data, programmes left out.
    pub warnings: Vec<String>,
    /// Why the temporary file could not be made; the file is then not written this time.
    pub file_error: Option<String>,
}

fn create_temp(path: &Path) -> io::Result<BufWriter<File>> {
    if let Some(dir) = path.parent().filter(|d| !d.as_os_str().is_empty()) {
        fs::create_dir_all(dir)?;
    }
    Ok(BufWriter::with_capacity(64 * 1024, File::create(path)?))
}

impl Built {
    /// Removes the temporary file, if any.
    pub fn discard(&mut self) {
        if let Some(temp) = self.temp.take() {
            let _ = fs::remove_file(temp);
        }
    }
}

/// The sink of a build: hashes and counts the document, gzips it and, for a plain file,
/// writes it to a temporary file.
struct Sink {
    hasher: Sha256,
    plain_len: u64,
    gz: GzEncoder<Vec<u8>>,
    file: Option<BufWriter<File>>,
}

impl Write for Sink {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.hasher.update(buf);
        self.plain_len += buf.len() as u64;
        self.gz.write_all(buf)?;
        if let Some(file) = &mut self.file {
            file.write_all(buf)?;
        }
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        match &mut self.file {
            Some(file) => file.flush(),
            None => Ok(()),
        }
    }
}

fn hex(bytes: &[u8]) -> String {
    use std::fmt::Write as _;
    bytes.iter().fold(String::new(), |mut s, b| {
        let _ = write!(s, "{b:02x}");
        s
    })
}

/// The path of the temporary file next to `target`.
fn temp_path(target: &Path) -> PathBuf {
    let name = target
        .file_name()
        .map_or_else(|| "export".to_owned(), |n| n.to_string_lossy().into_owned());
    target.with_file_name(format!(".{name}.{}.tmp", std::process::id()))
}

/// One channel that will be written.
struct Selected {
    source: String,
    snapshot: Arc<ChannelSnapshot>,
    out_id: String,
    /// Replaces the display names of the channel.
    name: Option<LangText>,
}

/// Builds the export `spec` from `store` as of `now` (Unix seconds).
///
/// Blocking: call it on the blocking pool.
///
/// # Errors
///
/// When the temporary file cannot be created or written.
pub fn build(spec: &ExportSpec, store: &EpgStore, now: i64) -> io::Result<Built> {
    let from = now - now.rem_euclid(WINDOW_STEP_S);
    let until = from.saturating_add(i64::from(spec.days) * crate::demand::DAY_S);
    let mut warnings: Vec<String> = Vec::new();

    let links: HashMap<(&str, &str), &StreamLink> =
        spec.streams
            .iter()
            .rev()
            .fold(HashMap::new(), |mut map, l| {
                map.insert((l.source.as_str(), l.channel.as_str()), l);
                map
            });
    // With `fan_out`: every stream that uses a channel, in config order.
    let mut all_links: HashMap<(&str, &str), Vec<&StreamLink>> = HashMap::new();
    if spec.fan_out {
        for l in &spec.streams {
            all_links
                .entry((l.source.as_str(), l.channel.as_str()))
                .or_default()
                .push(l);
        }
    }

    let mut selected: Vec<Selected> = Vec::new();
    let mut by_out_id: HashMap<String, usize> = HashMap::new();
    for source in &spec.sources {
        let Some(entries) = store.channels(Some(source)) else {
            warnings.push(format!("source '{source}' does not exist"));
            continue;
        };
        if let Some(status) = store.source(source) {
            match (status.state, &status.last_error) {
                (SourceState::Error, Some(error)) if status.last_success.is_none() => {
                    warnings.push(format!("source '{source}' has no data yet: {error}"));
                }
                (SourceState::Error, Some(error)) => warnings.push(format!(
                    "source '{source}' failed its last refresh ({error}); its earlier data is exported"
                )),
                (SourceState::Pending, _) => {
                    warnings.push(format!("source '{source}' has not loaded yet"));
                }
                _ => {}
            }
        }
        for entry in entries {
            let store_id: &str = &entry.snapshot.channel.id;
            let wanted = match &spec.channels {
                ChannelFilter::All => true,
                ChannelFilter::List(list) => list.contains(store_id),
                ChannelFilter::Pairs(pairs) => {
                    pairs.contains(&(source.clone(), store_id.to_owned()))
                }
            };
            if !wanted {
                continue;
            }
            let key = (source.as_str(), store_id);
            let candidates: Vec<Option<&StreamLink>> = match all_links.get(&key) {
                Some(list) if spec.fan_out => list.iter().map(|l| Some(*l)).collect(),
                _ => vec![links.get(&key).copied()],
            };
            for link in candidates {
                let mut out_id = match link.and_then(|l| l.xmltv_id.as_deref()) {
                    Some(id) => id.to_owned(),
                    None => match (&spec.channel_id, entry.snapshot.channel.service.as_deref()) {
                        (Some(template), Some(service)) => {
                            let stream = link.map(|l| l.stream.as_str());
                            render_template(template, service, stream)
                                .or_else(|| render_template(DEFAULT_TEMPLATE, service, None))
                                .unwrap_or_else(|| store_id.to_owned())
                        }
                        _ => store_id.to_owned(),
                    },
                };
                if let Some(new) = spec.id_map.get(&out_id) {
                    out_id.clone_from(new);
                }
                match by_out_id.get(&out_id) {
                    Some(&first) => {
                        if let Some(first) = selected.get(first) {
                            warnings.push(format!(
                                "channel '{store_id}' of source '{source}' and channel '{}' of source '{}' both get the id '{out_id}'; only the first is exported",
                                first.snapshot.channel.id, first.source
                            ));
                        }
                    }
                    None => {
                        by_out_id.insert(out_id.clone(), selected.len());
                        selected.push(Selected {
                            source: source.clone(),
                            snapshot: Arc::clone(&entry.snapshot),
                            out_id,
                            name: link
                                .and_then(|l| l.name.as_deref())
                                .filter(|n| !n.trim().is_empty())
                                .map(|n| LangText {
                                    lang: None,
                                    text: n.into(),
                                }),
                        });
                    }
                }
            }
        }
    }

    // A plain file is written while the document is built, to a temporary file next to it.
    // When that is impossible the export is still built (and served); the problem is
    // reported with the file.
    let mut file_error = None;
    let mut temp = spec.file.as_deref().filter(|_| !spec.gzip).map(temp_path);
    let file = match &temp {
        Some(path) => match create_temp(path) {
            Ok(file) => Some(file),
            Err(e) => {
                file_error = Some(format!("cannot write {}: {e}", path.display()));
                temp = None;
                None
            }
        },
        None => None,
    };
    let sink = Sink {
        hasher: Sha256::new(),
        plain_len: 0,
        gz: GzEncoder::new(Vec::new(), Compression::new(GZIP_LEVEL)),
        file,
    };
    let written = write_document(sink, &selected, from, until);
    let (sink, programmes, untitled) = match written {
        Ok(ok) => ok,
        Err(e) => {
            if let Some(temp) = &temp {
                let _ = fs::remove_file(temp);
            }
            return Err(e);
        }
    };
    if untitled > 0 {
        warnings.push(format!(
            "{untitled} programmes without a title were left out (the XMLTV format requires one)"
        ));
    }
    let Sink {
        hasher,
        plain_len,
        gz,
        file,
    } = sink;
    let result = (|| -> io::Result<Vec<u8>> {
        if let Some(mut file) = file {
            file.flush()?;
            file.into_inner().map_err(|e| e.into_error())?.sync_all()?;
        }
        gz.finish()
    })();
    let gz = match result {
        Ok(gz) => gz,
        Err(e) => {
            if let Some(temp) = &temp {
                let _ = fs::remove_file(temp);
            }
            return Err(e);
        }
    };
    warnings.truncate(MAX_WARNINGS);
    let digest = hasher.finalize();
    Ok(Built {
        file_error,
        hash: hex(digest.get(..16).unwrap_or(&digest)),
        plain_len,
        gz: Bytes::from(gz),
        temp,
        channels: selected.len(),
        programmes,
        warnings,
    })
}

/// Writes the channels, then the programmes of `selected` that fall inside `from..until`.
fn write_document(
    sink: Sink,
    selected: &[Selected],
    from: i64,
    until: i64,
) -> io::Result<(Sink, usize, usize)> {
    let mut writer = XmltvWriter::new(sink);
    writer.begin(GENERATOR)?;
    for s in selected {
        let c = &s.snapshot.channel;
        match &s.name {
            Some(name) => {
                writer.channel(&s.out_id, std::slice::from_ref(name), c.icon.as_deref())?;
            }
            None => writer.channel(&s.out_id, &c.display_names, c.icon.as_deref())?,
        }
    }
    let mut programmes = 0;
    let mut untitled = 0;
    for s in selected {
        // Programmes are sorted and disjoint: skip to the first one that ends after `from`.
        let list = &s.snapshot.programmes;
        let first = list.partition_point(|p| p.stop <= from);
        for p in list.iter().skip(first).take_while(|p| p.start < until) {
            if writer.programme(&s.out_id, p)? {
                programmes += 1;
            } else {
                untitled += 1;
            }
        }
    }
    Ok((writer.finish()?, programmes, untitled))
}

/// Moves the built document to `path` (atomically: a temporary file in the same directory,
/// then a rename).
///
/// # Errors
///
/// When the file cannot be written or renamed.
pub fn commit_file(path: &Path, gzip: bool, built: &mut Built) -> io::Result<()> {
    if let Some(dir) = path.parent().filter(|d| !d.as_os_str().is_empty()) {
        fs::create_dir_all(dir)?;
    }
    let temp = match built.temp.take() {
        Some(temp) if !gzip => temp,
        other => {
            if let Some(unused) = other {
                let _ = fs::remove_file(unused);
            }
            let temp = temp_path(path);
            let mut file = File::create(&temp)?;
            let written = file.write_all(&built.gz).and_then(|()| file.sync_all());
            if let Err(e) = written {
                let _ = fs::remove_file(&temp);
                return Err(e);
            }
            temp
        }
    };
    fs::rename(&temp, path).inspect_err(|_| {
        let _ = fs::remove_file(&temp);
    })
}

/// How the last build of an export went.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExportState {
    /// Nothing built yet (waiting for the sources).
    Pending,
    /// The last build and file write succeeded.
    Ok,
    /// The last build or file write failed; the last good document is still served.
    Error,
}

/// The status of one export, for the API.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExportStatus {
    /// Export id.
    pub id: String,
    /// Outcome of the last build.
    pub state: ExportState,
    /// Source ids the export reads.
    pub sources: Vec<String>,
    /// Days of programmes.
    pub days: u32,
    /// The file the export writes.
    pub file: Option<String>,
    /// Whether the file is gzipped.
    pub gzip: bool,
    /// Whether the export is served at `/epg/{id}.xml`.
    pub http: bool,
    /// Unix time of the last build.
    pub last_build: Option<i64>,
    /// Unix time the content last changed.
    pub last_change: Option<i64>,
    /// Unix time the file was last written.
    pub last_write: Option<i64>,
    /// Message of the last failure; cleared by the next success.
    pub last_error: Option<String>,
    /// Unix time of the last failure.
    pub last_error_at: Option<i64>,
    /// Channels in the document.
    pub channels: usize,
    /// Programmes in the document.
    pub programmes: usize,
    /// Size of the uncompressed document.
    pub bytes: u64,
    /// Size of the gzip-compressed document.
    pub gz_bytes: u64,
    /// Digest of the document (the ETag without quotes).
    pub etag: Option<String>,
    /// Builds so far.
    pub builds: u64,
    /// File writes so far.
    pub writes: u64,
    /// Notes about the current document (conflicts, sources without data).
    pub warnings: Vec<String>,
}

impl ExportStatus {
    fn new(spec: &ExportSpec) -> Self {
        Self {
            id: spec.id.clone(),
            state: ExportState::Pending,
            sources: spec.sources.clone(),
            days: spec.days,
            file: spec.file.as_ref().map(|p| p.display().to_string()),
            gzip: spec.gzip,
            http: spec.http,
            last_build: None,
            last_change: None,
            last_write: None,
            last_error: None,
            last_error_at: None,
            channels: 0,
            programmes: 0,
            bytes: 0,
            gz_bytes: 0,
            etag: None,
            builds: 0,
            writes: 0,
            warnings: Vec::new(),
        }
    }

    fn follow_spec(&mut self, spec: &ExportSpec) {
        self.sources.clone_from(&spec.sources);
        self.days = spec.days;
        self.file = spec.file.as_ref().map(|p| p.display().to_string());
        self.gzip = spec.gzip;
        self.http = spec.http;
    }
}

#[derive(Debug)]
struct Entry {
    position: usize,
    status: ExportStatus,
    content: Option<Arc<Rendered>>,
}

#[derive(Debug)]
struct TaskHandle {
    spec: watch::Sender<Arc<ExportSpec>>,
    cancel: CancellationToken,
}

#[derive(Debug)]
struct Inner {
    store: EpgStore,
    tracker: TaskTracker,
    cancel: CancellationToken,
    tasks: Mutex<HashMap<String, TaskHandle>>,
    entries: RwLock<HashMap<String, Entry>>,
}

/// Runs the exports of the config. Cheap to clone; clones share the tasks and the results.
#[derive(Debug, Clone)]
pub struct ExportManager {
    inner: Arc<Inner>,
}

impl ExportManager {
    /// A manager that reads `store`. Tasks run on `tracker` and end when `cancel` is
    /// cancelled.
    #[must_use]
    pub fn new(store: EpgStore, tracker: TaskTracker, cancel: CancellationToken) -> Self {
        Self {
            inner: Arc::new(Inner {
                store,
                tracker,
                cancel,
                tasks: Mutex::new(HashMap::new()),
                entries: RwLock::new(HashMap::new()),
            }),
        }
    }

    /// Brings the export tasks in line with `config`: new exports start, removed ones stop,
    /// changed ones are told their new settings (no restart, no effect on anything else).
    /// Must be called inside the runtime.
    pub fn apply(&self, config: &Config) {
        self.apply_excluding(config, &HashSet::new());
    }

    /// Like [`ExportManager::apply`], with the streams in `hidden` left out of the channel
    /// lists of the exports (the internal parts of streams that are transcoded inline).
    pub fn apply_excluding(&self, config: &Config, hidden: &HashSet<String>) {
        let inner = &self.inner;
        let mut tasks = inner.tasks.lock().unwrap_or_else(PoisonError::into_inner);
        let wanted: Vec<&str> = config.epg.exports.iter().map(|e| e.id.as_str()).collect();
        let gone: Vec<String> = tasks
            .keys()
            .filter(|id| !wanted.contains(&id.as_str()))
            .cloned()
            .collect();
        for id in gone {
            if let Some(task) = tasks.remove(&id) {
                task.cancel.cancel();
            }
            inner.write().remove(&id);
        }
        for (position, export) in config.epg.exports.iter().enumerate() {
            let spec = Arc::new(ExportSpec::from_config_excluding(config, export, hidden));
            if let Some(task) = tasks.get(&export.id) {
                task.spec.send_if_modified(|current| {
                    if **current == *spec {
                        false
                    } else {
                        *current = Arc::clone(&spec);
                        true
                    }
                });
                if let Some(entry) = inner.write().get_mut(&export.id) {
                    entry.position = position;
                    entry.status.follow_spec(&spec);
                }
                continue;
            }
            inner.write().insert(
                export.id.clone(),
                Entry {
                    position,
                    status: ExportStatus::new(&spec),
                    content: None,
                },
            );
            let cancel = inner.cancel.child_token();
            let (tx, rx) = watch::channel(Arc::clone(&spec));
            let task = ExportTask {
                id: export.id.clone(),
                inner: Arc::clone(inner),
                spec: rx,
                changes: inner.store.subscribe_changes(),
                cancel: cancel.clone(),
            };
            inner.tracker.spawn(task.run());
            tasks.insert(export.id.clone(), TaskHandle { spec: tx, cancel });
        }
    }

    /// The status of every export, in config order.
    #[must_use]
    pub fn status(&self) -> Vec<ExportStatus> {
        let entries = self.inner.read();
        let mut all: Vec<&Entry> = entries.values().collect();
        all.sort_by_key(|e| e.position);
        all.into_iter().map(|e| e.status.clone()).collect()
    }

    /// The status of one export.
    #[must_use]
    pub fn status_of(&self, id: &str) -> Option<ExportStatus> {
        self.inner.read().get(id).map(|e| e.status.clone())
    }

    /// The document of an export, once one was built. The flag says whether the export is
    /// served over HTTP (`http: true`); a caller that is not the public route (the API) may
    /// serve it either way.
    #[must_use]
    pub fn content(&self, id: &str) -> Option<(Arc<Rendered>, bool)> {
        let entries = self.inner.read();
        let entry = entries.get(id)?;
        Some((Arc::clone(entry.content.as_ref()?), entry.status.http))
    }

    /// Whether an export with this id exists and is served over HTTP.
    #[must_use]
    pub fn is_public(&self, id: &str) -> bool {
        self.inner.read().get(id).is_some_and(|e| e.status.http)
    }

    /// Stops every export task.
    pub fn shutdown(&self) {
        self.inner.cancel.cancel();
        self.inner
            .tasks
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clear();
    }
}

impl Inner {
    fn read(&self) -> std::sync::RwLockReadGuard<'_, HashMap<String, Entry>> {
        self.entries.read().unwrap_or_else(PoisonError::into_inner)
    }

    fn write(&self) -> std::sync::RwLockWriteGuard<'_, HashMap<String, Entry>> {
        self.entries.write().unwrap_or_else(PoisonError::into_inner)
    }
}

fn unix_now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .ok()
        .and_then(|d| i64::try_from(d.as_secs()).ok())
        .unwrap_or(0)
}

/// What was last written to the file: the document and the way it was written.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Written {
    hash: String,
    path: PathBuf,
    gzip: bool,
}

/// The loop of one export.
struct ExportTask {
    id: String,
    inner: Arc<Inner>,
    spec: watch::Receiver<Arc<ExportSpec>>,
    changes: watch::Receiver<u64>,
    cancel: CancellationToken,
}

enum Wake {
    Stop,
    /// The export's settings changed: build at once.
    Spec,
    /// The store changed: build when the write interval allows.
    Data,
    /// Time to build again.
    Timer,
}

impl ExportTask {
    async fn run(mut self) {
        let started = Instant::now();
        let mut written: Option<Written> = None;
        let mut last_hash: Option<String> = None;
        let mut modified: Option<i64> = None;
        let mut last_build: Option<Instant> = None;
        let mut data_pending = false;
        loop {
            let spec = Arc::clone(&self.spec.borrow_and_update());
            self.changes.borrow_and_update();
            let settled = self.settled(&spec) || started.elapsed() >= SETTLE_WAIT;
            if settled {
                self.build_once(&spec, &mut written, &mut last_hash, &mut modified)
                    .await;
                last_build = Some(Instant::now());
                data_pending = false;
            }
            // Wait for the next reason to build.
            loop {
                let deadline = match last_build {
                    // Not built yet: look again soon whether the sources settled.
                    None => Instant::now() + Duration::from_secs(2),
                    Some(at) if data_pending => at + spec.write_interval,
                    Some(at) => at + PERIODIC.max(spec.write_interval),
                };
                let wake = tokio::select! {
                    () = self.cancel.cancelled() => Wake::Stop,
                    changed = self.spec.changed() => if changed.is_ok() { Wake::Spec } else { Wake::Stop },
                    changed = self.changes.changed() => if changed.is_ok() { Wake::Data } else { Wake::Stop },
                    () = tokio::time::sleep_until(deadline) => Wake::Timer,
                };
                match wake {
                    Wake::Stop => return,
                    Wake::Spec | Wake::Timer => break,
                    Wake::Data => {
                        data_pending = true;
                        if last_build.is_none() {
                            break;
                        }
                    }
                }
            }
        }
    }

    /// Whether every source of the export has finished its first refresh (successfully or
    /// not), so the first document is not an empty one.
    fn settled(&self, spec: &ExportSpec) -> bool {
        spec.sources.iter().all(|id| {
            self.inner
                .store
                .source(id)
                .is_none_or(|s| s.state != SourceState::Pending)
        })
    }

    async fn build_once(
        &self,
        spec: &Arc<ExportSpec>,
        written: &mut Option<Written>,
        last_hash: &mut Option<String>,
        modified: &mut Option<i64>,
    ) {
        let now = unix_now();
        let store = self.inner.store.clone();
        let job_spec = Arc::clone(spec);
        let previous = written.clone();
        let job = tokio::task::spawn_blocking(move || {
            let mut built = build(&job_spec, &store, now)?;
            let mut file_error = built.file_error.take();
            let mut now_written = previous.clone();
            let mut wrote = false;
            if file_error.is_some() {
                // The file cannot be made; the document is still served.
            } else if let Some(path) = &job_spec.file {
                let target = Written {
                    hash: built.hash.clone(),
                    path: path.clone(),
                    gzip: job_spec.gzip,
                };
                if previous.as_ref() == Some(&target) && path.exists() {
                    built.discard();
                } else {
                    match commit_file(path, job_spec.gzip, &mut built) {
                        Ok(()) => {
                            now_written = Some(target);
                            wrote = true;
                        }
                        Err(e) => {
                            file_error = Some(format!("cannot write {}: {e}", path.display()))
                        }
                    }
                }
            } else {
                built.discard();
                now_written = None;
            }
            Ok::<_, io::Error>((built, file_error, now_written, wrote))
        });
        let outcome = tokio::select! {
            () = self.cancel.cancelled() => return,
            outcome = job => outcome,
        };
        let done = unix_now();
        match outcome {
            Ok(Ok((built, file_error, now_written, wrote))) => {
                *written = now_written;
                if last_hash.as_deref() != Some(&built.hash) {
                    *last_hash = Some(built.hash.clone());
                    *modified = Some(done);
                }
                let content = Rendered {
                    gz: built.gz.clone(),
                    plain_len: built.plain_len,
                    etag: built.hash.clone(),
                    modified: modified.unwrap_or(done),
                };
                if wrote {
                    tracing::debug!(export = %self.id, "EPG export file written");
                }
                let mut entries = self.inner.write();
                if let Some(entry) = entries.get_mut(&self.id) {
                    let status = &mut entry.status;
                    status.follow_spec(spec);
                    status.last_build = Some(done);
                    status.last_change = *modified;
                    status.channels = built.channels;
                    status.programmes = built.programmes;
                    status.bytes = built.plain_len;
                    status.gz_bytes = built.gz.len() as u64;
                    status.etag = Some(built.hash);
                    status.builds += 1;
                    if wrote {
                        status.last_write = Some(done);
                        status.writes += 1;
                    }
                    match file_error {
                        Some(error) => {
                            tracing::warn!(export = %self.id, "{error}");
                            status.state = ExportState::Error;
                            status.last_error = Some(error);
                            status.last_error_at = Some(done);
                        }
                        None => {
                            status.state = ExportState::Ok;
                            status.last_error = None;
                        }
                    }
                    for w in &built.warnings {
                        if !status.warnings.contains(w) {
                            tracing::warn!(export = %self.id, "{w}");
                        }
                    }
                    status.warnings = built.warnings;
                    entry.content = Some(Arc::new(content));
                }
            }
            Ok(Err(e)) => self.record_failure(done, format!("cannot build the export: {e}")),
            Err(e) => self.record_failure(done, format!("the export build failed: {e}")),
        }
    }

    fn record_failure(&self, at: i64, error: String) {
        tracing::warn!(export = %self.id, "{error}");
        if let Some(entry) = self.inner.write().get_mut(&self.id) {
            entry.status.state = ExportState::Error;
            entry.status.last_error = Some(error);
            entry.status.last_error_at = Some(at);
        }
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::expect_used)]
mod tests {
    use super::*;
    use crate::model::{Channel, LangText, Programme};
    use crate::store::{SourceData, SourceInfo};
    use gammity_config::model::EpgSourceType;

    fn text(t: &str) -> LangText {
        LangText {
            lang: None,
            text: t.into(),
        }
    }

    fn programme(channel: &Arc<str>, start: i64, stop: i64, title: &str) -> Programme {
        Programme {
            channel: Arc::clone(channel),
            start,
            stop,
            titles: Box::new([text(title)]),
            sub_titles: Box::default(),
            descs: Box::default(),
            categories: Box::default(),
            rating: None,
            episode_nums: Box::default(),
        }
    }

    fn snapshot(
        id: &str,
        service: Option<DvbService>,
        titles: &[(i64, i64, &str)],
    ) -> ChannelSnapshot {
        let id: Arc<str> = Arc::from(id);
        ChannelSnapshot {
            channel: Channel {
                id: Arc::clone(&id),
                display_names: Box::new([text(&format!("Name of {id}"))]),
                icon: None,
                service: service.map(Arc::new),
            },
            programmes: titles
                .iter()
                .map(|(a, b, t)| programme(&id, *a, *b, t))
                .collect::<Vec<_>>()
                .into(),
        }
    }

    fn service(sid: u16, name: &str) -> DvbService {
        DvbService {
            onid: 1,
            tsid: 2,
            service_id: sid,
            name: Some(name.into()),
            provider: None,
        }
    }

    fn store_with(sources: &[(&str, EpgSourceType, Vec<ChannelSnapshot>)]) -> EpgStore {
        let store = EpgStore::new();
        for (id, kind, channels) in sources {
            store.register(SourceInfo {
                id: (*id).to_owned(),
                kind: *kind,
                location: String::new(),
                refresh_s: 60,
            });
            store.publish(id, SourceData::from_snapshots(channels.clone()), vec![], 1);
        }
        store
    }

    fn spec(sources: &[&str]) -> ExportSpec {
        ExportSpec {
            id: "e".into(),
            sources: sources.iter().map(|s| (*s).to_owned()).collect(),
            channels: ChannelFilter::All,
            channel_id: None,
            id_map: IdTable::new(),
            days: 7,
            gzip: false,
            file: None,
            write_interval: Duration::from_secs(1),
            http: true,
            streams: Vec::new(),
            fan_out: false,
        }
    }

    fn plain(built: &Built) -> String {
        use std::io::Read;
        let mut s = String::new();
        flate2::read::GzDecoder::new(&built.gz[..])
            .read_to_string(&mut s)
            .unwrap();
        s
    }

    #[test]
    fn slugs_and_templates() {
        assert_eq!(slugify("NPO 1 HD"), "npo-1-hd");
        assert_eq!(slugify("  Één & Twee!! "), "één-twee");
        let svc = service(17501, "NPO 1");
        assert_eq!(
            render_template("{service_id}.{tsid}.{onid}", &svc, None).as_deref(),
            Some("17501.2.1")
        );
        assert_eq!(
            render_template("{service_name}-{service_id}", &svc, None).as_deref(),
            Some("npo-1-17501")
        );
        assert_eq!(render_template("{stream_id}.x", &svc, None), None);
        assert_eq!(
            render_template("{stream_id}.x", &svc, Some("npo1")).as_deref(),
            Some("npo1.x")
        );
        let nameless = DvbService { name: None, ..svc };
        assert_eq!(
            render_template("{service_name}", &nameless, None).as_deref(),
            Some("17501")
        );
    }

    #[test]
    fn hidden_streams_are_no_channels_of_an_export() {
        // The lowered config of a stream that is transcoded inline: the guide is on every
        // rendition stream (for the EIT they generate), but only the stream is a channel.
        let epg = r#""epg": { "source": "sat", "channel": "101.2.1", "xmltv_id": "one.nl" }"#;
        let input =
            r#""inputs": [{ "type": "udp", "id": "i", "address": "239.255.0.1", "port": 5000 }]"#;
        let config: Config = serde_json::from_str(&format!(
            r#"{{ "version": 1,
                "epg": {{ "sources": [{{ "id": "sat", "type": "eit", "stream": "tv" }}],
                          "exports": [{{ "id": "all", "http": true }}] }},
                "streams": [
                  {{ "id": "tv~source", {input} }},
                  {{ "id": "tv", {input}, {epg} }},
                  {{ "id": "tv~sd", {input}, {epg} }} ] }}"#
        ))
        .unwrap();
        let export = &config.epg.exports[0];
        let links = |spec: &ExportSpec| -> Vec<String> {
            spec.streams.iter().map(|l| l.stream.clone()).collect()
        };
        assert_eq!(
            links(&ExportSpec::from_config(&config, export)),
            ["tv", "tv~sd"]
        );
        let hidden = HashSet::from(["tv~source".to_owned(), "tv~sd".to_owned()]);
        let spec = ExportSpec::from_config_excluding(&config, export, &hidden);
        assert_eq!(links(&spec), ["tv"]);
    }

    #[test]
    fn ids_follow_template_stream_id_and_export_map_in_order() {
        let n = 1_700_000_000;
        let store = store_with(&[(
            "sat",
            EpgSourceType::Eit,
            vec![
                snapshot("101.2.1", Some(service(101, "One")), &[(n, n + 600, "a")]),
                snapshot("102.2.1", Some(service(102, "Two")), &[(n, n + 600, "b")]),
                snapshot("103.2.1", Some(service(103, "Three")), &[(n, n + 600, "c")]),
            ],
        )]);
        let mut s = spec(&["sat"]);
        s.channel_id = Some("{service_name}".into());
        s.streams = vec![StreamLink {
            stream: "two-stream".into(),
            source: "sat".into(),
            channel: "102.2.1".into(),
            xmltv_id: Some("two.nl".into()),
            name: None,
        }];
        s.id_map = IdTable::from([("one".to_owned(), "een".to_owned())]);
        let built = build(&s, &store, n).unwrap();
        let xml = plain(&built);
        // Template, then the export id_map; the stream's xmltv_id wins over the template.
        assert!(xml.contains("<channel id=\"een\">"), "{xml}");
        assert!(xml.contains("<channel id=\"two.nl\">"));
        assert!(xml.contains("<channel id=\"three\">"));
        // The same id in programme@channel.
        assert!(xml.contains("channel=\"een\""));
        assert!(xml.contains("channel=\"two.nl\""));
        assert!(!xml.contains("id=\"101.2.1\""));
        assert_eq!((built.channels, built.programmes), (3, 3));
        assert!(built.warnings.is_empty());

        // Without a template the store id is kept (the default template plus the maps of
        // the source).
        s.channel_id = None;
        s.id_map.clear();
        let xml = plain(&build(&s, &store, n).unwrap());
        assert!(xml.contains("<channel id=\"101.2.1\">"));
    }

    #[test]
    fn a_spec_made_of_links_writes_each_stream_under_its_own_id() {
        let n = 1_700_000_000;
        let store = store_with(&[
            (
                "x",
                EpgSourceType::Xmltv,
                vec![
                    snapshot("shared", None, &[(n, n + 600, "a")]),
                    snapshot("only", None, &[(n, n + 600, "b")]),
                    snapshot("unwanted", None, &[(n, n + 600, "c")]),
                ],
            ),
            (
                "y",
                EpgSourceType::Xmltv,
                // The same channel id in another source is not part of the set.
                vec![snapshot("shared", None, &[(n, n + 600, "other")])],
            ),
        ]);
        let link = |stream: &str, channel: &str| StreamLink {
            stream: stream.into(),
            source: "x".into(),
            channel: channel.into(),
            xmltv_id: Some(stream.into()),
            name: Some(format!("Stream {stream}")),
        };
        let links = [
            link("one", "shared"),
            link("two", "shared"),
            link("three", "only"),
        ];
        let built = build(&ExportSpec::for_links("peer", &links, 3), &store, n).unwrap();
        let xml = plain(&built);
        for id in ["one", "two", "three"] {
            assert!(xml.contains(&format!("<channel id=\"{id}\">")), "{xml}");
        }
        // The stream's name replaces the name of the guide channel.
        assert!(
            xml.contains(">Stream one<") && !xml.contains("Name of shared"),
            "{xml}"
        );
        assert!(
            !xml.contains("unwanted") && !xml.contains(">other<"),
            "{xml}"
        );
        assert_eq!((built.channels, built.programmes), (3, 3));
        assert!(built.warnings.is_empty(), "{:?}", built.warnings);
        // The same set gives the same document.
        let again = build(&ExportSpec::for_links("peer", &links, 3), &store, n).unwrap();
        assert_eq!(again.hash, built.hash);
    }

    #[test]
    fn stream_id_placeholder_falls_back_without_a_stream() {
        let n = 1_700_000_000;
        let store = store_with(&[(
            "sat",
            EpgSourceType::Eit,
            vec![
                snapshot("1", Some(service(7, "A")), &[]),
                snapshot("2", Some(service(8, "B")), &[]),
            ],
        )]);
        let mut s = spec(&["sat"]);
        s.channel_id = Some("{stream_id}".into());
        s.streams = vec![StreamLink {
            stream: "sa".into(),
            source: "sat".into(),
            channel: "1".into(),
            xmltv_id: None,
            name: None,
        }];
        let xml = plain(&build(&s, &store, n).unwrap());
        assert!(xml.contains("<channel id=\"sa\">"));
        assert!(xml.contains("<channel id=\"8.2.1\">"));
    }

    #[test]
    fn conflicting_ids_keep_the_first_and_name_both() {
        let n = 1_700_000_000;
        let store = store_with(&[
            (
                "a",
                EpgSourceType::Xmltv,
                vec![snapshot("x", None, &[(n, n + 60, "from a")])],
            ),
            (
                "b",
                EpgSourceType::Xmltv,
                vec![
                    snapshot("y", None, &[(n, n + 60, "from b")]),
                    snapshot("z", None, &[]),
                ],
            ),
        ]);
        let mut s = spec(&["a", "b"]);
        s.id_map = IdTable::from([("y".to_owned(), "x".to_owned())]);
        let built = build(&s, &store, n).unwrap();
        let xml = plain(&built);
        assert!(xml.contains("from a"));
        assert!(!xml.contains("from b"));
        assert_eq!(built.channels, 2);
        assert_eq!(built.warnings.len(), 1);
        let w = &built.warnings[0];
        assert!(w.contains("'y'") && w.contains("source 'b'"), "{w}");
        assert!(w.contains("'x'") && w.contains("source 'a'"), "{w}");
    }

    #[test]
    fn channel_list_and_window_limit_the_document() {
        let hour = 1_700_000_000 - 1_700_000_000 % 3600;
        let store = store_with(&[(
            "a",
            EpgSourceType::Xmltv,
            vec![
                snapshot(
                    "keep",
                    None,
                    &[
                        (hour - 7200, hour - 3600, "long gone"),
                        (hour + 60, hour + 600, "in"),
                        (hour + 8 * 86_400, hour + 8 * 86_400 + 60, "too far"),
                    ],
                ),
                snapshot("drop", None, &[(hour + 60, hour + 600, "other")]),
            ],
        )]);
        let mut s = spec(&["a"]);
        s.channels = ChannelFilter::List(BTreeSet::from(["keep".to_owned()]));
        let built = build(&s, &store, hour + 100).unwrap();
        let xml = plain(&built);
        assert!(xml.contains(">in<"));
        assert!(!xml.contains("long gone") && !xml.contains("too far") && !xml.contains("other"));
        assert!(!xml.contains("id=\"drop\""));
        assert_eq!((built.channels, built.programmes), (1, 1));
    }

    #[test]
    fn identical_data_gives_identical_documents() {
        let n = 1_700_000_000;
        let store = store_with(&[(
            "a",
            EpgSourceType::Xmltv,
            vec![snapshot("x", None, &[(n, n + 60, "t")])],
        )]);
        let s = spec(&["a"]);
        let first = build(&s, &store, n).unwrap();
        let second = build(&s, &store, n + 5).unwrap();
        assert_eq!(first.hash, second.hash);
        assert_eq!(first.gz, second.gz);
        assert_eq!(first.hash.len(), 32);
    }

    #[test]
    fn plain_and_gzip_files_are_written_atomically_with_the_same_document() {
        let n = 1_700_000_000;
        let store = store_with(&[(
            "a",
            EpgSourceType::Xmltv,
            vec![snapshot("x", None, &[(n, n + 60, "t")])],
        )]);
        let dir = std::env::temp_dir().join(format!("gammity-export-unit-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);

        let mut s = spec(&["a"]);
        s.file = Some(dir.join("sub").join("guide.xml"));
        let mut built = build(&s, &store, n).unwrap();
        commit_file(s.file.as_deref().unwrap(), false, &mut built).unwrap();
        let on_disk = fs::read_to_string(dir.join("sub").join("guide.xml")).unwrap();
        assert_eq!(on_disk, plain(&built));
        // No temporary file is left behind.
        let leftovers: Vec<_> = fs::read_dir(dir.join("sub"))
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .collect();
        assert_eq!(leftovers, vec!["guide.xml"]);

        s.gzip = true;
        s.file = Some(dir.join("guide.xml.gz"));
        let mut built = build(&s, &store, n).unwrap();
        commit_file(s.file.as_deref().unwrap(), true, &mut built).unwrap();
        let gz = fs::read(dir.join("guide.xml.gz")).unwrap();
        assert_eq!(gz, built.gz.to_vec());
        let _ = fs::remove_dir_all(&dir);
    }
}
