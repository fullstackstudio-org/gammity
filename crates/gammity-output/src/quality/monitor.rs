//! The monitor task of one stream: reads the stream bus, runs the keyframe checks and the
//! long-running ffmpeg, and feeds the [`QualityHandle`]. See the module documentation of
//! [`super`].

use std::collections::HashSet;
use std::path::PathBuf;
use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;

use bytes::Bytes;
use gammity_config::model::{AudioCheck, EffectiveQuality, VideoCheck};
use gammity_core::{BusRx, RecvError, StreamId, SupervisorView, TsChunk};
use gammity_segment::KeyframeGrabber;
use gammity_segment::psi::PsiTracker;
use gammity_ts::packet::TS_PACKET_SIZE;
use gammity_ts::{Codec, Pmt, StreamKind};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, Command};
use tokio::sync::mpsc;
use tokio::task::JoinHandle;
use tokio::time::Instant;
use tokio_util::sync::CancellationToken;

use super::parse::{FfEvent, parse_line};
use super::{QualityHandle, unix_ms};
use crate::preview::find_in_path;

/// Chunks queued for the ffmpeg writer; more are dropped (for the monitor only).
const FEED_QUEUE: usize = 512;
/// Without data for this long the stream counts as stopped: ffmpeg is stopped and open
/// conditions end.
const NO_DATA: Duration = Duration::from_secs(5);
/// A fragment older than this is not checked.
const MAX_FRAGMENT_AGE: Duration = Duration::from_secs(10);
/// Most video bytes the keyframe grabber holds.
const MAX_FRAGMENT_BYTES: usize = 4 * 1024 * 1024;
/// Longest a keyframe check may take.
const CHECK_TIMEOUT: Duration = Duration::from_secs(5);
/// Size of the grey picture of a keyframe check.
pub(crate) const LUMA_WIDTH: usize = 64;
/// See [`LUMA_WIDTH`].
pub(crate) const LUMA_HEIGHT: usize = 36;
/// First restart delay of ffmpeg; doubles up to [`MAX_BACKOFF`].
const MIN_BACKOFF: Duration = Duration::from_secs(1);
/// Longest restart delay.
const MAX_BACKOFF: Duration = Duration::from_secs(30);
/// An ffmpeg that ran this long resets the backoff.
const STABLE_RUN: Duration = Duration::from_secs(60);
/// An ffmpeg that ran this long (or reported something) counts as working.
const WORKING_AFTER: Duration = Duration::from_secs(10);
/// Most audio tracks checked per stream.
const MAX_TRACKS: usize = 8;
/// Niceness of the ffmpeg processes.
const NICE_LEVEL: &str = "10";
/// Keyframe checks that fail in a row before the picture checks count as unavailable.
const CHECK_FAILURES: u32 = 3;

/// What is checked, from the PMT and the settings.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub(crate) struct Selection {
    /// Video PID and codec.
    pub video: Option<(u16, Codec)>,
    /// Audio tracks: PID, language, codec name.
    pub audio: Vec<(u16, Option<String>, String)>,
}

impl Selection {
    fn pids(&self, q: &EffectiveQuality) -> HashSet<u16> {
        let mut out = HashSet::new();
        if q.video == VideoCheck::Full
            && let Some((pid, _)) = self.video
        {
            out.insert(pid);
        }
        if q.audio != AudioCheck::Off {
            out.extend(self.audio.iter().map(|(p, _, _)| *p));
        }
        out
    }
}

/// The codec as ffmpeg calls it.
fn codec_name(c: Codec) -> String {
    match c {
        Codec::Mpeg1Video => "mpeg1video".into(),
        Codec::Mpeg2Video => "mpeg2video".into(),
        Codec::Mpeg4Video => "mpeg4".into(),
        Codec::H264 => "h264".into(),
        Codec::Hevc => "hevc".into(),
        Codec::Mpeg1Audio | Codec::Mpeg2Audio => "mp2".into(),
        Codec::AacAdts => "aac".into(),
        Codec::AacLatm => "aac_latm".into(),
        Codec::Ac3 => "ac3".into(),
        Codec::Eac3 => "eac3".into(),
        Codec::Dts => "dts".into(),
        other => format!("{other:?}").to_lowercase(),
    }
}

