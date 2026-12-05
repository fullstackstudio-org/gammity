# SCTE-35 ad cues

SCTE-35 (ANSI/SCTE 35) cues mark points in a stream where an ad break starts or ends. They travel
as `splice_info_section`s on their own PID: stream type `0x86`, usually with a registration
descriptor `CUEI` in the PMT. gammity passes them through, shows them in the dashboard, turns them
into markers in HLS playlists and DASH manifests, and can insert cues itself.

## Pass-through

An SCTE-35 PID of the input is an elementary stream like any other:

- PSI regeneration keeps its PMT entry, its ES descriptors and the program descriptors (the `CUEI`
  registration descriptor included).
- `pid_map`, `pid_layout: normalize`, `drop_pids` and `keep_pids` work on it. The selector `scte35`
  matches every cue PID, for example `"keep_pids": ["video", "audio", "scte35"]` or
  `"pid_map": [{ "from": "scte35", "to": 500 }]`. With `keep_pids` and no `scte35` selector the cues
  are dropped.
- Every TS output carries it: UDP/RTP, SRT, HTTP-TS, HLS with TS segments. The multiplexer remaps
  it with the other PIDs of the service and lists it in the service's PMT.
- Encrypted sections (`encrypted_packet = 1`) pass through unchanged; gammity does not decode them.

### Timestamps

A cue's splice time is `pts_time + pts_adjustment` on the 90 kHz clock of the program. PCR
restamping for constant-bitrate UDP and in the multiplexer keeps the PCR on the source clock and
leaves PTS and DTS alone, and a looped file only marks a discontinuity. The one place that moves
the timeline is an input switch with `processing.timestamps: "continuous"` (the default, see
[failover.md](failover.md)): PCR, PTS and DTS of the new input are shifted so the output timeline
continues, and the `pts_adjustment` of every cue that follows is shifted by the same amount (cues
inserted by hand included), so splice times stay right. With `"passthrough"` nothing is shifted and
`pts_adjustment` stays as it came in.

The fMP4 remux (DASH, HLS with `container: "fmp4"`) starts its own timeline. There the event time
is computed on that timeline, and the copy of the section in a DASH event gets a corrected
`pts_adjustment`, so its splice time matches the event time.

## Analysis

The analyzer of the outgoing stream finds the cue PIDs in the PMT and parses every section:
`splice_null`, `splice_schedule`, `splice_insert`, `time_signal`, `bandwidth_reservation`,
`private_command`, with the avail, DTMF, segmentation (UPIDs, segmentation types) and time
descriptors. A section with a wrong `CRC_32` is ignored. Senders repeat a cue a few times before
its splice time; a repeat within 10 seconds is counted once. `splice_null` heartbeats are counted
but not listed.

- Every new cue is sent as a `stream.event` of kind `scte35` (and logged at `debug` level), with the
  cue in `scte35` (command, event id, out/in, duration, PTS, segmentation type and UPID, the section in
  hex). The stream page lists these events with the other events.
- The Analysis tab of a stream shows the latest cues of the outgoing stream.
- `GET /api/v1/streams/{id}/scte35` returns the latest 50 cues and the counts per command.
- Prometheus: `gammity_scte35_cues_total{stream,command}`.

## HLS markers

```json
{ "type": "hls", "id": "hls", "ad_markers": "both", "split_at_cues": true }
```

`ad_markers` is `none` (the default: playlists stay as they are), `daterange`, `cue` or `both`.

- `daterange` (RFC 8216bis, section 4.4.5.1): every segment gets `#EXT-X-PROGRAM-DATE-TIME`. The
  segment that holds an out point gets
  `#EXT-X-DATERANGE:ID="<event>-<pts>",START-DATE="...",PLANNED-DURATION=30.000,SCTE35-OUT=0xFC30...`;
  the segment with the matching in point repeats the `ID` and `START-DATE` with the measured
  `DURATION` and `SCTE35-IN=0x...`. A cue that neither starts nor ends a break (for example a
  `time_signal` with a Program Start segmentation descriptor) gets `SCTE35-CMD=0x...`.
  `START-DATE` is the date of the segment plus the distance of the splice point into it.
- `cue`: `#EXT-X-CUE-OUT:30.000` before the segment with the out point,
  `#EXT-X-CUE-OUT-CONT:<elapsed>/<duration>` before every following segment of the break, and
  `#EXT-X-CUE-IN` before the segment with the in point. Without an in cue, the break ends after its
  planned duration.

Out and in: a `splice_insert` decides by `out_of_network_indicator` (its `break_duration` is the
planned duration); a `time_signal` by its segmentation descriptor. Break, Provider/Distributor
Advertisement, Placement Opportunity, Overlay Placement Opportunity and Ad Block starts are "out"
(with `segmentation_duration`), the matching ends are "in". A cue without a splice time
(immediate) takes the time of the latest picture.

`split_at_cues: true` cuts a segment at a splice point when a keyframe is there (within 250 ms), so
the ad boundary is a segment boundary and frame accurate. The cut never happens without a keyframe,
and never leaves a segment shorter than one second; the longest segment stays twice the target as
before. Senders that splice on an IDR frame (what SCTE 35 recommends) get exact boundaries.

## DASH events

```json
{ "type": "dash", "id": "dash", "ad_markers": "event_stream", "split_at_cues": true }
```

