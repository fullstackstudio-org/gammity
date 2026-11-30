# How an overlay plane reaches ffmpeg (task 13.7, AD-62)

Date: 2026-11-30.

## Decision

The text, clock and subtitles of a rendition are drawn by gammity into an RGBA plane (swash), and the plane reaches
ffmpeg **as a DVB subtitle stream inside the MPEG-TS that is already fed to ffmpeg's stdin**, not as a second input
that ffmpeg re-reads. A rewritten PMT announces one extra PID per rendition that burns text (from `0x1F40` up,
`crates/gammity-transcode/src/overlay/inject.rs`). In the filter graph `[0:#<pid>]` is the plane (ffmpeg's `sub2video`
turns a bitmap subtitle stream into video frames) and `overlay` blends it over the rendition. Logos stay what the
plan said: a PNG input with the device or CPU overlay filter.

The plan (AD-62, task 13.7) asked for a second input that is re-read on change (atomic file replace, at most ten
updates a second), to be checked on the pinned ffmpeg, with a raw frame pipe at a low fixed rate as the fallback if
the re-read is unreliable. Both turned out to share one problem, so neither was built.

## Why not a re-read image or a frame pipe

The transcoder runs ffmpeg with `-copyts` (the renditions keep the timeline of the source, AD-36: forced keyframes,
grid cuts of the ladder and the PTS of copied subtitle tracks all depend on it). A second input has its own
timeline that starts at 0 (a file or a pipe, paced or not), while the picture carries the source PTS (a PTS of a
live DVB stream is any number up to 26.5 hours). The overlay filter pairs the frames of its two inputs by timestamp:

```text
ffmpeg -copyts -f mpegts -i pipe:0 -f image2 -loop 1 -framerate 10 -re -i plane.png \
  -filter_complex "[0:v][1:v]overlay" ...      (source PTS starting at 3600 s)
```

produces no output at all: the overlay waits for plane frames that reach 3600 s, which at real time takes an hour
(`timeout 60`: 0 frames; the same source without `-copyts` or with a PTS near 0 works). A static logo is not
affected (one frame, then EOF, which the filter repeats; measured with the same source: 375 of 375 frames). The same
holds for a raw frame pipe, `-use_wallclock_as_timestamps` (the wall clock is not the PTS, and the picture's
timestamps cannot change without losing the source timeline), and `-itsoffset` (the PTS the first frame will have is
not known when the command is built, and a guess either stalls the whole graph by the error or shows every change
late by it). `drawtext` and `subtitles` would avoid the second input, but need ffmpeg builds with `libfreetype` and
`libass`, which the plan excludes on purpose.

A plane inside the input has the right timestamps by construction: gammity stamps every page with the PTS it should
show from. No clock mapping between wall time and picture is needed, and none of the worker's latency has to be
measured (the plan's "cue timing delayed by the measured worker latency"); the injector only keeps the stream clock
of the video it passed on.

## What was verified

On ffmpeg 9.0.1 (macOS) and the VM's ffmpeg 8.0.1 (software path, `scripts/transcode-overlay-e2e.sh`, fixtures of
the repo, real-time feed, 640x360 renditions; the baseline is the same transcode without overlays):

- Teletext cues (page 888, accents from X/26): appear and disappear on the frame of the cue PTS (0 ms, one frame
  of 20 ms at the end of the second cue). DVB bitmap cues: 0 to 20 ms. The clock changes every second. A text
  changed at 4.0 s is on the picture at 4.16 s (the next tick of the drawing thread, at most 100 ms, plus the frame).
- A logo (80x40, top left, 16 and 12 from the edges) covers 100 % of its box in every frame; at opacity 0.5 at the
  bottom right the box is a magenta tint in every frame.
- ffmpeg decodes every rendition without a warning.

The mechanics that cost time, so the next change does not rediscover them:

- `sub2video` draws on a canvas the size of the source video of the same input (or `-canvas_size`) and **rescales the
  display of the subtitle to it**. A plane for a 640x360 rendition of a 320x180 source was shrunk into the top-left
  quarter until the canvas was set. All planes of a transcoder therefore announce one display size (the largest
  plane, `-canvas_size` in front of the input), and a smaller rendition uses the top-left part of it.
- The overlay of a plane needs `shortest=1`: the page time-out of the last page (60 s) outlasts the video, and
  without it the filter appends a minute of the last picture at the end of a finite input.
- The plane is announced right after the start and its page is repeated every 200 ms for 3 s and then every 30 s:
  ffmpeg decides the canvas while it probes, and a page that times out (60 s) would take the overlay off.
- Pages are stamped `video PTS + 40 ms` unless a cue asks for a later time (a cue is never stamped earlier than
  the video that already passed). ffmpeg's `sub2video` heartbeat keeps the overlay filter from waiting for a plane that
  has nothing new, because the plane is a stream of the same input as the video.
- **Cues often arrive after the video of their PTS** (the fixtures send them 100 ms before their PTS while the video
  runs 700 ms ahead; broadcasts send teletext about when it is shown). A page that reaches ffmpeg after the frames it
  belongs to is shown late. While a `subtitles` item exists the injector therefore holds the stream back for one second
  (`SUBTITLE_HOLD_90K`): the cue tap reads the packets as they arrive, the pictures follow a second later, and pages
  are stamped by the position of the held stream. The price is one second of latency for such a transcoder.

## Consequences

- A plane item uses at most 15 colours plus transparent (median cut), a DVB subtitle limit (4-bit regions). Text
  with a box, an outline and anti-aliasing fits; a plane is no place for photographs (a logo is a PNG input).
- The plane PIDs (`0x1F40` upward) are skipped when the source uses them; a transport stream with PMT streams on
  all of them has no room for planes (`no free PID`).
- On a hardware path every frame of the plane stream (the `sub2video` heartbeat repeats the current picture with each
  video frame) is uploaded with `hwupload`. About 8 MB per frame at 1080p; measure this on a real GPU before relying
  on many burned-in renditions per GPU. The hardware graphs have not run on a GPU.
- Teletext and DVB subtitles that ffmpeg itself passes on (`subtitles: "copy"`) are not affected: the plane streams
  are separate PIDs of the input that no `-map` of the builder selects.
