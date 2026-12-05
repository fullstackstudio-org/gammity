//! Programme files (`streams[].dvr.programme_files`): one file per finished programme of the
//! guide, cut from the DVR archive, and a `record.done` event with unit `programme` for each.
//!
//! A background task looks at every stream with programme files twice a minute. A programme
//! is due once its end with padding lies [`GRACE_S`] in the past (the recorder has written its
//! last segment by then) and it ended within the lookback window (at most [`LOOKBACK_S`], and
//! never further back than the retention of the files). A due programme of which something is
//! recorded and that has no file yet is written:
//!
//! 1. the segments of the padded range are read from the archive by the same feeds as the
//!    clip downloads (`archive-{from}-{duration}.ts` / `.mp4`);
//! 2. the bytes go to `.<name>.part` in the day directory, hashed with SHA-256 on the way;
//! 3. the file is synced and renamed to `<HHMMSS>-<title>.<ext>`, so a file with its final
//!    name is always complete;
//! 4. `record.done` is queued for the endpoints that want it.
//!
//! Whether a programme is done is read from the directory (a file whose name starts with the
//! programme's start time), so a restart neither loses nor repeats programmes. A programme
//! that fails is tried again on the next passes, at most [`MAX_ATTEMPTS`] times per run of the
//! server. The same pass deletes files older than `retention_h` and leftover `.part` files.

use std::collections::HashMap;
use std::io;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use gammity_config::model::{Config, DvrProgrammeFiles, ProgrammeFileFormat, Stream, StreamDvr};
use gammity_dvr::{
    ArchiveReader, ArchiveRemuxer, End, FeedOptions, Mp4ExportOptions, TimeRange, run_export,
    run_mp4_export,
};
use gammity_epg::{EpgStore, Programme};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use tokio::io::AsyncWriteExt;
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

use crate::ApiState;
use crate::dvr_programmes::{CatchupRange, Padding, catchup_range, covered_ms, merge_ranges, pick};
use crate::session_stats::record::rfc3339_ms;

/// Time between two passes.
const INTERVAL: Duration = Duration::from_secs(30);
/// A programme is written this long after its end with padding.
pub(crate) const GRACE_S: i64 = 60;
/// Programmes that ended longer ago than this are never written (also on the first pass after
/// the files were switched on).
pub(crate) const LOOKBACK_S: i64 = 6 * 3600;
/// Attempts per programme and run of the server.
const MAX_ATTEMPTS: u32 = 3;
/// A `.part` file this old is left over from a crash.
const STALE_PART_S: u64 = 3600;
/// Chunks in flight between the feed and the file.
const CHANNEL_CHUNKS: usize = 8;
/// Longest title part of a file name.
const MAX_SLUG: usize = 60;

/// The default directory of the programme files: `programmes` in the data directory.
#[must_use]
pub fn default_dir(config: &Config, config_path: &Path) -> PathBuf {
    gammity_config::history::data_dir(config, config_path).join("programmes")
}

/// The directory of the programme files of one stream's settings (not yet per stream).
#[must_use]
pub fn base_dir(files: &DvrProgrammeFiles, config: &Config, config_path: &Path) -> PathBuf {
    match &files.dir {
        Some(dir) if Path::new(dir).is_absolute() => PathBuf::from(dir),
        Some(dir) => config_path
            .parent()
            .map_or_else(|| PathBuf::from("."), Path::to_path_buf)
            .join(dir),
        None => default_dir(config, config_path),
    }
}

/// The title of a programme as a file name part: lowercase ASCII letters and digits, anything
/// else one `-`, at most [`MAX_SLUG`] characters; `programme` when nothing is left.
#[must_use]
pub(crate) fn slug(title: &str) -> String {
    let mut out = String::new();
    for c in title.chars() {
        let c = deunicode_char(c);
        if c.is_ascii_alphanumeric() {
            if out.len() >= MAX_SLUG {
                break;
            }
            out.push(c.to_ascii_lowercase());
        } else if !out.is_empty() && !out.ends_with('-') {
            out.push('-');
        }
    }
    while out.ends_with('-') {
        out.pop();
    }
    if out.is_empty() {
        "programme".to_owned()
    } else {
        out
    }
}