/// Picks the tracks to check from the PMT.
pub(crate) fn select(pmt: &Pmt, q: &EffectiveQuality) -> Selection {
    let videos: Vec<_> = pmt
        .streams
        .iter()
        .filter(|s| s.kind() == StreamKind::Video)
        .collect();
    let video = q
        .video_pid
        .and_then(|p| videos.iter().find(|s| s.pid == p))
        .or_else(|| videos.first())
        .map(|s| (s.pid, s.codec()));
    let audio = pmt
        .streams
        .iter()
        .filter(|s| s.kind() == StreamKind::Audio)
        .map(|s| {
            let lang = s
                .language()
                .and_then(|l| l.as_str().map(|x| x.to_ascii_lowercase()));
            (s.pid, lang, codec_name(s.codec()))
        })
        .filter(|(pid, lang, _)| {
            if !q.audio_pids.is_empty() {
                q.audio_pids.contains(pid)
            } else if !q.audio_languages.is_empty() {
                lang.as_ref().is_some_and(|l| q.audio_languages.contains(l))
            } else {
                true
            }
        })
        .take(MAX_TRACKS)
        .collect();
    Selection { video, audio }
}

fn fmt_num(v: f64) -> String {
    let s = format!("{v:.3}");
    s.trim_end_matches('0').trim_end_matches('.').to_owned()
}

/// The ffmpeg arguments of the long-running process (after the program), or `None` when it
/// has nothing to do.
pub(crate) fn ffmpeg_args(sel: &Selection, q: &EffectiveQuality) -> Option<Vec<String>> {
    let mut graph = Vec::new();
    let mut outputs = Vec::new();
    if q.video == VideoCheck::Full
        && let Some((pid, _)) = sel.video
    {
        graph.push(format!(
            "[0:i:{pid}]blackdetect@vb=d={d}:pix_th={th},metadata@vm=mode=print,\
             freezedetect@vf=n=-60dB:d={fd}[vo]",
            d = fmt_num(q.black_min_duration_s.min(1.0)),
            th = fmt_num(q.black_threshold),
            fd = fmt_num(q.freeze_min_duration_s),
        ));
        outputs.push("[vo]".to_owned());
    }
    if q.audio != AudioCheck::Off {
        for (pid, _, _) in &sel.audio {
            let mut chain = format!(
                "[0:i:{pid}]silencedetect@s{pid}=n={n}dB:d={d},ametadata@m{pid}=mode=print",
                n = fmt_num(q.silence_threshold_db),
                d = fmt_num(q.silence_min_duration_s),
            );
            if q.audio == AudioCheck::Loudness {
                chain.push_str(&format!(",ebur128@l{pid}=peak=true"));
            }
            chain.push_str(&format!("[a{pid}]"));
            graph.push(chain);
            outputs.push(format!("[a{pid}]"));
        }
    }
    if outputs.is_empty() {
        return None;
    }
    let mut args: Vec<String> = [
        "-hide_banner",
        "-nostats",
        "-nostdin",
        "-loglevel",
        "info",
        "-analyzeduration",
        "3000000",
        "-f",
        "mpegts",
        "-i",
        "pipe:0",
        "-filter_complex",
    ]
    .iter()
    .map(|s| (*s).to_owned())
    .collect();
    args.push(graph.join(";"));
    // One null output per chain: no interleaving between them, so one track cannot hold up
    // another.
    for o in outputs {
        args.extend(["-map".to_owned(), o, "-f".to_owned(), "null".to_owned()]);
        args.push("-".to_owned());
    }
    Some(args)
}

