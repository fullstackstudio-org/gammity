//! The streams of one rendition: video, audio, subtitles and data, with their PIDs (AD-63).
//!
//! The order of the output streams is fixed: video first, then the audio streams, then the
//! subtitle tracks, then the data tracks. With the source tracks known every stream gets an
//! explicit PID (`-streamid <output index>:<pid>`):
//!
//! - copied tracks keep the PID they have in the source,
//! - encoded tracks get the configured `out_pid`, else a deterministic one: video from
//!   `0x100`, audio from `0x200`, the next free PID that no kept PID uses. The PID of a
//!   track therefore depends on the configuration only (and on the kept PIDs), never on the
//!   run, so a restart does not renumber a rendition.
//!
//! Without the source tracks ffmpeg numbers the PIDs itself and the tracks are mapped with
//! wildcards (`-map 0:a?`, `-map 0:s?`, `-map 0:d?`).

use std::collections::BTreeSet;

use gammity_config::model::{AudioCodec, PassThrough, Video};

use super::audio::{Origin, OutAudio};
use super::metadata::language_args;
use super::{BuildError, BuildNote, SourceFacts, SubtitleKind};
use crate::profile::ResolvedTranscoder;

/// PID ffmpeg gives the first PMT by default.
const DEFAULT_PMT_PID: u16 = 0x1000;
/// First PID of an encoded video stream.
const VIDEO_PID_BASE: u16 = 0x100;
/// First PID of an encoded audio stream.
const AUDIO_PID_BASE: u16 = 0x200;
/// Last PID a stream can have.
const MAX_ES_PID: u16 = 0x1FFE;

/// One rendition's streams, before they are written.
pub(super) struct Rendition<'a> {
    pub id: &'a str,
    pub transcoder: &'a ResolvedTranscoder,
    pub source: &'a SourceFacts,
    /// `-map` and the encoder options of the video stream.
    pub video_args: Vec<String>,
    /// The video is copied.
    pub video_copy: bool,
    /// The rendition changes the picture size (crop, resize).
    pub frame_size_changes: bool,
    pub audio: &'a [OutAudio],
    /// The ffmpeg input that carries the audio (0 for a transport stream, 1 for the ALSA
    /// device of a capture input).
    pub audio_input: usize,
    /// PIDs of the overlay plane streams the builder added to the input (task 13.7): they are
    /// subtitle streams of the input that no wildcard map may pick up.
    pub exclude: &'a [u16],
}

/// The result: output arguments up to the muxer options.
pub(super) struct Streams {
    pub args: Vec<String>,
    pub notes: Vec<BuildNote>,
    /// A PMT PID other than the default, when a kept PID would clash with it.
    pub pmt_start_pid: Option<u16>,
    /// The output PIDs of the SCTE-35 tracks that are copied.
    pub scte35_pids: Vec<u16>,
}

/// Whether the rendition's picture size differs from the source's (or may, when it is not
/// known). A crop always changes it.
pub(super) fn changes_frame_size(t: &ResolvedTranscoder, video: &Video, src: &SourceFacts) -> bool {
    let Video::Encode(v) = video else {
        return false;
    };
    if t.crop.is_some() {
        return true;
    }
    let differs = |want: Option<u32>, have: Option<u32>| want.is_some() && want != have;
    differs(v.width, src.width) || differs(v.height, src.height)
}

/// Records `pid` for the output stream `index`; a PID can be used once.
fn claim(
    rendition: &str,
    used: &mut BTreeSet<u16>,
    claimed: &mut Vec<(usize, u16)>,
    index: usize,
    pid: u16,
) -> Result<(), BuildError> {
    if used.insert(pid) {
        claimed.push((index, pid));
        Ok(())
    } else {
        Err(BuildError::PidConflict {
            rendition: rendition.to_owned(),
            pid,
        })
    }
}