/// The plain letter of the common accented Latin letters, so `Één` becomes `een`.
fn deunicode_char(c: char) -> char {
    match c {
        'à'..='å' | 'À'..='Å' => 'a',
        'ç' | 'Ç' => 'c',
        'è'..='ë' | 'È'..='Ë' => 'e',
        'ì'..='ï' | 'Ì'..='Ï' => 'i',
        'ñ' | 'Ñ' => 'n',
        'ò'..='ö' | 'ø' | 'Ò'..='Ö' | 'Ø' => 'o',
        'ù'..='ü' | 'Ù'..='Ü' => 'u',
        'ý' | 'ÿ' | 'Ý' => 'y',
        other => other,
    }
}

/// `YYYY-MM-DD` and `HHMMSS` of a Unix second, UTC.
fn day_and_time(unix_s: i64) -> (String, String) {
    let days = unix_s.div_euclid(86_400);
    let secs = unix_s.rem_euclid(86_400);
    let (y, m, d) = civil_from_days(days);
    (
        format!("{y:04}-{m:02}-{d:02}"),
        format!("{:02}{:02}{:02}", secs / 3600, secs % 3600 / 60, secs % 60),
    )
}

/// The civil date of days since 1970-01-01 (Howard Hinnant's algorithm).
fn civil_from_days(z: i64) -> (i64, i64, i64) {
    let z = z + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    (if m <= 2 { y + 1 } else { y }, m, d)
}

/// Where the file of one programme goes, relative to the base directory:
/// `<stream>/<YYYY-MM-DD>/<HHMMSS>-<slug>.<ext>`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct FileName {
    /// `<stream>/<YYYY-MM-DD>`.
    pub day_dir: String,
    /// `<HHMMSS>-`: the prefix that marks the programme as done.
    pub prefix: String,
    /// `<HHMMSS>-<slug>.<ext>`.
    pub file: String,
}

impl FileName {
    /// The name of the file of `p` on `stream`.
    #[must_use]
    pub fn of(stream: &str, start_s: i64, title: &str, format: ProgrammeFileFormat) -> Self {
        let (day, time) = day_and_time(start_s);
        Self {
            day_dir: format!("{stream}/{day}"),
            prefix: format!("{time}-"),
            file: format!("{time}-{}.{}", slug(title), format.ext()),
        }
    }

    /// The path relative to the base directory.
    #[must_use]
    pub fn relative(&self) -> String {
        format!("{}/{}", self.day_dir, self.file)
    }
}

/// A programme that is due: its padded range and how much of it is recorded.
#[derive(Debug, Clone)]
pub(crate) struct Due {
    /// The programme.
    pub programme: Programme,
    /// The range of the file (programme with padding, cut to `max_clip_h`).
    pub range: CatchupRange,
    /// Milliseconds of the programme itself (without padding) that are recorded.
    pub covered_ms: i64,
}

/// The programmes of `programmes` that are due at `now_s`: ended (with padding) at least
/// [`GRACE_S`] ago, ended at most `lookback_s` ago, and with something recorded in `ranges`.
#[must_use]
pub(crate) fn due(
    programmes: &[Programme],
    ranges: &[TimeRange],
    now_s: i64,
    lookback_s: i64,
    padding: Padding,
    max_clip_h: u32,
) -> Vec<Due> {
    let ranges = merge_ranges(ranges.to_vec());
    programmes
        .iter()
        .filter(|p| p.stop > p.start)
        .filter(|p| p.stop + i64::from(padding.after_s) + GRACE_S <= now_s)
        .filter(|p| p.stop > now_s - lookback_s)
        .filter_map(|p| {
            let covered = covered_ms(&ranges, p.start * 1000, p.stop * 1000);
            (covered > 0).then(|| Due {
                programme: p.clone(),
                range: catchup_range(p, padding, max_clip_h),
                covered_ms: covered,
            })
        })
        .collect()
}

