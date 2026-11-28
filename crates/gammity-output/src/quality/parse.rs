//! Parsing of the `ffmpeg` log lines of the quality filters.
//!
//! The monitor names every filter instance, so a log line says which check and which PID it
//! is about (`[ametadata@m257 @ 0x…] lavfi.silence_start=5.02`):
//!
//! | Instance | Filter | Lines used |
//! |---|---|---|
//! | `metadata@vm` | `metadata=mode=print` after `blackdetect` | `lavfi.black_start=<t>`, `lavfi.black_end=<t>` |
//! | `freezedetect@vf` | `freezedetect` | `lavfi.freezedetect.freeze_start: <t>`, `…freeze_end: <t>` |
//! | `ametadata@m<pid>` | `ametadata=mode=print` after `silencedetect` | `lavfi.silence_start=<t>`, `lavfi.silence_end=<t>` |
//! | `ebur128@l<pid>` | `ebur128=peak=true` | `t: … M: <m> S: <s> I: <i> LUFS … TPK: <p> [<p>…] dBFS` |
//!
//! `blackdetect` itself only logs when a black period ends (and only when it lasted `d`), so
//! the start and end edges come from the frame metadata it sets; the monitor applies the
//! minimum duration itself. `silencedetect` and `freezedetect` log under their filter name
//! instead of the instance name in ffmpeg 8 and older, so the silence edges also come from
//! the frame metadata (printed by a named `ametadata`), and a `freezedetect` line without an
//! instance name counts as the (only) video check. Everything else in the log is ignored.

/// One thing a quality filter reported.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum FfEvent {
    /// The picture became black (raw edge, no minimum duration applied).
    BlackStart,
    /// The picture is no longer black.
    BlackEnd,
    /// The picture has not changed for the filter's duration since stream time `t`.
    FreezeStart {
        /// Stream time the freeze began, seconds.
        t: f64,
    },
    /// The picture changes again.
    FreezeEnd,
    /// Audio PID `pid` has been silent for the filter's duration since stream time `t`.
    SilenceStart {
        /// The audio PID.
        pid: u16,
        /// Stream time the silence began, seconds.
        t: f64,
    },
    /// Audio PID `pid` is no longer silent.
    SilenceEnd {
        /// The audio PID.
        pid: u16,
    },
    /// A loudness measurement (every 100 ms) of audio PID `pid`.
    Loudness {
        /// The audio PID.
        pid: u16,
        /// Momentary loudness (400 ms), LUFS.
        momentary: f64,
        /// Short-term loudness (3 s), LUFS.
        short_term: f64,
        /// Integrated loudness since the measurement started, LUFS.
        integrated: f64,
        /// Highest true peak over the channels, dBTP (`None` without a peak value).
        true_peak: Option<f64>,
    },
}

/// Parses one log line; `None` for every line that is not a quality report.
#[must_use]
pub fn parse_line(line: &str) -> Option<FfEvent> {
    let rest = line.trim_start().strip_prefix('[')?;
    let (instance, rest) = rest.split_once(" @ ")?;
    let (_, body) = rest.split_once("] ")?;
    let body = body.trim();
    let (filter, id) = instance.split_once('@').unwrap_or((instance, "vf"));
    match (filter, id) {
        ("metadata", "vm") => {
            if body.starts_with("lavfi.black_start=") {
                Some(FfEvent::BlackStart)
            } else if body.starts_with("lavfi.black_end=") {
                Some(FfEvent::BlackEnd)
            } else {
                None
            }
        }
        ("freezedetect", "vf") => {
            if let Some(v) = body.strip_prefix("lavfi.freezedetect.freeze_start:") {
                Some(FfEvent::FreezeStart {
                    t: number(v).unwrap_or(0.0),
                })
            } else if body.starts_with("lavfi.freezedetect.freeze_end:") {
                Some(FfEvent::FreezeEnd)
            } else {
                None
            }
        }
        ("ametadata", id) => {
            let pid = id.strip_prefix('m')?.parse().ok()?;
            if let Some(v) = body.strip_prefix("lavfi.silence_start=") {
                Some(FfEvent::SilenceStart {
                    pid,
                    t: number(v).unwrap_or(0.0),
                })
            } else if body.starts_with("lavfi.silence_end=") {
                Some(FfEvent::SilenceEnd { pid })
            } else {
                None
            }
        }
        ("ebur128", id) => {
            let pid = id.strip_prefix('l')?.parse().ok()?;
            if !body.starts_with("t:") {
                return None;
            }
            Some(FfEvent::Loudness {
                pid,
                momentary: after(body, " M:")?,
                short_term: after(body, " S:")?,
                integrated: after(body, " I:")?,
                true_peak: true_peak(body),
            })
        }
        _ => None,
    }
}

