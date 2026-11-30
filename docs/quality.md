# Quality monitoring

gammity can watch the picture and the sound of a stream and report when the picture is black or frozen, when an
audio track is silent, and when its loudness (EBU R128) leaves the target range. It is an operator tool: the
problems show up in the dashboard, in the logs, as `stream.event` messages on the WebSocket, in `/metrics`, and
through the monitoring exporters (webhooks, InfluxDB, Zabbix).

Decoding video and audio is done by `ffmpeg`, as an optional external process (the same one previews use,
`settings.ffmpeg_path`, default `ffmpeg` from `PATH`). Without ffmpeg a monitored stream reports the quality state
`unavailable` and nothing else changes.

Monitoring is off by default.

## Configuration

`settings.quality` holds the defaults for every stream; `streams[].quality` overrides any of them per stream.
Every field is optional.

```json
{
  "settings": {
    "quality": { "enabled": false, "video": "keyframes", "audio": "loudness" }
  },
  "streams": [
    {
      "id": "news",
      "inputs": [{ "type": "udp", "id": "a", "address": "239.0.0.1", "port": 1234 }],
      "quality": {
        "enabled": true,
        "video": "full",
        "audio": "loudness",
        "audio_languages": ["deu"],
        "black": { "threshold": 0.1, "min_duration_s": 2 },
        "freeze": { "min_duration_s": 5 },
        "silence": { "threshold_db": -60, "min_duration_s": 5 },
        "loudness": { "target_lufs": -23, "tolerance_lu": 5, "min_duration_s": 10 }
      }
    }
  ]
}
```

| Field | Default | Meaning |
|---|---|---|
| `enabled` | `false` | Monitor the stream. Set it in `settings.quality` to monitor every stream. |
| `video` | `keyframes` | `off`, `keyframes` or `full` (see below). |
| `audio` | `loudness` | `off`, `silence` (silence only) or `loudness` (silence and loudness). |
| `keyframe_interval_s` | 2 | Seconds between two keyframe checks (`video: keyframes`), 1 to 60. |
| `video_pid` | first video | The video PID to check (stream only). Used by `full`; `keyframes` always uses the first video of the program. |
| `audio_pids` | all audio | The audio PIDs to check (stream only). |
| `audio_languages` | all audio | Check only the audio tracks with these ISO 639 codes (stream only); ignored when `audio_pids` is set. |
| `black.threshold` | 0.1 | A pixel is black below this share of the luma range; a picture is black when 98 % of its pixels are. |
| `black.min_duration_s` | 2 | Seconds of black picture before `black_start`. |
| `freeze.min_duration_s` | 5 | Seconds of an unchanged picture before `freeze_start`. |
| `silence.threshold_db` | -60 | Audio below this level (dBFS) is silent. |
| `silence.min_duration_s` | 5 | Seconds of silence before `silence_start`. |
| `loudness.target_lufs` | -23 | Target loudness (EBU R128). |
| `loudness.tolerance_lu` | 5 | How far the short-term loudness (3 s) may be from the target. |
| `loudness.min_duration_s` | 10 | Seconds out of range before `loudness_out_of_range`. |

At most eight audio tracks are checked per stream. A scrambled stream (`scramble`) cannot be checked; validation
warns and its monitoring stays off.

Changes apply while gammity runs. A changed `quality` (of a stream or in `settings`) restarts only the monitor of
that stream: the stream, its outputs and its viewers are not interrupted, and the change plan reports it as a
`meta` change. Open problems end with an event saying that monitoring was reconfigured; the incident history stays.

## Modes and what they cost

The picture and the sound are checked independently.

**`video: keyframes`** (the default) keeps the latest keyframe of the stream (the same small buffer previews use:
PAT/PMT and the keyframe with a few pictures after it). Every `keyframe_interval_s` seconds, when a new keyframe
arrived, a short ffmpeg run decodes it into a 64x36 grey picture. gammity checks that picture itself: black when
98 % of the pixels are below the threshold, frozen when it is the same as the previous keyframe (an average
difference of at most 1 luma step per pixel). The cost is one short ffmpeg run per interval, independent of the
bitrate. The resolution of the check is the interval or the GOP length, whichever is longer, so the reported
durations are accurate to about that.

**`video: full`** decodes every picture and runs ffmpeg's `blackdetect` and `freezedetect`. It is precise to the
frame but costs about as much CPU as decoding the video, which for HD H.264 or HEVC is a good part of a core per
stream. Use it for the few channels that need it.

**`audio: silence`** and **`audio: loudness`** decode only the selected audio tracks and run `silencedetect` (and
`ebur128` for `loudness`). Decoding audio is cheap.

`video: full` and the audio checks share one long-running ffmpeg per stream. It gets the PAT, the PMT and the
selected PIDs through its standard input.