/// Whether `day` holds a finished file whose name starts with `prefix`.
fn has_file(day: &Path, prefix: &str) -> bool {
    std::fs::read_dir(day).is_ok_and(|entries| {
        entries.flatten().any(|e| {
            let name = e.file_name();
            let name = name.to_string_lossy();
            name.starts_with(prefix) && !name.ends_with(".part")
        })
    })
}

/// Deletes the files of `dir` (`<base>/<stream>`) that are older than `retention_s`, `.part`
/// files older than [`STALE_PART_S`], and day directories that end up empty. Returns how many
/// files were deleted.
pub(crate) fn prune(dir: &Path, retention_s: u64, now: SystemTime) -> usize {
    let Ok(days) = std::fs::read_dir(dir) else {
        return 0;
    };
    let mut deleted = 0;
    for day in days.flatten() {
        let day = day.path();
        if !day.is_dir() {
            continue;
        }
        let Ok(files) = std::fs::read_dir(&day) else {
            continue;
        };
        for f in files.flatten() {
            let path = f.path();
            let Ok(meta) = f.metadata() else { continue };
            if !meta.is_file() {
                continue;
            }
            let age = meta
                .modified()
                .ok()
                .and_then(|m| now.duration_since(m).ok())
                .map_or(0, |d| d.as_secs());
            let part = path
                .file_name()
                .is_some_and(|n| n.to_string_lossy().ends_with(".part"));
            let limit = if part { STALE_PART_S } else { retention_s };
            if age > limit && std::fs::remove_file(&path).is_ok() {
                deleted += 1;
            }
        }
        // Fails while the directory still holds something; that is fine.
        let _ = std::fs::remove_dir(&day);
    }
    deleted
}

/// Lowercase hex of `bytes`.
fn to_hex(bytes: &[u8]) -> String {
    use std::fmt::Write as _;
    bytes
        .iter()
        .fold(String::with_capacity(bytes.len() * 2), |mut s, b| {
            let _ = write!(s, "{b:02x}");
            s
        })
}

/// One file that was written.
#[derive(Debug, Clone)]
pub struct Written {
    /// The path relative to the base directory.
    pub path: String,
    /// The absolute path.
    pub full: PathBuf,
    /// Bytes.
    pub bytes: u64,
    /// SHA-256, lowercase hex.
    pub sha256: String,
    /// Wall-clock start of the first segment, Unix ms.
    pub from_ms: i64,
    /// Wall-clock end of the last segment, Unix ms.
    pub to_ms: i64,
}

/// Why a programme was not written.
#[derive(Debug)]
pub(crate) enum Skip {
    /// Nothing of the range is in the archive (any more).
    NothingRecorded,
    /// The archive has no MP4 form (its codecs), with the reason.
    Unsupported(String),
    /// The task was cancelled.
    Cancelled,
    /// Reading the archive or writing the file failed.
    Failed(io::Error),
}

