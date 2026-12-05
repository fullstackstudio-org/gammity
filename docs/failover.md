# Failover and seamless input switching

A stream can have several inputs. One is on air; the others are backups. This page describes how
gammity decides to switch and how it makes the switch invisible to viewers. The API side
(`backup` in the stream status, manual selection) is in [api.md](api.md#redundancy).

## When a stream switches

Every input has a `priority` (1 is the highest). Each running input is analyzed all the time and
counts as unavailable while one of the `fail_on` conditions holds:

| Condition | Holds when |
| --- | --- |
| `no_data` | no packets, or no elementary-stream packets, for `no_data_after_ms` (default 2 s for network inputs, 1 s for the others) |
| `no_psi` | the PAT or the PMT of the selected program is not known |
| `scrambled` | the program is scrambled (after descrambling, for inputs that descramble) |
| `cc_errors` | at least 10 continuity errors per second |
| `low_bitrate` | the bitrate of the last second stayed below `low_bitrate_percent` % (default 50) of the average of the last half minute, for `low_bitrate_s` (default 3) |

The default is `no_data` and `no_psi`. The `backup.mode` decides what happens:

- `active` (default): when the input on air has been unavailable for `down_after_s` without a
  break, the stream switches to the healthy input with the highest priority. It returns to an input
  with a strictly higher priority once that one has been healthy for `return_after_s`.
- `passive`: on failure the stream goes to the next input in priority order (after the last comes
  the first) and never returns by itself. This is what an Astra import with `backup: passive`
  becomes.
- `disabled`: only manual switching.

A manual selection (`POST /api/v1/streams/{id}/input`) overrides every mode until it is cleared.

### Outside advice: the external layer

Two [hooks](hooks.md) can put a say of your own service on top of the automatic rules, without replacing them. Both
only choose among the inputs the stream already has, and both lapse by themselves, so a dead hook always ends in plain
automatic failover:

- [`input.select`](hooks-input-select.md) gives a *preference*: prefer one input, avoid others (cheaper at night, the
  contribution feed that is known to be bad). It is asked at start, after every health change or switch and every
  `refresh_s`, and its advice holds for its `ttl_s`.
- [`scte35.decide`](hooks-scte35-decide.md) gives a timed *override* for an ad break: stay, go to the slate input or to
  another input, for the length of the break.

In order of strength, the controller follows: a **manual selection** of an operator, then the **override** of an ad
break, then the **preference**, then the **automatic** rules of the mode. A stronger layer always wins and the weaker
ones come back when it ends: after the break the preference applies again, and when you clear a manual selection the
advice still in force takes over. An input that is preferred starts if it is not running and the stream moves to it once
it has been healthy for two seconds (a settle time, so that a flapping input is not chased); the move is the usual
make-before-break switch at a keyframe, with the reason *external input preference* or *ad break*. The stream status
shows the layer in force in `backup.external`, and the switch history says why each switch happened. Neither hook is
frame accurate: both rely on the keyframe-aligned switch described below.

### Which inputs run

Inputs with a higher priority than the one on air keep running in `active` mode (their health is
needed for the return). The other inputs are started only when needed:

- when the input on air has been unavailable for `start_delay_s` (`preparing`);
- when the input on air is **degraded** (`cc_errors` or `low_bitrate`, whether or not those are in
  `fail_on`) and you turned `warm_on_degraded` on (it is off by default). The stream does not
  switch for that; it only starts the backup, so that a failure that follows is switched
  seamlessly. When the input on air recovers, the backup stops again `warm_grace_s` (default 10)
  after the last degraded moment;
- always, with `warm_standby: true`.

By default backups are therefore cold: a short `no_data` blip or a burst of continuity errors on
the input on air does not start them, and they only open their source once the input on air is
really failing.

While standby inputs are being prepared, the input a switch would most likely go to is also warmed
up (buffered, see below), so its newest keyframe is ready when the switch is decided.

**Trade-off.** A running input costs what receiving and analyzing it costs: its full bandwidth from
the source (an HTTP or SRT connection, a multicast join) and a little CPU (the analyzer and, while
warming up, the keyframe scanner and about one GOP of buffer, a few MB at most). With
`warm_standby` that is paid for every backup of every stream all the time. `warm_on_degraded` pays
it only while the input on air shows trouble, which is usually a short time. It is off by default,
so that backup sources (which may be paid or rate-limited, and are often unreachable when nobody
needs them) are opened only when the input on air is failing.

**Logging.** An input that is not on air stays out of the log about its own health: no "input
unavailable/available" and no "lost, retrying" lines for a backup or for a higher priority input
that is down; those go to debug level. The API, the dashboard (health, error counters, events) and
the metrics keep showing them. At info, warn and error level the log has the input on air going
unavailable or available, one line when a standby is being prepared, every input switch (with
`from`, `to` and the reason), "all inputs failed", and an input that fails while a switch to it has
been decided. A source on air that keeps failing to reconnect logs the first loss as a warning and
then one "still retrying" line per minute, with the number of failed attempts, until it recovers.

## How a switch is made

The switch is "make before break":

1. **Warm-up.** When the controller picks another input, gammity subscribes to it and buffers what
   it delivers, while the old input stays on air, even when it is degraded (continuity errors, a
   low bitrate). The buffer keeps about one GOP: everything from about one second before the
   newest keyframe.
2. **Ready.** The new input is ready when its PAT/PMT are known, data has been flowing for
   `switch_settle_ms` (default 300) and it has delivered a video random access point (an IDR
   picture for H.264, an IRAP picture for HEVC, an I picture for MPEG-2). A stream without video
   uses the PES starts of its first audio track instead.
3. **Cut.**
   - On a stream with `align`, when both inputs carry the same timeline, the content is joined instead: the old
     input stops right before a keyframe and the new one starts at exactly that keyframe, so nothing repeats and
     nothing is skipped (see [alignment.md](alignment.md#switching-inputs-without-a-jump)).
   - If the old input still delivers anything, the cut waits for the new input's next keyframe and
     happens the moment it arrives: the last packet of the old input is followed directly by the
     keyframe of the new one.
   - If the old input delivers nothing (300 ms without data), the cut is made at once at the newest
     buffered keyframe when that is at most one second old; the buffered data from there goes out
     at once (so a short burst of up to a second of data follows the outage). An older keyframe is
     skipped for the next one.
   - After `switch_max_wait_s` (default 10) the switch happens anyway: at the newest keyframe if
     there is one, otherwise at the live edge, where every stream starts at its next PES start.
4. **Splice.** From the cut point every elementary stream starts cleanly:
   - video starts at the keyframe; leading pictures of an open GOP (pictures with a PTS before the
     keyframe's, which refer to the previous GOP) are dropped, and a PCR they carried is kept in
     an adaptation-field-only packet;
   - audio starts at the first PES whose PTS is at or after the keyframe's PTS, so no audio from
     before the cut is heard (it may come before the keyframe in the multiplex);
   - subtitles, teletext and other streams start at their next PES start; PSI passes from the cut.

   - the old input ends cleanly too: a stream with a backup input forwards each PES of the input
     on air only once the next one on its PID starts (so it is complete), and video in
     display-closed groups (up to the next anchor picture, so with B-pictures no picture is left
     without the pictures shown before it). At the cut the held, incomplete rest is dropped. This
     also works when the input dies in the middle of a picture. It costs one PES of delay per PID:
     40 ms for 25 fps video without B-pictures, up to the group between two anchors (typically
     120 ms) with them, released in one go. Streams with a single input do not hold anything.

Continuity counters continue on every PID. The regenerated PMT gets a new version only if the
composition of the program changes.

Manual switches and returns go through exactly the same steps.

## Timestamps (`processing.timestamps`)

Every input has its own clock, so the PCR, PTS and DTS of the new input have nothing to do with
those of the old one.

- `continuous` (default): on a switch gammity adds an offset to every PCR, PTS and DTS of the new
  input (33-bit arithmetic, so a wrap of either clock is no problem). The first picture of the new
  input gets the DTS of the old input's last picture plus one frame duration, and is never shown
  before the old input's last shown picture. The distance between DTS and PCR (the decoder buffer
  delay) of the old output is kept, so the PCR runs on without a jump too; when the new input needs
  a longer delay, its own delay is kept and the pictures move on by the difference instead. No
  `discontinuity_indicator` is set: receivers, players and the HLS segmenter see one timeline. The
  `pts_adjustment` of SCTE-35 cues is shifted by the same offset, and subtitle and teletext cues
  are timed by their PES PTS, which moves with everything else. After an outage the timeline
  continues where it stopped, so the output then runs that much behind the wall clock.
- `passthrough`: every input keeps its own clock. The switch is flagged with a
  `discontinuity_indicator` on the PCR PID, and HLS outputs start a new segment with
  `#EXT-X-DISCONTINUITY`.

A source discontinuity inside one input (a looping file) is passed on as it is in both modes. The holdback of the
input on air (see above) releases everything it holds when the video goes back in time, so the old pass ends before
the new one starts, and audio the old input sent before such a jump does not trim the next input's audio at a switch.
When a switch cuts at the first keyframe after such a jump, an audio frame muxed before the keyframe starts the new
input's audio only if its PTS is at most 1 s after the keyframe's, so the last audio of the previous pass (later on the
old timeline) is not taken; from the keyframe on, the first frame at or after it starts the audio, however far after.

PCR restamping for constant-bitrate UDP (`cbr_kbps`) and in the multiplexer follows the rebased
PCR: with `continuous` the PCR after a seamless switch continues, so they keep their anchor; after
an outage the restamper sees the jump between its own clock and the source clock and re-anchors
with a discontinuity flag, as it does for any source discontinuity.

## What every switch reports

- **Log**: `input switch` with `from`, `to`, `reason`, `gap_ms` (the time between the last packet
  of the old input and the first packet of the new input in the output), `keyframe_aligned` and
  `wait_ms` (how long the new input warmed up after the switch was decided). For an input that
  died, the gap includes the time until the failure was detected (`down_after_s`).
- **Events**: the `input_switch` stream event (dashboard event list, WebSocket, webhooks) carries
  the same in a `switch` object, and its reason says it, for example `manual switch; gap 0 ms, at
  a keyframe`. The stream status has it for the last switch (`backup.last_switch.measured`).
- **Prometheus**: `gammity_input_switches_total{stream,reason}` (reasons `failover`, `return`,
  `manual`, `recovered`, `maintenance`: see [maintenance.md](maintenance.md)) and the histogram `gammity_input_switch_gap_seconds{stream}`.

## A fallback picture or video

The last input of a stream can be a fallback that is always available: an `image` input (a "no signal" slate,
see [operations.md](operations.md#no-signal-slate-the-image-input)) or a `file` input with `loop: true` (a VOD
clip). By its position it has the lowest priority, so the stream goes to it only when every real input is down and
returns to a real input once that has been healthy for `return_after_s`. The stream page sets it in the section
**When every input has failed** under the inputs (one list of answers: use the server default, keep sending the last
input, stop the outputs, show a picture, play a video, switch to another stream); the picture or video comes from the
[media library](media-library.md), where you upload it once and pick it for one stream, or for many streams at once with
**Set fallback** in the bulk editor.

`on_all_failed` (keep sending the last input, or stop the outputs) and the fallback answer the same question, so the
dashboard shows them as one choice. The fallback is appended as the stream's last input, so "every input failed" then
includes the fallback: `on_all_failed` is only used when there is no fallback, or when the fallback fails too. In the
dashboard, picking **Keep sending** or **Stop the outputs** means no fallback (on a stream it writes `backup.fallback:
"none"`, so the server default fallback does not apply), and with a fallback the same choice sits under More options
as **If the fallback fails too**.

When the stream is the source of a transcoder, put the fallback here, on the source stream, not on the rendition
streams: the fallback then goes through the transcoder and every rendition keeps its codec, picture size, PIDs and
ABR ladder, with silence for audio tracks the fallback lacks ([transcoding.md](transcoding.md#fallback-picture-and-video-through-the-transcoder)).
A non-rendition backup on a rendition stream bypasses the transcoder; the validation warns about it.

A stream that is transcoded itself (`streams[].transcode`) has this by construction: its inputs, backups and
fallback sit in front of the transcoder, so a failover never changes the PIDs, codecs or numbering of the
renditions and never restarts the worker. While the transcoder itself is down the stream sends its fallback too,
rendered for each rendition ([transcoding.md](transcoding.md#when-the-transcoder-is-down)).

## Global fallback

`settings.failover.fallback` gives every stream a fallback in one place, so a stream without one of its own still
shows something when all its inputs are down. It is one of:

| Value | The fallback |
| --- | --- |
| `{ "image": { "path": "/var/lib/gammity/media/slate.png", "text": "No signal" } }` | a picture (`path` or `url`, optional `text`), like an `image` input |
| `{ "file": { "path": "/var/lib/gammity/media/loop.ts" } }` | a clip played in a loop, like a `file` input with `loop: true` |
| `{ "stream": "slate" }` | another stream of this server, like a [`stream` input](inputs.md#another-stream-as-input) |
| `{ "gammity": { "from": ["node-b"], "stream": "slate" } }` | a stream of a cluster node or linked server, like a [`gammity` input](link.md) (`from`, `stream`, and optionally `stage`, `transport`, `latency_ms`) |

```json
{
  "settings": { "failover": { "fallback": { "image": { "path": "/var/lib/gammity/media/slate.png", "text": "No signal" } } } },
  "streams": [
    { "id": "news", "inputs": [{ "id": "main", "type": "udp", "address": "239.1.1.1", "port": 1234 }] },
    { "id": "sport", "inputs": [{ "id": "main", "type": "srt", "mode": "caller", "host": "203.0.113.10", "port": 9000 }],
      "backup": { "fallback": { "stream": "sport-slate" } } },
    { "id": "radio", "inputs": [{ "id": "main", "type": "http", "url": "http://203.0.113.20/radio.ts" }],
      "backup": { "fallback": "none" } }
  ]
}
```

How a stream gets its fallback:

1. A stream whose **last input is a fallback of its own** (an `image` input, or a looping `file` input behind another
   input, as the stream page and the bulk editor make them) keeps it. The global fallback does not apply.
2. Otherwise `backup.fallback` of the stream, when set: the same shapes, or `"none"` to have no fallback. It lives in
   `backup` with the other per-stream overrides of `settings.failover`.
3. Otherwise `settings.failover.fallback`.

The fallback in force is **appended at runtime** as the stream's last input, with a lower priority than every other
input (one more than the highest), and the id `fallback` (`fallback-2`, ... when the stream has an input with that
id). It is never written into the stream: the config file, `GET /config` and the config history keep it in one
place. The stream status shows it like the other inputs, and `backup.fallback` of `GET /streams/{id}/status` says
where it comes from: `origin` is `own`, `stream` (its `backup.fallback`), `global` or `none`, with `kind`, `input`
(the input id), `target` (the picture, clip or stream) and `skipped` (why a configured fallback does not apply).

Some streams never get the global fallback:

- the fallback stream itself, and every stream it reads (through `stream` inputs and fallbacks, directly or
  indirectly): it would loop. A per-stream fallback that makes a loop is a validation error;
- a rendition of a transcoder (a stream with a `transcode` input): a fallback there would bypass the transcoder. Its
  source stream gets it, so the transcoder encodes the fallback. For a stream transcoded itself (`transcode`) that is
  the input side of the stream; note that the per-rendition fallback that plays while the transcoder itself is down
  ([transcoding.md](transcoding.md#when-the-transcoder-is-down)) is only rendered from a fallback input of the
  stream's own, not from the global one.

**Changing it.** Setting, changing or removing a fallback (`settings.failover.fallback`, a stream's
`backup.fallback`, or an `image` input of its own) restarts nothing: the running streams whose fallback changes take
the new input set while they run (`reconcile_inputs` in the change plan; no other stream is touched). The input on
air keeps playing, the fallback starts only when failover needs it. Only when the fallback itself is on air at that
moment, and it is the one that changes or goes, does the stream restart (the plan says `restart` then); a stream
with a descrambling input restarts as well. The other `settings.failover` values apply live without any restart.

**Backup inputs** work the same way: adding, changing or removing an input that is not on air, or changing
priorities, is applied to the running stream (the failover logic then decides with the new priorities, for example
returning to a new input with a higher priority after `return_after_s`). Changing the input on air itself restarts
the stream. See [operations.md](operations.md#editing-while-running) for what restarts when.

### A stream without inputs

A stream with no inputs gets its fallback like any other stream (its own `backup.fallback`, else the global one),
appended as its only input: it is on air on the fallback (`backup.on_air` is `fallback`) until an input is added,
and then fails over to that input as usual. With no fallback at all it is off air in the state `no_input`
([inputs.md](inputs.md#a-stream-without-inputs)).

## Settings

All in `settings.failover`; `streams[].backup` overrides any of them per stream. Changes apply to
running streams without a restart.

| Setting | Default | Meaning |
| --- | --- | --- |
| `down_after_s` | 5 | seconds the input on air must be unavailable before the stream fails over |
| `return_after_s` | 10 | seconds a higher priority input must be healthy before the stream returns |
| `no_data_after_ms` | per type | `no_data`: milliseconds without data (or without elementary-stream data) before an input counts as `no_data`, 200 to 30000. Default 2000 for `http`, `hls`, `srt` and `rtsp` inputs (short TCP stalls of a source are common and recover by themselves) and 1000 for `udp`, `dvb`, `file`, `image` and `stream`; an explicit value applies to every input of the stream |
| `initial_delay_s` | per type | grace after an input starts before it can count as unavailable |
| `start_delay_s` | 5 | seconds of unavailability before standby inputs are started; with `no_data` it counts from the last packet, so a `start_delay_s` shorter than the `no_data` window still warms the backup before the failover |
| `on_all_failed` | `keep_last` | `keep_last` or `stop` when every input failed |
| `warm_standby` | false | keep every input running |
| `fail_on` | `no_data`, `no_psi` | conditions that make an input unavailable |
| `warm_on_degraded` | false | start the backup while the input on air is degraded |
| `warm_grace_s` | 10 | how long such a backup keeps running after the input recovered |
| `low_bitrate_percent` | 50 | `low_bitrate`: share of the recent average bitrate |
| `low_bitrate_s` | 3 | `low_bitrate`: how long the bitrate must stay below it |
| `switch_settle_ms` | 300 | how long the new input must deliver data before it goes on air |
| `switch_max_wait_s` | 10 | the switch happens at the latest this long after it was decided (the old input stays on air meanwhile; transcoders often send a keyframe only every few seconds) |
| `fallback` | none | what a stream sends when all its inputs failed, appended as its last input; see [Global fallback](#global-fallback) |

`processing.timestamps` (`continuous` or `passthrough`) is set per stream.

## Measured

On the Linux test VM (4 cores, shared with other jobs), with debug builds:

- **End-to-end test** (`tests/e2e/tests/seamless.rs`): three 25 fps H.264 + AAC inputs at the same
  mux rate (two looping files and an HTTP-TS source that stops serving abruptly), 20 switches: 17
  manual, two returns and one failover. Every switch was at a keyframe. Gap between the old
  input's last packet and the new input's first: 1 to 35 ms for the manual switches and returns
  (below one frame of 40 ms), 2.0 to 2.2 s for the failover of the dead input (its detection time,
  `down_after_s: 2`). The UDP and the HLS output decode without a single error (`ffmpeg -v error`),
  every video DTS step is exactly one frame, the audio has neither gaps nor overlaps, TSDuck finds
  no continuity error, and the HLS playlist has no `#EXT-X-DISCONTINUITY`.
- **A production channel** (720p H.264 from two transcoders over HTTP-TS, `backup.mode:
  passive`), 10 forced switches between its two inputs, recorded over UDP: all 10 at a keyframe,
  gaps 1 to 44 ms (one earlier run: up to 85 ms), the target warmed up for 0.5 to 4.9 s (the
  transcoders send a keyframe every few seconds), every video DTS step exactly one frame, no
  continuity error, and no video decode error besides the ones from joining the recording mid-GOP
  (the same as a recording of one input without switching). These two transcoders send different
  audio codecs (AAC and MP2): the PMT then changes on every switch, which a player that rereads
  the PMT handles and a decoder fixed on one codec does not.

## Server failover

Everything above is failover between the inputs of one stream on one server. To survive the loss of a whole server,
run two servers as a hot-standby pair (`cluster.standby`): both run every stream, and the push outputs (multicast,
modulators, SRT callers, RTMP and HTTP push, Simulcrypt) send only from the active one; when it fails, the other takes
over within `dead_after_ms` (default 1.5 s). See [The hot-standby pair](cluster.md#the-hot-standby-pair), including
what viewers see at a switch and how keepalived moves a virtual address along.

To make several servers send the same channel at the same moment, so that a viewer who moves to another server (or a
balancer that sends one there) sees neither a jump nor a repeat, use [cluster alignment](alignment.md). A failover between
inputs of one stream happens in front of its alignment buffer: the buffer absorbs the difference as a wait or a skip at
the next keyframe and puts the server back on the group's schedule.
