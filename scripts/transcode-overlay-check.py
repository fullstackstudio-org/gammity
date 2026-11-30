#!/usr/bin/env python3
"""Pixel checks of the overlay e2e (scripts/transcode-overlay-e2e.sh), Python 3 standard library
and ffmpeg/ffprobe only.

Usage: transcode-overlay-check.py <case> <out.ts> <baseline.ts>

<out.ts> is a rendition of 640x360 with the overlays of <case>, <baseline.ts> the same source
transcoded without any overlay. A pixel counts as drawn by an overlay when it differs from the
baseline frame by more than 70 in one channel (the two files are separate encodes of the same
picture, so smaller differences are encoder noise). Times are seconds from the first frame; the
cues of the source fixtures (tests/fixtures/subtitles_spts.ts and dvbsub_spts.ts) are given
from their first picture.

Exit status 0 when every check passes; each check prints one line.
"""

import subprocess
import sys

W, H = 640, 360
NOISE = 70
FAILED = []


def check(ok, text):
    print(("ok    " if ok else "FAIL  ") + text)
    if not ok:
        FAILED.append(text)


def frame_times(path):
    out = subprocess.run(
        ["ffprobe", "-v", "error", "-select_streams", "v:0", "-show_entries", "frame=pts_time",
         "-of", "csv=p=0", path],
        check=True, capture_output=True, text=True).stdout
    times = sorted(float(v.strip(',')) for v in out.split() if v.strip(','))
    return [t - times[0] for t in times]


def region_frames(path, x, y, w, h):
    """Yields the RGB bytes of the region of every frame."""
    proc = subprocess.Popen(
        ["ffmpeg", "-v", "error", "-i", path, "-vf", f"crop={w}:{h}:{x}:{y}",
         "-f", "rawvideo", "-pix_fmt", "rgb24", "-"],
        stdout=subprocess.PIPE)
    size = w * h * 3
    while True:
        data = proc.stdout.read(size)
        if len(data) < size:
            break
        yield data
    proc.wait()


def frames(path, region):
    return list(region_frames(path, *region))


def drawn(frame, base):
    """Number of pixels that differ from the baseline."""
    n = 0
    for i in range(0, len(frame), 3):
        if (abs(frame[i] - base[i]) > NOISE or abs(frame[i + 1] - base[i + 1]) > NOISE
                or abs(frame[i + 2] - base[i + 2]) > NOISE):
            n += 1
    return n


def share(values, ok):
    return sum(1 for v in values if ok(v)) / max(1, len(values))