/// Writes the file of `due` from `reader` to `base`/`name`.
///
/// # Errors
///
/// See [`Skip`].
pub(crate) async fn write_one(
    reader: &ArchiveReader,
    remuxer: &ArchiveRemuxer,
    base: &Path,
    name: &FileName,
    due: &Due,
    format: ProgrammeFileFormat,
    cancel: &CancellationToken,
) -> Result<Written, Skip> {
    let from_ms = due.range.from_s * 1000;
    let to_ms = from_ms + due.range.duration_s * 1000;
    let metas = reader
        .segments_async(from_ms, to_ms)
        .await
        .map_err(Skip::Failed)?;
    let (Some(first), Some(last)) = (metas.first().copied(), metas.last().copied()) else {
        return Err(Skip::NothingRecorded);
    };
    if format == ProgrammeFileFormat::Mp4
        && let Some(reason) = remuxer
            .probes(reader, std::slice::from_ref(&first))
            .await
            .map_err(Skip::Failed)?
            .first()
            .and_then(|p| p.unsupported.clone())
    {
        return Err(Skip::Unsupported(reason));
    }
    let day = base.join(&name.day_dir);
    tokio::fs::create_dir_all(&day)
        .await
        .map_err(Skip::Failed)?;
    let part = day.join(format!(".{}.part", name.file));
    let full = day.join(&name.file);
    let result = async {
        let mut file = tokio::fs::File::create(&part).await.map_err(Skip::Failed)?;
        let (tx, mut rx) = mpsc::channel(CHANNEL_CHUNKS);
        let feed_cancel = cancel.child_token();
        let feed = {
            let cancel = feed_cancel.clone();
            // The reader of the feed is the file; a slow disk is no reason to give up.
            let stall = Duration::from_secs(300);
            async move {
                let end = match format {
                    ProgrammeFileFormat::Ts => {
                        let opts = FeedOptions {
                            stall,
                            ..FeedOptions::default()
                        };
                        run_export(reader, &metas, &tx, &cancel, opts).await
                    }
                    ProgrammeFileFormat::Mp4 => {
                        let opts = Mp4ExportOptions {
                            stall,
                            ..Mp4ExportOptions::default()
                        };
                        run_mp4_export(remuxer, reader, &metas, &tx, &cancel, &opts).await
                    }
                };
                // Closing the channel ends the writer.
                drop(tx);
                end
            }
        };
        let write = async {
            let mut hasher = Sha256::new();
            let mut bytes = 0u64;
            while let Some(chunk) = rx.recv().await {
                hasher.update(&chunk);
                bytes += chunk.len() as u64;
                if let Err(e) = file.write_all(&chunk).await {
                    feed_cancel.cancel();
                    return Err(e);
                }
            }
            file.flush().await?;
            file.sync_all().await?;
            Ok((bytes, to_hex(&hasher.finalize())))
        };
        let (end, written) = tokio::join!(feed, write);
        let (bytes, sha256) = written.map_err(Skip::Failed)?;
        match end {
            End::Finished => {}
            End::Cancelled | End::ClientGone => return Err(Skip::Cancelled),
            End::SlowConsumer => {
                return Err(Skip::Failed(io::Error::other("the disk is too slow")));
            }
            End::Failed(e) => return Err(Skip::Failed(e)),
        }
        if bytes == 0 {
            return Err(Skip::NothingRecorded);
        }
        tokio::fs::rename(&part, &full)
            .await
            .map_err(Skip::Failed)?;
        Ok(Written {
            path: name.relative(),
            full: full.clone(),
            bytes,
            sha256,
            from_ms: first.start_ms,
            to_ms: last.end_ms(),
        })
    }
    .await;
    if result.is_err() {
        let _ = tokio::fs::remove_file(&part).await;
    }
    result
}

/// The `record.done` event of a written programme file.
#[must_use]
pub(crate) fn event(
    stream: &Stream,
    files: &DvrProgrammeFiles,
    due: &Due,
    written: &Written,
) -> Value {
    let p = &due.programme;
    let language = stream.epg.as_ref().and_then(|e| e.language.as_deref());
    let len_ms = (p.stop - p.start) * 1000;
    let full = due.covered_ms + 1000 >= len_ms;
    let mut e = json!({
        "event": "record.done",
        "unit": "programme",
        "stream": stream.id,
        "archive": stream.id,
        "from": rfc3339_ms(written.from_ms),
        "to": rfc3339_ms(written.to_ms),
        "duration_ms": (written.to_ms - written.from_ms).max(0),
        "bytes": written.bytes,
        "path": written.path,
        "sha256": written.sha256,
        "format": files.format.ext(),
        "title": pick(&p.titles, language),
        "programme": {
            "start": rfc3339_ms(p.start * 1000),
            "stop": rfc3339_ms(p.stop * 1000),
        },
        "recorded": if full { "full" } else { "partial" },
        "recorded_s": due.covered_ms / 1000,
    });
    if let Some(sub) = pick(&p.sub_titles, language) {
        e["sub_title"] = Value::String(sub);
    }
    if let Some(epg) = &stream.epg {
        e["epg"] = json!({ "source": epg.source, "channel": epg.channel });
    }
    if let Some(n) = p.episode_nums.first() {
        e["programme"]["episode_num"] = Value::String(n.value.to_string());
    }
    e
}

