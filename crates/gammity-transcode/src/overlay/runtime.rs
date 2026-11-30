//! The overlay runtime of one transcoder worker: a thread that draws the planes and a [`Feed`]
//! that puts them into the stream on ffmpeg's stdin.
//!
//! The thread owns everything that is drawn: the text items (changeable at run time through
//! [`OverlayState`]), the clocks, and the subtitle items that follow the cues the [`Feed`]
//! reports. It draws a rendition's plane again only when something changed, at most ten times a
//! second, and hands the result to the injector through the [`Outbox`]. Rendering never runs on
//! a stream worker: the stream bus, the pump that feeds ffmpeg and the rendition readers only
//! see finished pages. A failure of the renderer (a panic) takes the overlay off every plane
//! and leaves the rendition running.

use std::collections::BTreeMap;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::PathBuf;
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use gammity_segment::subtitles::Available;

use super::inject::{Injector, Outbox, PageUpdate, PlaneSpec, SUBTITLE_HOLD_90K};
use super::plan::{ItemKind, ItemPlan, OverlayPlan};
use super::plane::{Tile, to_region};
use super::render::{self, Face, FontBook};
use super::subtitles::{CueEvent, CueTap, choose};

/// A plane is drawn again at most this often.
const MIN_INTERVAL: Duration = Duration::from_millis(100);
/// Longest text an API call may set.
pub const MAX_TEXT_CHARS: usize = 200;

/// Why a text cannot be set.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum TextError {
    /// No text burn-in has this name.
    #[error("the transcoder has no text burn-in named {0:?}")]
    Unknown(String),
    /// The text is too long or has control characters.
    #[error("the text must be at most {MAX_TEXT_CHARS} characters of single-line text")]
    Invalid,
}

#[derive(Debug)]
enum Msg {
    /// Something in the shared state changed.
    Wake,
    /// A cue of the source.
    Cue(CueEvent),
    /// The tracks of the source changed.
    Tracks(Vec<Available>),
    /// Stop drawing.
    Stop,
}

#[derive(Debug)]
struct Override {
    text: String,
    /// The configured text the override was set against; a changed config drops it.
    base: String,
}

#[derive(Debug, Default)]
struct StateInner {
    defaults: BTreeMap<String, String>,
    overrides: BTreeMap<String, Override>,
    wake: Option<Sender<Msg>>,
}

/// The texts of a transcoder that the API can change; lives as long as the transcoder, across
/// restarts of its worker.
#[derive(Debug, Default)]
pub struct OverlayState {
    inner: Mutex<StateInner>,
}