def magenta(frame, full):
    """Share of the pixels that are the logo's magenta."""
    n = 0
    for i in range(0, len(frame), 3):
        if frame[i] > 230 and frame[i + 1] < 30 and frame[i + 2] > 230:
            n += 1
    return n / (len(frame) // 3)


def colour_count(frame, test):
    return sum(1 for i in range(0, len(frame), 3) if test(frame[i], frame[i + 1], frame[i + 2]))


def logo_top_left(out, times):
    inside = frames(out, (16, 12, 80, 40))
    outside = frames(out, (100, 12, 12, 40))
    outside_left = frames(out, (0, 12, 14, 40))
    s = share([magenta(f, True) for f in inside], lambda v: v > 0.97)
    check(s >= 0.98, f"logo: the 80x40 box at 16,12 is magenta in {s:.0%} of {len(inside)} frames")
    s = share([magenta(f, False) for f in outside + outside_left], lambda v: v < 0.02)
    check(s >= 0.98, f"logo: nothing magenta next to the box ({s:.0%} of the frames)")


def logo_bottom_right_half(out, times):
    box = frames(out, (550, 312, 80, 40))

    def tinted(f):
        n = 0
        for i in range(0, len(f), 3):
            if f[i] >= 120 and f[i + 2] >= 120 and f[i + 1] <= 140:
                n += 1
        return n / (len(f) // 3)

    s = share([tinted(f) for f in box], lambda v: v > 0.9)
    check(s >= 0.98, f"logo at 50 %: the box at 550,312 is a magenta tint in {s:.0%} of the frames")
    pure = share([magenta(f, True) for f in box], lambda v: v > 0.5)
    check(pure < 0.02, "logo at 50 %: it is not drawn opaque")


def clock(out, base, times):
    region = (400, 0, 240, 48)
    o, b = frames(out, region), frames(base, region)
    yellow = [colour_count(f, lambda r, g, bl: r > 200 and g > 200 and bl < 90) for f in o]
    s = share(yellow[10:], lambda v: v >= 60)
    check(s >= 0.97, f"clock: yellow digits at the top right in {s:.0%} of the frames")
    changes = sum(1 for i in range(1, len(o)) if drawn(o[i], o[i - 1]) > 40)
    secs = times[-1] - times[0]
    check(secs * 0.7 <= changes <= secs * 1.6, f"clock: it changed {changes} times in {secs:.1f} s")
    clean = share([drawn(f, bb) for f, bb in zip(o, b)], lambda v: v > 0)
    check(clean > 0.9, "clock: the baseline picture differs where the clock is")


def intervals(counts, times, threshold):
    """(start, end) times of the runs of frames with at least `threshold` drawn pixels."""
    runs, start = [], None
    for c, t in zip(counts, times):
        if c >= threshold and start is None:
            start = t
        elif c < threshold and start is not None:
            runs.append((start, t))
            start = None
    if start is not None:
        runs.append((start, times[-1]))
    return runs


def cues(name, out, base, times, region, expected, threshold, minimum_pixels, tolerance=0.2,
         colour=None):
    o, b = frames(out, region), frames(base, region)
    counts = [drawn(f, bb) for f, bb in zip(o, b)]
    o = o[:len(counts)]
    runs = intervals(counts, times, threshold)
    check(len(runs) == len(expected),
          f"{name}: {len(runs)} subtitle runs, expected {len(expected)}: "
          + ", ".join(f"{s:.2f}-{e:.2f}" for s, e in runs))
    for (s, e), (xs, xe) in zip(runs, expected):
        check(abs(s - xs) <= tolerance,
              f"{name}: appears at {s:.2f} s, cue time {xs:.2f} s (off by {abs(s - xs) * 1000:.0f} ms)")
        check(abs(e - xe) <= tolerance,
              f"{name}: goes at {e:.2f} s, cue end {xe:.2f} s (off by {abs(e - xe) * 1000:.0f} ms)")
    check(max(counts, default=0) >= minimum_pixels, f"{name}: the text has {max(counts, default=0)} pixels")
    if colour:
        peak = max(range(len(o)), key=lambda i: counts[i], default=0)
        n = colour_count(o[peak], colour[1])
        check(n >= colour[2], f"{name}: {colour[0]} pixels at the peak: {n}")
    return runs


def main():
    case, out, base = sys.argv[1:4]
    times = frame_times(out)
    check(240 <= len(times) <= 262, f"{len(times)} frames in {times[-1]:.1f} s")
    err = subprocess.run(["ffmpeg", "-v", "error", "-i", out, "-f", "null", "-"],
                         capture_output=True, text=True).stderr.strip()
    check(err == "", "ffmpeg decodes the rendition without errors" + (f": {err[:200]}" if err else ""))
    if case in ("teletext", "dvb"):
        logo_top_left(out, times)
        clock(out, base, times)
    if case == "teletext":
        # Page 888 of the fixture: 1.0 s to 3.0 s (two white lines), 5.0 s to 7.5 s (yellow).
        cues("teletext", out, base, times, (0, 200, W, 160), [(1.0, 3.0), (5.0, 7.5)], 120, 400,
             colour=("yellow", lambda r, g, b: r > 200 and g > 200 and b < 90, 100))
    if case == "dvb":
        cues("dvb bottom", out, base, times, (0, 200, W, 160), [(1.0, 3.0), (6.0, 8.0)], 120, 400)
        cues("dvb top", out, base, times, (110, 0, 380, 120), [(3.5, 5.5)], 120, 300,
             colour=("cyan", lambda r, g, b: r < 90 and g > 200 and b > 200, 100))
    if case == "text":
        logo_top_left(out, times)
        o, b = frames(out, (100, 8, 220, 56)), frames(base, (100, 8, 220, 56))
        counts = [drawn(f, bb) for f, bb in zip(o, b)]
        cyan = [colour_count(f, lambda r, g, bl: r < 90 and g > 200 and bl > 200) for f in o]
        check(share(cyan[10:], lambda v: v >= 40) >= 0.97, "text: cyan text next to the logo in 97 % of the frames")
        # The text changes at 4 s of the feed: the signature of the region jumps once.
        jumps = [times[i] for i in range(1, len(o)) if drawn(o[i], o[i - 1]) > 60]
        late = [t for t in jumps if t > 2.0]
        check(len(late) == 1 and abs(late[0] - 4.0) <= 0.45,
              f"text: one change at {late[0]:.2f} s (set at 4.0 s)" if late else "text: no change after 2 s")
        check(min(counts[10:]) > 20, "text: the text is there before and after the change")
    if case == "logo_br":
        logo_bottom_right_half(out, times)
    sys.exit(1 if FAILED else 0)


main()