/// What one stream's pass needs.
struct StreamJob<'a> {
    stream: &'a Stream,
    dvr: &'a StreamDvr,
    files: &'a DvrProgrammeFiles,
}

/// The programme writer: its remuxer and the failures of this run.
#[derive(Debug, Default)]
pub struct Writer {
    remuxer: ArchiveRemuxer,
    /// Failed attempts per stream and programme start.
    failures: HashMap<(String, i64), u32>,
}

/// Unix seconds now.
fn now_s() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_secs()).unwrap_or(i64::MAX))
}

impl Writer {
    /// A writer with nothing failed yet.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// One pass over every stream with programme files at `now_s`: prunes, then writes what is
    /// due. Returns the files written.
    pub async fn pass(
        &mut self,
        api: &ApiState,
        now_s: i64,
        cancel: &CancellationToken,
    ) -> Vec<Written> {
        let mut out = Vec::new();
        let Some(manager) = api.dvr().and_then(gammity_dvr::DvrHandle::get) else {
            return out;
        };
        let Some(epg) = api.epg() else { return out };
        let store = api.config().clone();
        let config = store.effective();
        let jobs: Vec<StreamJob<'_>> = config
            .streams
            .iter()
            .filter_map(|stream| {
                let dvr = stream.dvr.as_ref()?;
                let files = dvr.programme_files.as_ref()?;
                Some(StreamJob { stream, dvr, files })
            })
            .collect();
        for job in jobs {
            if cancel.is_cancelled() {
                break;
            }
            let base = base_dir(job.files, &config, store.path());
            let dir = base.join(&job.stream.id);
            let retention_s = u64::from(job.files.retention_h) * 3600;
            let pruned = {
                let dir = dir.clone();
                tokio::task::spawn_blocking(move || prune(&dir, retention_s, SystemTime::now()))
                    .await
                    .unwrap_or(0)
            };
            if pruned > 0 {
                tracing::debug!(stream = %job.stream.id, files = pruned, "old programme files deleted");
            }
            if !job.files.enabled {
                continue;
            }
            let Some(reader) = manager.reader(&job.stream.id) else {
                continue;
            };
            out.extend(
                self.stream_pass(api, &job, &reader, epg.store(), &base, now_s, cancel)
                    .await,
            );
        }
        out
    }