impl OverlayState {
    /// An empty state.
    #[must_use]
    pub fn new() -> Arc<Self> {
        Arc::new(Self::default())
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, StateInner> {
        self.inner.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The text burn-ins the config defines (name and configured text). Changes made through
    /// the API are kept while the configured text stays the same.
    pub fn configure(&self, defaults: BTreeMap<String, String>) {
        let mut inner = self.lock();
        inner
            .overrides
            .retain(|name, o| defaults.get(name).is_some_and(|d| *d == o.base));
        inner.defaults = defaults;
        if let Some(tx) = &inner.wake {
            let _ = tx.send(Msg::Wake);
        }
    }

    /// Changes the text of the burn-in `name`; shown within a tenth of a second.
    ///
    /// # Errors
    /// [`TextError`] for an unknown name or an unusable text.
    pub fn set_text(&self, name: &str, text: &str) -> Result<(), TextError> {
        if text.chars().count() > MAX_TEXT_CHARS || text.chars().any(char::is_control) {
            return Err(TextError::Invalid);
        }
        let mut inner = self.lock();
        let Some(base) = inner.defaults.get(name).cloned() else {
            return Err(TextError::Unknown(name.to_owned()));
        };
        inner.overrides.insert(
            name.to_owned(),
            Override {
                text: text.to_owned(),
                base,
            },
        );
        if let Some(tx) = &inner.wake {
            let _ = tx.send(Msg::Wake);
        }
        Ok(())
    }

    /// The text a burn-in shows now.
    #[must_use]
    pub fn text(&self, name: &str) -> Option<String> {
        let inner = self.lock();
        inner
            .overrides
            .get(name)
            .map(|o| o.text.clone())
            .or_else(|| inner.defaults.get(name).cloned())
    }

    /// The text burn-ins with their current text and whether the API changed them.
    #[must_use]
    pub fn texts(&self) -> Vec<(String, String, bool)> {
        let inner = self.lock();
        inner
            .defaults
            .iter()
            .map(|(name, default)| match inner.overrides.get(name) {
                Some(o) => (name.clone(), o.text.clone(), true),
                None => (name.clone(), default.clone(), false),
            })
            .collect()
    }

    fn attach(&self, tx: Sender<Msg>) {
        self.lock().wake = Some(tx);
    }

    fn detach(&self) {
        self.lock().wake = None;
    }
}

/// What an item shows now.
#[derive(Debug)]
enum Shown {
    Text(String),
    Clock(String),
    Subtitles,
}

struct ItemRun {
    plan: ItemPlan,
    face: Face,
    shown: Shown,
    tiles: Vec<Tile>,
}

struct PlaneRun {
    spec: PlaneSpec,
    items: Vec<ItemRun>,
    dirty: bool,
    /// PTS the next page should take effect at (a subtitle cue).
    at: Option<u64>,
    last_emit: Option<Instant>,
}

impl PlaneRun {
    fn size(&self) -> (u32, u32) {
        (self.spec.width, self.spec.height)
    }
}

/// The drawing thread and what belongs to it; dropping it stops the thread.
#[derive(Debug)]
pub struct Runtime {
    outbox: Arc<Outbox>,
    tx: Sender<Msg>,
    state: Arc<OverlayState>,
    planes: Vec<PlaneSpec>,
    canvas: (u32, u32),
    subtitles: bool,
    failure: Arc<Mutex<Option<String>>>,
}

impl Runtime {
    /// Starts the drawing thread for the planes of `plan`; `None` when no rendition burns
    /// anything into its picture.
    #[must_use]
    pub fn start(
        plan: &OverlayPlan,
        fonts_dir: impl Into<PathBuf>,
        state: &Arc<OverlayState>,
    ) -> Option<Self> {
        let mut fonts = FontBook::new(fonts_dir);
        let mut runs = Vec::new();
        let mut specs = Vec::new();
        let mut subtitles = false;
        for (_, p) in plan.planes() {
            let spec = PlaneSpec {
                pid: p.pid,
                width: p.width,
                height: p.height,
            };
            specs.push(spec);
            let items = p
                .items
                .iter()
                .map(|item| {
                    subtitles |= matches!(item.kind, ItemKind::Subtitles { .. });
                    ItemRun {
                        face: fonts.face(item.font.as_deref()),
                        shown: match &item.kind {
                            ItemKind::Text(_) => Shown::Text(String::new()),
                            ItemKind::Clock { .. } => Shown::Clock(String::new()),
                            ItemKind::Subtitles { .. } => Shown::Subtitles,
                        },
                        plan: item.clone(),
                        tiles: Vec::new(),
                    }
                })
                .collect();
            runs.push(PlaneRun {
                spec,
                items,
                dirty: true,
                at: None,
                last_emit: None,
            });
        }
        if runs.is_empty() {
            return None;
        }
        let (tx, rx) = mpsc::channel();
        let outbox = Arc::new(Outbox::default());
        let failure = Arc::new(Mutex::new(None));
        state.attach(tx.clone());
        let thread_state = Arc::clone(state);
        let thread_outbox = Arc::clone(&outbox);
        let thread_failure = Arc::clone(&failure);
        let pids: Vec<u16> = specs.iter().map(|s| s.pid).collect();
        let spawned = std::thread::Builder::new()
            .name("overlay".into())
            .spawn(move || {
                let result = catch_unwind(AssertUnwindSafe(|| {
                    run(&rx, &mut runs, &thread_state, &thread_outbox);
                }));
                if result.is_err() {
                    tracing::error!("the overlay renderer failed; the overlays are removed");
                    *thread_failure
                        .lock()
                        .unwrap_or_else(PoisonError::into_inner) =
                        Some("the overlay renderer failed".to_owned());
                    // Take everything off the planes; the rendition keeps running.
                    for &pid in &pids {
                        thread_outbox.push(PageUpdate {
                            pid,
                            regions: Vec::new(),
                            at: None,
                        });
                    }
                }
            });
        if spawned.is_err() {
            state.detach();
            return None;
        }
        Some(Self {
            outbox,
            tx,
            state: Arc::clone(state),
            planes: specs,
            canvas: plan.canvas().unwrap_or((0, 0)),
            subtitles,
            failure,
        })
    }

    /// Why the overlays were removed, if the renderer failed.
    #[must_use]
    pub fn failure(&self) -> Option<String> {
        self.failure
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// The part that sits on the way to ffmpeg's stdin.
    #[must_use]
    pub fn feed(&self) -> Feed {
        Feed {
            injector: Injector::new(&self.planes, Arc::clone(&self.outbox))
                .with_canvas(self.canvas)
                .with_hold(if self.subtitles { SUBTITLE_HOLD_90K } else { 0 }),
            tap: self.subtitles.then(CueTap::new),
            tx: self.tx.clone(),
            events: Vec::new(),
        }
    }
}

impl Drop for Runtime {
    fn drop(&mut self) {
        let _ = self.tx.send(Msg::Stop);
        self.state.detach();
    }
}

/// The feed of a worker: the injector and the cue tap in front of ffmpeg's stdin.
#[derive(Debug)]
pub struct Feed {
    injector: Injector,
    tap: Option<CueTap>,
    tx: Sender<Msg>,
    events: Vec<CueEvent>,
}

impl Feed {
    /// Passes on what the hold still keeps (the end of a finite source).
    pub fn flush(&mut self, out: &mut Vec<u8>) {
        self.injector.flush(out);
    }

    /// Copies `chunk` to `out` with the PMT rewritten and the plane pages added.
    pub fn push(&mut self, chunk: &[u8], out: &mut Vec<u8>) {
        if let Some(tap) = &mut self.tap {
            self.events.clear();
            if tap.push(chunk, &mut self.events) {
                let _ = self.tx.send(Msg::Tracks(tap.available().to_vec()));
            }
        }
        self.injector.push(chunk, out);
        if let (Some(tap), Some(now)) = (&mut self.tap, self.injector.now()) {
            tap.tick(now, &mut self.events);
        }
        for e in self.events.drain(..) {
            let _ = self.tx.send(Msg::Cue(e));
        }
    }
}

fn run(rx: &Receiver<Msg>, planes: &mut [PlaneRun], state: &OverlayState, outbox: &Outbox) {
    let mut tracks: Vec<Available> = Vec::new();
    let mut now_ts = jiff::Timestamp::now();
    loop {
        let first = rx.recv_timeout(MIN_INTERVAL);
        let mut msgs = Vec::new();
        match first {
            Ok(m) => msgs.push(m),
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => return,
        }
        while let Ok(m) = rx.try_recv() {
            msgs.push(m);
        }
        for m in msgs {
            match m {
                Msg::Stop => return,
                Msg::Wake => {}
                Msg::Tracks(t) => tracks = t,
                Msg::Cue(e) => cue(planes, &tracks, &e),
            }
        }
        now_ts = jiff::Timestamp::now().max(now_ts);
        refresh(planes, state, now_ts);
        emit(planes, outbox);
    }
}

/// Redraws the text and clock items whose text changed.
fn refresh(planes: &mut [PlaneRun], state: &OverlayState, now: jiff::Timestamp) {
    for plane in planes.iter_mut() {
        let size = plane.size();
        for item in &mut plane.items {
            let wanted = match (&item.plan.kind, &item.shown) {
                (ItemKind::Text(default), Shown::Text(_)) => Some(
                    item.plan
                        .name
                        .as_deref()
                        .and_then(|n| state.text(n))
                        .unwrap_or_else(|| default.clone()),
                ),
                (ItemKind::Clock { format, timezone }, Shown::Clock(_)) => {
                    render::clock_text(format, timezone, now).ok()
                }
                _ => None,
            };
            let Some(text) = wanted else { continue };
            let current = match &item.shown {
                Shown::Text(t) | Shown::Clock(t) => t,
                Shown::Subtitles => continue,
            };
            if *current == text {
                continue;
            }
            item.tiles = render::render_text(&item.face, &item.plan, &text, size)
                .into_iter()
                .collect();
            item.shown = match &item.plan.kind {
                ItemKind::Clock { .. } => Shown::Clock(text),
                _ => Shown::Text(text),
            };
            plane.dirty = true;
        }
    }
}

/// Applies a cue to the subtitle items that follow its source.
fn cue(planes: &mut [PlaneRun], tracks: &[Available], event: &CueEvent) {
    for plane in planes.iter_mut() {
        let size = plane.size();
        let mut changed = false;
        for item in &mut plane.items {
            let ItemKind::Subtitles { track } = &item.plan.kind else {
                continue;
            };
            if choose(tracks, track) != Some(event.source()) {
                continue;
            }
            item.tiles = match event {
                CueEvent::Screen { update, .. } => {
                    render::render_screen(&item.face, &item.plan, &update.screen, size)
                        .into_iter()
                        .collect()
                }
                CueEvent::Bitmap { set, .. } => render::render_bitmaps(set, size),
            };
            changed = true;
        }
        if changed {
            plane.dirty = true;
            plane.at = Some(event.pts());
        }
    }
}

/// Hands the planes that changed to the injector, at most ten times a second each.
fn emit(planes: &mut [PlaneRun], outbox: &Outbox) {
    let now = Instant::now();
    for plane in planes.iter_mut() {
        if !plane.dirty
            || plane
                .last_emit
                .is_some_and(|t| now.duration_since(t) < MIN_INTERVAL)
        {
            continue;
        }
        let regions = plane
            .items
            .iter()
            .flat_map(|i| i.tiles.iter())
            .filter_map(to_region)
            .collect();
        outbox.push(PageUpdate {
            pid: plane.spec.pid,
            regions,
            at: plane.at.take(),
        });
        plane.dirty = false;
        plane.last_emit = Some(now);
    }
}