/// The first number in `text` (leading spaces allowed); `-inf` counts.
fn number(text: &str) -> Option<f64> {
    let token = text.split_whitespace().next()?;
    let token = token.trim_end_matches(['|', ',']);
    match token {
        "-inf" => Some(f64::NEG_INFINITY),
        "inf" => Some(f64::INFINITY),
        t => t.parse().ok(),
    }
}

/// The number right after the first occurrence of `key`.
fn after(body: &str, key: &str) -> Option<f64> {
    let i = body.find(key)?;
    number(&body[i + key.len()..])
}

/// The highest of the per-channel true peaks after the last `TPK:` (the one before it is
/// `FTPK:`, the peak of the last frame).
fn true_peak(body: &str) -> Option<f64> {
    let i = body.rfind("TPK:")?;
    if body[..i].ends_with('F') {
        return None;
    }
    body[i + 4..]
        .split_whitespace()
        .take_while(|t| *t != "dBFS")
        .filter_map(number)
        .reduce(f64::max)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn single_lines() {
        assert_eq!(
            parse_line("[metadata@vm @ 0x74ecc23300] lavfi.black_start=2.010022"),
            Some(FfEvent::BlackStart)
        );
        assert_eq!(
            parse_line("[metadata@vm @ 0x74ecc23300] frame:50   pts:180902  pts_time:2.010022"),
            None
        );
        assert_eq!(
            parse_line("[ametadata@m257 @ 0x1] lavfi.silence_end=8.519354"),
            Some(FfEvent::SilenceEnd { pid: 257 })
        );
        // Not used: the log line of the filter itself (no PID in ffmpeg 8).
        assert_eq!(
            parse_line("[silencedetect @ 0x1] silence_end: 8.51 | silence_duration: 3.49"),
            None
        );
        assert_eq!(
            parse_line("[freezedetect @ 0x7] lavfi.freezedetect.freeze_end: 7.530022"),
            Some(FfEvent::FreezeEnd)
        );
        assert_eq!(
            parse_line(
                "[blackdetect@vb @ 0x2] black_start:2.01 black_end:4.53 black_duration:2.52"
            ),
            None
        );
        let Some(FfEvent::Loudness {
            pid,
            momentary,
            short_term,
            integrated,
            true_peak,
        }) = parse_line(
            "[ebur128@l257 @ 0x74ecc23540] t: 6.999979   TARGET:-23 LUFS    M:-157.1 S: -23.4     \
             I: -18.9 LUFS       LRA:   3.6 LU  FTPK:  -inf  -inf dBFS  TPK: -17.8 -16.2 dBFS",
        )
        else {
            panic!("not a loudness line");
        };
        assert_eq!(pid, 257);
        assert!((momentary + 157.1).abs() < 1e-9);
        assert!((short_term + 23.4).abs() < 1e-9);
        assert!((integrated + 18.9).abs() < 1e-9);
        assert_eq!(true_peak, Some(-16.2));
        assert_eq!(parse_line("[ebur128@l257 @ 0x1] Summary:"), None);
        assert_eq!(parse_line("frame=  300 fps=0.0 q=-0.0 Lsize=N/A"), None);
        assert_eq!(
            parse_line("[out#0/null @ 0x1] video:104KiB audio:0KiB"),
            None
        );
    }
}