fn command(program: &PathBuf, nice: Option<&PathBuf>) -> Command {
    let mut cmd = match nice {
        Some(nice) => {
            let mut c = Command::new(nice);
            c.args(["-n", NICE_LEVEL]).arg(program);
            c
        }
        None => Command::new(program),
    };
    cmd.kill_on_drop(true);
    cmd
}

/// Decodes the keyframe fragment into a [`LUMA_WIDTH`]x[`LUMA_HEIGHT`] grey picture.
async fn decode_luma(
    program: PathBuf,
    nice: Option<PathBuf>,
    fragment: Vec<Bytes>,
) -> Result<Vec<u8>, String> {
    let mut cmd = command(&program, nice.as_ref());
    // One decoder thread and only keyframes: the fragment holds one keyframe and a few
    // pictures after it, and ffmpeg's start-up already costs more than the decode.
    cmd.args(["-hide_banner", "-nostdin", "-loglevel", "error"])
        .args(["-threads", "1", "-skip_frame", "nokey", "-f", "mpegts"])
        .args(["-i", "pipe:0", "-map", "0:v:0", "-frames:v", "1", "-vf"])
        .arg(format!(
            "scale={LUMA_WIDTH}:{LUMA_HEIGHT}:flags=area,format=gray"
        ))
        .args(["-f", "rawvideo", "pipe:1"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = cmd
        .spawn()
        .map_err(|e| format!("cannot start ffmpeg: {e}"))?;
    let (Some(mut stdin), Some(mut stdout), Some(mut stderr)) =
        (child.stdin.take(), child.stdout.take(), child.stderr.take())
    else {
        return Err("no pipes".into());
    };
    let feed = async move {
        for part in fragment {
            if stdin.write_all(&part).await.is_err() {
                break;
            }
        }
        drop(stdin);
    };
    let read_out = async {
        let mut out = Vec::new();
        let _ = (&mut stdout)
            .take((LUMA_WIDTH * LUMA_HEIGHT) as u64 + 1)
            .read_to_end(&mut out)
            .await;
        out
    };
    let read_err = async {
        let mut err = Vec::new();
        let _ = (&mut stderr).take(4096).read_to_end(&mut err).await;
        err
    };
    let run = async {
        let ((), out, err) = tokio::join!(feed, read_out, read_err);
        let status = child.wait().await;
        (out, err, status)
    };
    let Ok((out, err, status)) = tokio::time::timeout(CHECK_TIMEOUT, run).await else {
        let _ = child.kill().await;
        return Err("ffmpeg did not finish in time".into());
    };
    let status = status.map_err(|e| e.to_string())?;
    if out.len() != LUMA_WIDTH * LUMA_HEIGHT {
        let text = String::from_utf8_lossy(&err);
        let last = text.trim().lines().last().unwrap_or("").to_owned();
        return Err(if last.is_empty() {
            format!("ffmpeg returned {} bytes ({status})", out.len())
        } else {
            last
        });
    }
    Ok(out)
}

/// What the stderr reader passes on.
enum FfMsg {
    Event(FfEvent),
    /// A line that looks like an error (kept for the reason when ffmpeg exits).
    Error(String),
}

/// The long-running ffmpeg.
struct Proc {
    child: Child,
    feed: mpsc::Sender<Bytes>,
    msgs: mpsc::Receiver<FfMsg>,
    pids: HashSet<u16>,
    selection: Selection,
    started: Instant,
    working: bool,
    last_error: Option<String>,
    writer: JoinHandle<()>,
}

impl Proc {
    fn spawn(
        program: &PathBuf,
        nice: Option<&PathBuf>,
        sel: &Selection,
        q: &EffectiveQuality,
    ) -> Result<Option<Self>, String> {
        let Some(args) = ffmpeg_args(sel, q) else {
            return Ok(None);
        };
        let mut cmd = command(program, nice);
        cmd.args(&args)
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::piped());
        let mut child = cmd
            .spawn()
            .map_err(|e| format!("cannot start ffmpeg: {e}"))?;
        let (Some(mut stdin), Some(stderr)) = (child.stdin.take(), child.stderr.take()) else {
            return Err("no pipes".into());
        };
        let (feed, mut rx) = mpsc::channel::<Bytes>(FEED_QUEUE);
        let writer = tokio::spawn(async move {
            while let Some(data) = rx.recv().await {
                if stdin.write_all(&data).await.is_err() {
                    break;
                }
            }
        });
        let (tx, msgs) = mpsc::channel(256);
        tokio::spawn(async move {
            let mut lines = BufReader::new(stderr).lines();
            while let Ok(Some(line)) = lines.next_line().await {
                let msg = if let Some(ev) = parse_line(&line) {
                    FfMsg::Event(ev)
                } else if line.contains("rror") || line.contains("nvalid") {
                    FfMsg::Error(line.trim().to_owned())
                } else {
                    continue;
                };
                if tx.send(msg).await.is_err() {
                    break;
                }
            }
        });
        Ok(Some(Self {
            child,
            feed,
            msgs,
            pids: sel.pids(q),
            selection: sel.clone(),
            started: Instant::now(),
            working: false,
            last_error: None,
            writer,
        }))
    }

    async fn kill(mut self) {
        self.writer.abort();
        let _ = self.child.kill().await;
    }
}

/// The monitor of one stream.
pub(crate) struct Monitor {
    pub stream: StreamId,
    pub quality: EffectiveQuality,
    pub ffmpeg: Option<PathBuf>,
    pub view: SupervisorView,
    pub handle: Arc<QualityHandle>,
    pub cancel: CancellationToken,
}

async fn recv(bus: &mut Option<BusRx>) -> Result<TsChunk, RecvError> {
    match bus {
        Some(b) => b.recv().await,
        None => std::future::pending().await,
    }
}

async fn next_msg(p: &mut Option<Proc>) -> Option<FfMsg> {
    match p {
        Some(p) => p.msgs.recv().await,
        None => std::future::pending().await,
    }
}

async fn check_done(
    c: &mut Option<JoinHandle<Result<Vec<u8>, String>>>,
) -> Result<Vec<u8>, String> {
    match c {
        Some(h) => {
            let r = h.await.unwrap_or_else(|e| Err(e.to_string()));
            *c = None;
            r
        }
        None => std::future::pending().await,
    }
}

impl Monitor {
    pub(crate) async fn run(self) {
        let Some(program) = self.ffmpeg.clone() else {
            self.handle.set_unavailable(Some(
                "ffmpeg was not found; install it or set settings.ffmpeg_path".to_owned(),
            ));
            self.cancel.cancelled().await;
            return;
        };
        let nice = find_in_path("nice");
        let q = self.quality.clone();
        let handle = Arc::clone(&self.handle);
        handle.set_unavailable(Some("waiting for the stream".to_owned()));

        let mut bus: Option<BusRx> = None;
        let mut psi = PsiTracker::new();
        let mut psi_packets = Bytes::new();
        let mut selection: Option<Selection> = None;
        let mut grabber =
            (q.video == VideoCheck::Keyframes).then(|| KeyframeGrabber::new(MAX_FRAGMENT_BYTES));
        let mut proc: Option<Proc> = None;
        let mut backoff = MIN_BACKOFF;
        let mut retry_at: Option<Instant> = None;
        let mut check: Option<JoinHandle<Result<Vec<u8>, String>>> = None;
        let mut last_checked: Option<(usize, usize)> = None;
        let mut check_failures = 0u32;
        let mut last_data: Option<Instant> = None;
        let mut stopped = true;
        let mut tick = tokio::time::interval(Duration::from_secs(1));
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        let mut kf_tick =
            tokio::time::interval(Duration::from_secs(u64::from(q.keyframe_interval_s)));
        kf_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);

        loop {
            tokio::select! {
                biased;
                () = self.cancel.cancelled() => break,
                received = recv(&mut bus) => match received {
                    Ok(chunk) => {
                        last_data = Some(Instant::now());
                        if stopped {
                            stopped = false;
                            if selection.is_some() {
                                retry_at = Some(Instant::now());
                            }
                        }
                        let mut psi_changed = false;
                        for p in chunk.packets() {
                            psi.push(p);
                        }
                        let packets = psi.packets();
                        if packets != psi_packets {
                            psi_packets = packets;
                            psi_changed = true;
                        }
                        if psi_changed && let Some(pmt) = psi.pmt() {
                            let sel = select(pmt, &q);
                            if selection.as_ref() != Some(&sel) {
                                handle.set_video_pid(sel.video.map(|(p, _)| p));
                                handle.update(|t| {
                                    t.set_tracks(sel.audio.clone());
                                    Vec::new()
                                });
                                let has_work = (q.video == VideoCheck::Keyframes
                                    && sel.video.is_some())
                                    || !sel.pids(&q).is_empty();
                                if has_work {
                                    handle.set_unavailable(None);
                                } else {
                                    handle.set_unavailable(Some(
                                        "nothing to check: the program has no matching video or audio"
                                            .to_owned(),
                                    ));
                                }
                                if proc.as_ref().is_some_and(|p| p.selection != sel) {
                                    if let Some(p) = proc.take() {
                                        p.kill().await;
                                    }
                                    handle.update(|t| {
                                        t.interrupt(unix_ms(), "the program changed")
                                    });
                                }
                                selection = Some(sel);
                                if proc.is_none() {
                                    retry_at = Some(Instant::now());
                                }
                            }
                        }
                        if let Some(g) = grabber.as_mut() {
                            g.push(chunk.data());
                        }
                        if let Some(p) = proc.as_mut() {
                            let data = filter(&chunk, &p.pids, &psi);
                            if !data.is_empty()
                                && p.feed.try_send(data).is_err()
                            {
                                handle.add_dropped(1);
                            }
                        }
                    }
                    Err(RecvError::Lagged(n)) => {
                        handle.add_dropped(n);
                        if let Some(g) = grabber.as_mut() {
                            g.discontinuity();
                        }
                    }
                    Err(RecvError::Closed) => bus = None,
                },
                msg = next_msg(&mut proc) => match msg {
                    Some(FfMsg::Event(ev)) => {
                        if let Some(p) = proc.as_mut() {
                            p.working = true;
                        }
                        handle.update(|t| t.on_ff(ev, unix_ms()));
                    }
                    Some(FfMsg::Error(line)) => {
                        if let Some(p) = proc.as_mut() {
                            p.last_error = Some(line);
                        }
                    }
                    None => {
                        // stderr closed: ffmpeg exited.
                        if let Some(mut p) = proc.take() {
                            let status = p.child.wait().await;
                            let ran = p.started.elapsed();
                            let why = p.last_error.clone().unwrap_or_else(|| match status {
                                Ok(s) => format!("exit {s}"),
                                Err(e) => e.to_string(),
                            });
                            let working = p.working;
                            p.kill().await;
                            if ran >= STABLE_RUN {
                                backoff = MIN_BACKOFF;
                            }
                            tracing::warn!(stream = %self.stream, "quality ffmpeg exited after {:.1} s: {why}; restarting in {} s", ran.as_secs_f64(), backoff.as_secs());
                            handle.update(|t| t.interrupt(unix_ms(), "the quality checks restarted"));
                            handle.add_restart();
                            if !working {
                                handle.set_unavailable(Some(format!("ffmpeg failed: {why}")));
                            }
                            retry_at = Some(Instant::now() + backoff);
                            backoff = (backoff * 2).min(MAX_BACKOFF);
                        }
                    }
                },
                result = check_done(&mut check) => match result {
                    Ok(luma) => {
                        check_failures = 0;
                        handle.update(|t| t.on_luma(&luma, unix_ms()));
                        if proc.is_none() && handle.is_unavailable() && !stopped {
                            handle.set_unavailable(None);
                        }
                    }
                    Err(e) => {
                        check_failures += 1;
                        tracing::debug!(stream = %self.stream, "keyframe check failed: {e}");
                        if check_failures == CHECK_FAILURES {
                            tracing::warn!(stream = %self.stream, "keyframe checks keep failing: {e}");
                            if proc.is_none() {
                                handle.set_unavailable(Some(format!("keyframe checks fail: {e}")));
                            }
                        }
                    }
                },
                _ = kf_tick.tick() => {
                    if check.is_none()
                        && !stopped
                        && let Some(g) = grabber.as_ref()
                        && let Some(fragment) = g.fragment(MAX_FRAGMENT_AGE)
                    {
                        let id = fragment
                            .get(1)
                            .map(|b| (b.as_ptr() as usize, b.len()));
                        if id != last_checked {
                            last_checked = id;
                            check = Some(tokio::spawn(decode_luma(
                                program.clone(),
                                nice.clone(),
                                fragment,
                            )));
                        }
                    }
                }
                _ = tick.tick() => {
                    let now = Instant::now();
                    if bus.is_none() {
                        bus = self.view.stream(&self.stream).map(|s| s.bus.subscribe());
                    }
                    if !stopped && last_data.is_none_or(|t| now.duration_since(t) >= NO_DATA) {
                        stopped = true;
                        if let Some(p) = proc.take() {
                            p.kill().await;
                        }
                        if let Some(g) = grabber.as_mut() {
                            g.discontinuity();
                        }
                        retry_at = None;
                        handle.update(|t| t.interrupt(unix_ms(), "the stream stopped sending"));
                        handle.set_unavailable(Some("no data from the stream".to_owned()));
                    }
                    if let Some(p) = proc.as_mut()
                        && !p.working
                        && p.started.elapsed() >= WORKING_AFTER
                    {
                        p.working = true;
                    }
                    if proc.as_ref().is_some_and(|p| p.working) && handle.is_unavailable() && !stopped {
                        handle.set_unavailable(None);
                    }
                    if proc.is_none()
                        && !stopped
                        && retry_at.is_some_and(|t| now >= t)
                        && let Some(sel) = selection.as_ref()
                    {
                        retry_at = None;
                        match Proc::spawn(&program, nice.as_ref(), sel, &q) {
                            Ok(p) => proc = p,
                            Err(e) => {
                                tracing::warn!(stream = %self.stream, "{e}");
                                handle.set_unavailable(Some(e));
                                retry_at = Some(now + backoff);
                                backoff = (backoff * 2).min(MAX_BACKOFF);
                            }
                        }
                    }
                    handle.update(|t| t.poll(unix_ms()));
                }
            }
        }
        if let Some(p) = proc.take() {
            p.kill().await;
        }
        if let Some(c) = check.take() {
            c.abort();
        }
    }
}

/// The packets of `chunk` that ffmpeg gets: PAT, PMT and the checked PIDs.
fn filter(chunk: &TsChunk, pids: &HashSet<u16>, psi: &PsiTracker) -> Bytes {
    let keep = |p: &[u8; TS_PACKET_SIZE]| {
        let pid = (u16::from(p[1] & 0x1F) << 8) | u16::from(p[2]);
        pids.contains(&pid) || psi.is_psi_pid(pid)
    };
    if chunk.packets().all(keep) {
        return chunk.data().clone();
    }
    let mut out = Vec::with_capacity(chunk.len());
    for p in chunk.packets() {
        if keep(p) {
            out.extend_from_slice(p);
        }
    }
    Bytes::from(out)
}
