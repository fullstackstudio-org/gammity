//! Input options: a live MPEG-TS on stdin.

/// The global and input options, up to and including `-i pipe:0`. `hw` (device creation and
/// hardware decoding, task 13.5) goes right before the input format, where both global and
/// input options are read.
///
/// - `-nostdin` keeps ffmpeg from reading key presses from the pipe that carries the stream.
/// - `-progress pipe:2` makes ffmpeg print `key=value` progress blocks (fps, speed) on stderr,
///   between the log lines; the supervisor (13.4) separates them.
/// - Probing is bounded so a live stream starts quickly: 5 MB or 2 s, whichever comes first.
/// - `-copyts` keeps the source timestamps, so forced keyframes and every rendition share the
///   source timeline (AD-36). `+genpts` fills gaps in the PTS, `+discardcorrupt` and
///   `-err_detect ignore_err` let the decoder ride over damaged packets of a live feed.
pub(super) fn args(hw: &[String]) -> Vec<String> {
    let mut args: Vec<String> = [
        "-hide_banner",
        "-nostdin",
        "-nostats",
        "-loglevel",
        "warning",
        "-progress",
        "pipe:2",
        "-fflags",
        "+genpts+discardcorrupt",
        "-err_detect",
        "ignore_err",
        "-probesize",
        "5000000",
        "-analyzeduration",
        "2000000",
        "-copyts",
    ]
    .map(String::from)
    .to_vec();
    args.extend(hw.iter().cloned());
    args.extend(["-f", "mpegts", "-i", "pipe:0"].map(String::from));
    args
}