Measured on the (2011) test VM with a 1080p25 H.264 stream with two audio tracks, per stream and as a share of
one core: `keyframes` about 12.5 %, `full` about 37.5 %, `silence` about 2.4 %, `loudness` about 5.4 %, the
defaults (`keyframes` + `loudness`) about 19 %. The `keyframes` cost is almost all ffmpeg starting up and scales
with `keyframe_interval_s` (5 s: about 5 %). Details in [perf.md](perf.md#quality-monitoring).

## States and events

The quality state of a stream is the most important condition that holds:

| State | When |
|---|---|
| `unavailable` | monitoring cannot run: no ffmpeg, no data from the stream, nothing to check in the program, or ffmpeg keeps failing (`reason` says which) |
| `black` | the picture is black |
| `frozen` | the picture is frozen (and not black) |
| `silent` | at least one checked audio track is silent |
| `loud` / `quiet` | the short-term loudness of a track is above / below the target range for `loudness.min_duration_s` |
| `ok` | none of these |

Every change is an event, logged (`warn` for a start, `info` for an end) and sent as `stream.event`:

| `kind` | When |
|---|---|
| `black_start`, `black_end` | the picture turned black for `black.min_duration_s`, and back |
| `freeze_start`, `freeze_end` | the picture stood still for `freeze.min_duration_s`, and moves again |
| `silence_start`, `silence_end` | an audio track was silent for `silence.min_duration_s`, and has sound again |
| `loudness_out_of_range` | the short-term loudness of a track left the target range for `loudness.min_duration_s` (`reason` says too loud or too quiet) |
| `loudness_in_range` | it is back in range (or the track went silent) |

The `reason` names the audio PID and its language, for example `audio PID 257 (deu) is silent`. A black picture is
also a frozen one; its freeze is not reported separately. A freeze that outlasts the black (a black picture that
turns into a still one) is reported a second after the black ends. A silent track is never reported as too quiet.
Short-term values below -70 LUFS count as no measurement.

The start time of a problem (`since_ms`, `started_ms`) is when the condition began: for black pictures and keyframe
checks the first black or unchanged picture, for frozen pictures and silence the time of the report minus the
minimum duration (ffmpeg reports them once the minimum duration is reached).

When the stream stops sending for five seconds, ffmpeg is stopped, every open problem ends with an event saying
so, and the state is `unavailable` until data arrives again. When the monitor's ffmpeg exits it is restarted after
1 s, doubling up to 30 s (reset after a minute of running); open problems end and are reported again once the new
ffmpeg sees them.

## Where to see it

- **Dashboard**: the stream list and the mosaic show a badge for `black`, `frozen`, `silent`, `loud` and `quiet`.
  The stream page has a quality panel with the state, the loudness per audio track (momentary, short-term,
  integrated, true peak) with five minutes of short-term loudness against the target range, and the last
  incidents.
- **API**: a `quality` badge in the stream rows, a `quality` block in `GET /api/v1/streams/{id}/status` and
  `stream.detail`, and `GET /api/v1/streams/{id}/quality` with the incident history (the last 50) and the
  loudness history. See [api.md](api.md#quality-monitoring).
- **Metrics**: `gammity_quality_state{stream,kind}` (1 while `black`, `frozen`, `silent`, `loud`, `quiet` or
  `unavailable` holds), `gammity_loudness_lufs{stream,pid,type}` (`momentary`, `short`, `integrated`) and
  `gammity_quality_incidents_total{stream,kind}` (`black`, `freeze`, `silence`, `loudness`). Only monitored streams
  have them.
- **Exporters** ([operations.md](operations.md#monitoring-export)): webhooks get the events above (select them with
  `events`); InfluxDB gets `quality` and `quality_incidents` on `gammity_stream` and a `gammity_stream_loudness`
  point per track; Zabbix gets `gammity.stream.quality[<stream>]` and
  `gammity.stream.quality_incidents[<stream>]`.

Example alert rules for Prometheus:

```yaml
- alert: StreamBlack
  expr: gammity_quality_state{kind="black"} == 1
  for: 10s
- alert: StreamSilent
  expr: gammity_quality_state{kind="silent"} == 1
  for: 30s
```

## The stream is never slowed down

The monitor reads the stream bus like any output: when it falls behind it misses data, the stream does not wait.
Data for ffmpeg goes through a bounded queue; when ffmpeg does not keep up, the monitor drops chunks (counted in
`dropped_chunks` in the API) and the viewers see nothing of it. ffmpeg runs with a lower priority (`nice 10`)
when `nice` is available.

## Failover

Quality problems are not a failover criterion (`fail_on`). The monitor watches the outgoing stream, so it only
ever knows about the input on air: after switching away from a black input it could not tell when that input is
fine again, and an automatic return would switch back to the black picture. Use the events and metrics to alert
an operator instead.

## Transcoded renditions

A rendition of a transcoder (an input of type `transcode`) is an ordinary stream, so `quality` works on it like
on any other: set it on the stream that carries the rendition, not on the transcoder. The picture and the sound
the monitor sees are the ones the transcoder wrote, which makes it the way to watch a ladder for black or frozen
output after a source or an encoder fault.

When a transcoder normalises loudness (`audio.loudness.target_lufs`), give the monitor the same target
(`loudness.target_lufs`), or it reports the difference. The normaliser is a single pass (`loudnorm`), so a short
capture lands near the target and not exactly on it: the transcoding matrix (`docs/testing.md`) measures the integrated
loudness of 14 s captures with `ebur128` and accepts 1.5 LU around the target (sources of -35 and -12 LUFS came out
at -22.9 and -23.0 LUFS on the Linux VM). Keep `tolerance_lu` above that, the default of 5 LU does.