    #[allow(clippy::too_many_arguments)]
    async fn stream_pass(
        &mut self,
        api: &ApiState,
        job: &StreamJob<'_>,
        reader: &ArchiveReader,
        store: &EpgStore,
        base: &Path,
        now_s: i64,
        cancel: &CancellationToken,
    ) -> Vec<Written> {
        let mut out = Vec::new();
        let Some(epg) = job.stream.epg.as_ref() else {
            return out;
        };
        let retention_s = i64::from(job.files.retention_h) * 3600;
        let lookback_s = LOOKBACK_S.min(retention_s);
        let Some(programmes) =
            store.programmes_between(&epg.source, &epg.channel, now_s - lookback_s, now_s)
        else {
            return out;
        };
        let ranges = match reader.ranges_async().await {
            Ok(r) => r,
            Err(e) => {
                tracing::warn!(stream = %job.stream.id, error = %e, "reading the DVR ranges failed");
                return out;
            }
        };
        let padding = Padding::of(job.dvr);
        for due in due(
            &programmes,
            &ranges,
            now_s,
            lookback_s,
            padding,
            job.dvr.max_clip_h,
        ) {
            if cancel.is_cancelled() {
                break;
            }
            let p = &due.programme;
            let key = (job.stream.id.clone(), p.start);
            if self.failures.get(&key).is_some_and(|n| *n >= MAX_ATTEMPTS) {
                continue;
            }
            let language = epg.language.as_deref();
            let title = pick(&p.titles, language).unwrap_or_default();
            let name = FileName::of(&job.stream.id, p.start, &title, job.files.format);
            let day = base.join(&name.day_dir);
            let prefix = name.prefix.clone();
            let done = tokio::task::spawn_blocking(move || has_file(&day, &prefix))
                .await
                .unwrap_or(true);
            if done {
                continue;
            }
            match write_one(
                reader,
                &self.remuxer,
                base,
                &name,
                &due,
                job.files.format,
                cancel,
            )
            .await
            {
                Ok(written) => {
                    tracing::info!(
                        stream = %job.stream.id,
                        path = %written.full.display(),
                        bytes = written.bytes,
                        "programme file written"
                    );
                    let event = event(job.stream, job.files, &due, &written);
                    crate::hooks::record::deliver_programme(
                        api.hook_notify(),
                        &api.config().config(),
                        &job.stream.id,
                        event,
                    );
                    self.failures.remove(&key);
                    out.push(written);
                }
                Err(Skip::Cancelled) => break,
                Err(Skip::NothingRecorded) => {
                    // Retention removed it meanwhile: nothing to try again.
                    self.failures.insert(key, MAX_ATTEMPTS);
                }
                Err(Skip::Unsupported(reason)) => {
                    tracing::warn!(stream = %job.stream.id, %reason, "programme files in MP4 need H.264, HEVC or AAC; this archive has none");
                    self.failures.insert(key, MAX_ATTEMPTS);
                }
                Err(Skip::Failed(e)) => {
                    tracing::warn!(stream = %job.stream.id, error = %e, "writing a programme file failed");
                    *self.failures.entry(key).or_insert(0) += 1;
                }
            }
        }
        out
    }
}