Every `Period` gets an `EventStream` with `schemeIdUri="urn:scte:scte35:2014:xml+bin"` and
`timescale="90000"` (SCTE 214-1). Each cue is an `Event` with its `presentationTime` on the period's
timeline, `duration` for an out cue with a planned duration, an `id` that is unique per section,
and the section in base64:

```xml
<EventStream schemeIdUri="urn:scte:scte35:2014:xml+bin" timescale="90000" presentationTimeOffset="900000">
  <Event presentationTime="1080000" id="3489827625" duration="360000"><Signal xmlns="http://www.scte.org/schemas/35/2016"><Binary>/DAg...</Binary></Signal></Event>
</EventStream>
```

`EventStream` in the MPD was chosen over `emsg` boxes in the segments: dash.js and Shaka Player both
read MPD event streams of any scheme without extra setup and hand them to the application (dash.js
through `player.on(schemeIdUri, ...)`, Shaka through `timelineregionadded`), while `emsg` needs the
player to parse the segments' boxes. In-band `emsg` is not written yet.

## Inserting cues

```json
"processing": { "scte35": { "pid": 500, "insert": true } }
```

With `insert: true` the regenerated PMT gets an SCTE-35 stream (type `0x86`) on `pid` (default
500) when the output has none there, plus the `CUEI` registration descriptor in the program loop.
If the input already carries SCTE-35 on that PID, cues are added to it (gammity never puts a cue in
the middle of an input section, and keeps the continuity counter right). Insertion needs
`processing.psi.mode` `regenerate`.

`POST /api/v1/streams/{id}/scte35` (operator or admin):

| Field | Meaning |
| --- | --- |
| `type` | `out` starts a break, `in` ends it |
| `duration_s` | planned duration (out only); written as `break_duration` with `auto_return` off |
| `event_id` | default: a new id for `out`, the id of the last `out` for `in` |
| `at` | `"now"` (default: the PTS of the latest picture of the stream) or a PTS |
| `command` | `splice_insert` (default) or `time_signal` (with a Provider Placement Opportunity Start or End segmentation descriptor) |

The answer has the event id, the splice PTS, the PID and the section in hex. The cue goes out on
the next packets of the stream, so the HLS and DASH markers and the analyzer follow by themselves.

On the Overview tab of such a stream (under the preview and the status card), operators get "Ad break now" (with a duration) and "Return
now"; both ask for confirmation.

## Deciding what happens at a break

gammity passes a cue on and records it; it does not decide what the viewer sees during the break. With a
[`scte35.decide`](hooks-scte35-decide.md) hook your own service decides, per break, at the moment the cue arrives:
let the break pass, switch the stream to a slate input for its length, or switch to another input of the stream.

```json
"processing": { "scte35": { "decide": { "hook": "breaks", "slate": "slate", "max_break_s": 600 } } }
```

The hook sees the cue (`splice_insert` out, or a `time_signal` with a placement or provider opportunity start), the
time left until the splice and the inputs of the stream, and answers before the splice point. The switch is the
ordinary make-before-break switch at a keyframe, so a break starts and ends at the first keyframe at or after the
splice, not on the exact frame. The stream returns by itself at the end of the break (the cue's length, or the return
cue) or at `max_break_s`, and the stream events `ad_break_start` and `ad_break_end` say what happened. The cue itself
stays in the stream untouched: downstream players and ad servers still see it. It is not an ad server: it does not
insert ads, it only chooses an input. The failover controller treats the decision as a timed override above the
automatic rules and below a manual selection, see [failover.md](failover.md#outside-advice-the-external-layer).

## RTMP cue points

```json
{ "type": "rtmp", "id": "play", "mode": "listener", "ad_markers": "cue_point" }
```

An `rtmp` output (push to a server, or play from gammity) with `ad_markers: "cue_point"` sends every cue as an
`onCuePoint` data message with the splice time in seconds, the kind of cue (`out`, `in`, `other`), the event id, the
planned duration and the section in base64. See [rtmp.md](rtmp.md#scte-35-cue-points).

## Player compatibility

- `EXT-X-DATERANGE` with `SCTE35-*` is what Apple's HLS specification defines; AVPlayer, hls.js (the
  `dateRanges` of a level) and server-side ad insertion services read it.
  It needs `EXT-X-PROGRAM-DATE-TIME`, which `daterange` adds.
- `EXT-X-CUE-OUT`/`-CONT`/`-IN` is not in the HLS specification but is what many ad insertion
  systems (AWS MediaTailor, Broadpeak, Wowza, Flussonic) understand. Players that do not know the
  tags ignore them.
- `both` writes both styles, for a downstream that is not known.
- DASH: see above. Shaka Player and dash.js handle `urn:scte:scte35:2014:xml+bin` event streams as
  timeline regions/events; ad insertion is up to the application.

## Test material

`tests/fixtures/scte35_spts.ts` carries four cues (splice_insert out/in, time_signal placement
opportunity start/end) injected with TSDuck; `tests/fixtures/README.md` lists the commands.

## Turning manual ad breaks on

Manual ad breaks are off on a fresh server. They need two switches:

- `settings.manual_ad_breaks: true` (Settings → General in the dashboard), which allows them on
  this server at all;
- `processing.scte35.insert: true` on each stream that should get the controls.

While `settings.manual_ad_breaks` is off, the stream pages show no ad break controls and
`POST /api/v1/streams/{id}/scte35` answers `403` with code `manual_ad_breaks_disabled`. The switch
applies live; no stream restarts. Pass-through of SCTE-35 from the input and the HLS/DASH markers
do not depend on it.