/// Writes the streams of one rendition.
pub(super) fn assemble(r: &Rendition<'_>) -> Result<Streams, BuildError> {
    let t = r.transcoder;
    let tracks = r.source.tracks.as_ref();
    let mut args = r.video_args.clone();
    let mut notes = Vec::new();

    // Audio.
    let wildcard = r.audio.iter().any(|a| a.origin == Origin::AllSource);
    for (k, a) in r.audio.iter().enumerate() {
        args.push("-map".to_owned());
        args.push(match &a.origin {
            Origin::Pid(pid) => format!("0:i:{pid}"),
            Origin::AllSource => format!("{}:a?", r.audio_input),
            Origin::Label(label) => format!("[{label}]"),
        });
        let scope = if wildcard {
            ":a".to_owned()
        } else {
            format!(":a:{k}")
        };
        for (name, value) in &a.options {
            args.push(format!("-{name}{scope}"));
            args.push(value.clone());
        }
        // After gammity's own options, so the operator's arguments can override them.
        if let Some(family) = gammity_config::extra_args::Family::audio(a.codec) {
            let extra = super::resolve_extra(
                r.id,
                gammity_config::extra_args::Track::Audio,
                family,
                &a.extra,
                &scope,
            )?;
            extra.apply(&mut args, &scope);
            notes.extend(extra.notes);
        }
        if wildcard {
            if let Some(l) = a.language.as_deref() {
                args.extend(language_args(None, Some(l)));
            }
        } else {
            args.extend(language_args(Some(k), a.language.as_deref()));
        }
        if matches!(a.codec, AudioCodec::Alaw | AudioCodec::Mulaw) {
            notes.push(BuildNote::PrivateAudio { codec: a.codec });
        }
    }

    // Subtitles and data.
    let mut scte35_pids: Vec<u16> = Vec::new();
    let mut next_index = 1 + r.audio.len();
    // Streams whose PID is kept: (output index, PID).
    let mut fixed: Vec<(usize, u16)> = Vec::new();
    match tracks {
        Some(tracks) => {
            let mut subtitles = false;
            for s in &tracks.subtitles {
                if t.subtitles != PassThrough::Copy {
                    break;
                }
                if s.kind == SubtitleKind::Dvb && r.frame_size_changes {
                    notes.push(BuildNote::SubtitlesDropped {
                        pid: Some(s.pid),
                        reason: "DVB subtitles are bitmaps placed for the source picture size, and this rendition changes the size",
                    });
                    continue;
                }
                args.push("-map".to_owned());
                args.push(format!("0:i:{}", s.pid));
                fixed.push((next_index, s.pid));
                next_index += 1;
                subtitles = true;
            }
            if subtitles {
                args.extend(["-c:s", "copy"].map(String::from));
            }
            if t.data == PassThrough::Copy && !tracks.data.is_empty() {
                for pid in &tracks.data {
                    if tracks.scte35.contains(pid) {
                        scte35_pids.push(*pid);
                        notes.push(BuildNote::Scte35Restored { pid: *pid });
                    } else {
                        notes.push(BuildNote::DataAsPrivateStream { pid: Some(*pid) });
                    }
                    args.push("-map".to_owned());
                    args.push(format!("0:i:{pid}"));
                    fixed.push((next_index, *pid));
                    next_index += 1;
                }
                args.extend(["-c:d", "copy", "-copy_unknown"].map(String::from));
            }
        }
        None => {
            if t.subtitles == PassThrough::Copy {
                if r.frame_size_changes {
                    notes.push(BuildNote::SubtitlesDropped {
                        pid: None,
                        reason: "the rendition changes the picture size and the kinds of the source subtitle tracks are not known",
                    });
                } else {
                    args.extend(["-map", "0:s?", "-c:s", "copy"].map(String::from));
                    // Without it the plane streams of the overlays would be copied too.
                    for pid in r.exclude {
                        args.extend(["-map".to_owned(), format!("-0:i:{pid}")]);
                    }
                }
            }
            if t.data == PassThrough::Copy {
                notes.push(BuildNote::DataAsPrivateStream { pid: None });
                args.extend(["-map", "0:d?", "-c:d", "copy", "-copy_unknown"].map(String::from));
            }
        }
    }

    // PIDs, with the source tracks known.
    let mut pmt_start_pid = None;
    if let Some(tracks) = tracks {
        let mut used: BTreeSet<u16> = BTreeSet::new();
        let mut claimed: Vec<(usize, u16)> = Vec::new();
        // Kept PIDs: those of the subtitle and data tracks are in `fixed` already.
        for (index, pid) in std::mem::take(&mut fixed) {
            claim(r.id, &mut used, &mut claimed, index, pid)?;
        }
        let mut pending: Vec<(usize, u16)> = Vec::new();
        if r.video_copy {
            if let Some(pid) = tracks.video_pid {
                claim(r.id, &mut used, &mut claimed, 0, pid)?;
            }
        } else {
            pending.push((0, VIDEO_PID_BASE));
        }
        for (k, a) in r.audio.iter().enumerate() {
            let index = 1 + k;
            match a.out_pid.or(if a.is_copy() { a.source_pid } else { None }) {
                Some(pid) => claim(r.id, &mut used, &mut claimed, index, pid)?,
                None => pending.push((index, AUDIO_PID_BASE)),
            }
        }
        // The PMT PID is not the default one when a kept PID is.
        if used.contains(&DEFAULT_PMT_PID) {
            let free = (0x20..=MAX_ES_PID).rev().find(|p| !used.contains(p));
            pmt_start_pid = free;
            if let Some(p) = free {
                used.insert(p);
            }
        } else {
            used.insert(DEFAULT_PMT_PID);
        }
        for (index, base) in pending {
            // The next free PID from the base; the range is far larger than any ladder needs.
            let pid = (base..=MAX_ES_PID)
                .find(|p| !used.contains(p))
                .ok_or_else(|| BuildError::PidConflict {
                    rendition: r.id.to_owned(),
                    pid: base,
                })?;
            used.insert(pid);
            claimed.push((index, pid));
        }
        claimed.sort_unstable();
        for (index, pid) in claimed {
            args.push("-streamid".to_owned());
            args.push(format!("{index}:{pid}"));
        }
    }
    Ok(Streams {
        args,
        notes,
        pmt_start_pid,
        scte35_pids,
    })
}