/// Starts the programme writer; it ends with `cancel`.
pub fn start(api: &ApiState, cancel: CancellationToken) {
    let Ok(runtime) = tokio::runtime::Handle::try_current() else {
        return;
    };
    if api.dvr().is_none() {
        return;
    }
    let api = api.clone();
    runtime.spawn(async move {
        let mut writer = Writer::new();
        loop {
            tokio::select! {
                () = cancel.cancelled() => return,
                () = tokio::time::sleep(INTERVAL) => {}
            }
            writer.pass(&api, now_s(), &cancel).await;
        }
    });
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use std::sync::Arc;

    use super::*;
    use gammity_epg::LangText;

    const T: i64 = 1_796_000_400;

    fn programme(start: i64, stop: i64) -> Programme {
        Programme {
            channel: Arc::from("c"),
            start,
            stop,
            titles: Box::new([LangText {
                lang: None,
                text: "News".into(),
            }]),
            sub_titles: Box::default(),
            descs: Box::default(),
            categories: Box::default(),
            rating: None,
            episode_nums: Box::default(),
        }
    }

    fn range(from_s: i64, to_s: i64) -> TimeRange {
        TimeRange {
            start_ms: from_s * 1000,
            end_ms: to_s * 1000,
        }
    }

    const PAD: Padding = Padding {
        before_s: 60,
        after_s: 120,
    };

    #[test]
    fn a_programme_is_due_a_minute_after_its_padded_end() {
        let list = [programme(T, T + 600)];
        let rec = [range(T - 3600, T + 3600)];
        let end = T + 600 + 120 + GRACE_S;
        assert!(due(&list, &rec, end - 1, LOOKBACK_S, PAD, 6).is_empty());
        let d = due(&list, &rec, end, LOOKBACK_S, PAD, 6);
        assert_eq!(d.len(), 1);
        assert_eq!(d[0].range.from_s, T - 60);
        assert_eq!(d[0].range.duration_s, 600 + 60 + 120);
        assert_eq!(d[0].covered_ms, 600_000);
    }

    #[test]
    fn unrecorded_and_old_programmes_are_not_due() {
        let list = [
            programme(T, T + 600),
            programme(T + 600, T + 1200),
            programme(T + 1200, T + 1200),
        ];
        // Only the first one is recorded, partly.
        let rec = [range(T + 300, T + 600)];
        let now = T + 1200 + 3600;
        let d = due(&list, &rec, now, LOOKBACK_S, PAD, 6);
        assert_eq!(d.len(), 1);
        assert_eq!(d[0].programme.start, T);
        assert_eq!(d[0].covered_ms, 300_000);
        // Past the lookback.
        assert!(due(&list, &rec, T + 600 + 3600, 3600, PAD, 6).is_empty());
    }

    #[test]
    fn names_carry_the_utc_day_the_start_and_the_title() {
        // 2026-12-01 12:34:56 UTC.
        let t = 1_796_128_496;
        let n = FileName::of("news", t, "Het Journaal: Één", ProgrammeFileFormat::Mp4);
        assert_eq!(n.day_dir, "news/2026-12-01");
        assert_eq!(n.prefix, "123456-");
        assert_eq!(n.file, "123456-het-journaal-een.mp4");
        assert_eq!(n.relative(), "news/2026-12-01/123456-het-journaal-een.mp4");
        assert_eq!(slug("!!!"), "programme");
        assert_eq!(slug(""), "programme");
        assert_eq!(slug(&"x".repeat(100)).len(), MAX_SLUG);
        assert_eq!(day_and_time(0), ("1970-01-01".into(), "000000".into()));
    }

    #[test]
    fn prune_deletes_old_files_stale_parts_and_empty_days() {
        let tmp = gammity_dvr::testing::TempDir::new("programme-prune");
        let dir = tmp.path().join("news");
        let old_day = dir.join("2026-11-01");
        let new_day = dir.join("2026-12-01");
        std::fs::create_dir_all(&old_day).unwrap();
        std::fs::create_dir_all(&new_day).unwrap();
        std::fs::write(old_day.join("100000-a.ts"), b"a").unwrap();
        std::fs::write(new_day.join("100000-b.ts"), b"b").unwrap();
        std::fs::write(new_day.join(".110000-c.ts.part"), b"c").unwrap();
        // Two hours later, with a retention of three hours: only the part file is old enough.
        let later = SystemTime::now() + Duration::from_secs(2 * 3600);
        assert_eq!(prune(&dir, 3 * 3600, later), 1);
        assert!(new_day.join("100000-b.ts").exists());
        assert!(!new_day.join(".110000-c.ts.part").exists());
        // A day later everything is past the retention, and the days go too.
        let later = SystemTime::now() + Duration::from_secs(26 * 3600);
        assert_eq!(prune(&dir, 3 * 3600, later), 2);
        assert!(!old_day.exists() && !new_day.exists());
        assert!(!has_file(&dir, "nothing"));
    }

    #[test]
    fn a_finished_file_marks_the_programme_done_a_part_file_does_not() {
        let tmp = gammity_dvr::testing::TempDir::new("programme-done");
        let day = tmp.path().join("d");
        std::fs::create_dir_all(&day).unwrap();
        std::fs::write(day.join(".120000-x.ts.part"), b"").unwrap();
        assert!(!has_file(&day, "120000-"));
        std::fs::write(day.join("120000-other-title.ts"), b"").unwrap();
        assert!(has_file(&day, "120000-"));
        assert!(!has_file(&day, "120001-"));
    }
}
