# Hook: `scte35.decide`

A broadcaster marks ad breaks in the stream with [SCTE-35 cues](scte35.md): *a break of 120 seconds starts here*. gammity
passes the cues on. With a `scte35.decide` hook it can also **act** on them: for each break your own service says whether
the stream carries on as it is (`pass`), switches to a *slate* input (a picture, a loop, an other feed) for the length of
the break (`slate`), or switches to another input of the same stream (`replace`). That is how a channel blacks out a break
it has no rights to, covers it with a holding picture, or sends a regional feed in its place.

## What this hook is not

It is a **switch between inputs of one stream**, not an ad server.

- **Keyframe accuracy, not frame accuracy.** The stream switches the way it does for every [input
  switch](failover.md#how-a-switch-is-made): at a keyframe of the input it switches to. Where the splice point of the cue
  lies between two keyframes, the picture changes at the next keyframe of that input, so up to one GOP (typically 1 to
  2 seconds) after the splice time. The same holds for the way back. A seamless splice into a frame is not offered.
- **The cue is not rewritten.** It passes through untouched, so downstream systems still see the break (and the
  [HLS and DASH markers](scte35.md#hls-markers) are made as before).
- **No VAST, no ad insertion, no per-viewer ads.** The replacement is one of the inputs you configured. Making the
  replacement is the job of whatever feeds that input.
- **Not for pre-rolls shorter than about a second.** The hook must answer in time (below); a break that is announced too
  late passes, by design.

This page covers one hook point. The request, the signature and the status route are common to all hooks and described
in [hooks.md](hooks.md). `scte35.decide` is a *decision* hook: it is asked at a decision point (a break is coming), within
a time limit, with an explicit fallback: the break passes.

## Configuration

An endpoint of type `scte35_decide`, and a binding on every stream that asks it:

```json
{
  "hooks": {
    "endpoints": [
      {
        "type": "scte35_decide",
        "id": "breaks",
        "url": "https://hooks.example.net/gammity/breaks",
        "secret": "${env:GAMMITY_HOOK_SECRET}",
        "timeout_ms": 1000
      }
    ]
  },
  "streams": [
    {
      "id": "news",
      "inputs": [
        { "type": "hls", "id": "main", "url": "https://origin.example.net/news/index.m3u8" },
        { "type": "file", "id": "slate", "path": "/srv/slates/please-stand-by.ts", "loop": true }
      ],
      "processing": {
        "scte35": {
          "decide": { "hook": "breaks", "slate": "slate", "max_break_s": 600, "params": { "min_break_s": "20" } }
        }
      }
    }
  ]
}
```

The keys of [hooks.md](hooks.md#configuration) apply to the endpoint. `timeout_ms` is 100 to 5000 and defaults to 1000: the
answer is only useful before the splice point.

| Key of `processing.scte35.decide` | Default | Meaning |
|---|---|---|
| `hook` | (required) | the id of a `scte35_decide` endpoint |
| `slate` | none | the id of the input of this stream that the answer `slate` switches to |
| `max_break_s` | 600 | the longest a break may keep the stream away from its input, 1 to 3600 |
| `params` | `{}` | values sent to the hook with every question: at most 16 entries of 256 characters, visible in the dashboard and the API, so no credentials |

`decide` works with or without `insert` (the manual ad break controls of the same section). The config check refuses a
`hook` that is not a `scte35_decide` endpoint and a `slate` that is not an input of the stream, and warns about a stream
with one input (a break has no other input to switch to). A disabled endpoint is not asked: every break passes. Changing
the binding applies live.

## Which breaks are asked about

The hook is asked once for every cue that **starts** a break, in the outgoing stream of a stream that has the binding:

- a `splice_insert` that leaves the network (`out_of_network_indicator`), also an immediate one;
- a `time_signal` with a segmentation descriptor that starts something: segmentation types `0x22` (break start), `0x30`
  and `0x32` (provider or distributor advertisement start), `0x34` and `0x36` (placement opportunity start), `0x38` and
  `0x3A` (overlay placement opportunity start) and `0x44` and `0x46` (ad block start).

Cues that end a break, cancel one, a `splice_null`, a `splice_schedule` and every other command are not asked about.
Senders repeat a cue a few times before its splice time: a cue of the same event as a break that is running, or decided
less than 10 seconds ago, is the same break and is never asked twice. Cues that are inserted by hand with
[`POST /streams/{id}/scte35`](scte35.md#inserting-cues) are cues like any other and are asked about too.

**A stream transcoded inline** ([transcoding.md](transcoding.md)) runs as parts: its inputs and its switching sit in
front of the transcoder, in the internal part `<id>~source`. The cues of such a stream are taken from that part, where
the input's cues are, and the hook is asked with the stream's own id (`"stream": "<id>"`, never `<id>~source`); a
`slate` or `replace` switches the inputs of the stream. Cues on the renditions (when the encoder passes them through)
are not asked about again. The `ad_break_start` and `ad_break_end` events carry the stream's id with `part: "source"`.

## The request

On top of the [common fields](hooks.md#the-request):

| Field | Meaning |
|---|---|
| `stream` | the stream id |
| `params` | the `params` of the binding |
| `cue` | the cue, as the [stream events and `GET /streams/{id}/scte35`](scte35.md#analysis) show it, below |
| `starts_in_ms` | how long until the splice point, measured against the clock of the stream when the cue arrived (`0` for an immediate cue, or a splice point that has passed) |
| `inputs` | the ids of the inputs of the stream, in config order |

The `cue` has `seq`, `source` (`input` or `manual`), `at_ms`, `pid`, `command` (`splice_insert` or `time_signal`),
`event_id`, `kind` (`out`), `duration_ms` (the planned length of the break, when the cue says), `pts` (the splice time with
the adjustment applied), `pts_adjustment`, `immediate`, `cancel`, `encrypted`, `segmentations` (each with `event_id`,
`type_id`, `type_name`, `duration_ms`, `upid_type`, `upid_type_name`, `upid`, `segment_num` and `segments_expected`),
`summary` (a line for people) and `section` (the section in hex).

```json
{
  "hook": "scte35.decide", "v": 1, "id": "9d1a7c0e5b3f4a28a6d4e1c07b9f2a10",
  "time": "2026-12-05T20:14:07.310Z", "host": "edge1", "gammity_version": "0.8.3",
  "stream": "news", "params": { "min_break_s": "20" },
  "starts_in_ms": 1850, "inputs": ["main", "slate"],
  "cue": { "seq": 41, "source": "input", "at_ms": 1796501647300, "pid": 500, "command": "splice_insert",
           "event_id": 4242, "kind": "out", "duration_ms": 30000, "pts": 900000, "pts_adjustment": 0,
           "immediate": false, "cancel": false, "encrypted": false, "segmentations": [],
           "summary": "splice_insert out, 30 s, event 4242", "section": "0xFC302F..." }
}
```

## The answer

| Answer | Meaning |
|---|---|
| `200` with `{ "action": "slate" }` | switch to the `slate` input of the binding for the break |
| `200` with `{ "action": "replace", "input": "regional" }` | switch to that input of the stream for the break |
| `200` with `{ "action": "pass" }`, `204`, an empty body or `{}` | do nothing: the break passes |
| a `4xx`, a failure, a time-out, an answer after the deadline | the break passes |

| Field | Meaning |
|---|---|
| `action` | `pass`, `slate` or `replace`. Without it `pass` |
| `input` | for `replace`: an input of this stream |
| `duration_s` | a number above 0 (at most a day): end the break after this many seconds, when that is shorter than the cue's own duration |

`slate` needs the `slate` of the binding, and `replace` needs an `input` that exists: an answer that does not have them,
an unknown action or a bad `duration_s` is **not used at all** and the break passes (and is logged at `warn`).

### How long a break lasts

The break starts at the splice point and lasts until the first of:

- the length the cue announces (`duration_ms`);
- the `duration_s` of the answer;
- `max_break_s` of the binding;
- the **return cue**: a `splice_insert` that returns to the network, or the matching end of a segmentation (same event),
  read from the outgoing stream or, while the stream is on the replacement, from the input that was on air. The break ends
  at the splice point of that cue;
- a cue that **cancels** the break.

The stream then goes back to the input it was on, or to the preferred input if there is one and it is healthy, otherwise to
the best healthy input. A break also ends early when the input it switched to is unhealthy at the splice point or fails for
`down_after` during the break: the stream does not stay on a dead slate. A manual selection of an operator outranks a break
(see [the order of precedence](failover.md#when-a-stream-switches)), and a later break takes over from an earlier one.

## Time: when the answer must be there

The splice point is the PTS of the cue measured against the clock of the stream when the cue arrived. The hook is asked
once, right away, and gets at most `timeout_ms`, or the time left to the splice point minus half a second, whichever is
shorter. Then:

- the answer is in time: the replacement input is started at once (so it is warm at the splice point) and the stream
  switches at the splice point, at a keyframe of that input;
- there is no time left (the splice point is less than half a second away), the hook does not answer in time, it answers
  nonsense, or the clock of the stream is not known: the break **passes**, and the log says why;
- an immediate cue (no splice time) is switched as soon as the answer is there.

The stream is read for cues every 200 ms, so a cue needs to be announced at least about one second before its splice point
to be decided in time; broadcasters send them 4 to 10 seconds ahead, and repeat them. Nothing runs on the data path: the
hook is awaited in a task of its own, never in the stream.

## What the stream tells

Each break is logged (stream, hook, `action`, `input`, the time to the splice point, the length), and published as two
stream events (`stream.event`, listed on the stream page next to the `scte35` events; they are not alert events):

| Event | When | Fields |
|---|---|---|
| `ad_break_start` | the splice point is reached (also for a break that passes) | `input` (the input switched to, absent for `pass`), `from` (the input on air before), `reason` (the action and the hook), `scte35` (the cue) |
| `ad_break_end` | the break is over, with the reason: the cue's length, `duration_s`, the return cue, a cancel, `max_break_s`, an input that failed | `input` (the input the stream returns to), `from` (the input of the break), `reason`, `scte35` |

The failover state of the stream has the break in `backup.external` while it is scheduled or on air: `{ "source": "scte35",
"hook": "breaks", "prefer": "slate", "from_ms": ..., "until_ms": ..., "on_air": true }`. `on_air` is false between the moment
the break is decided and the splice point. The switches show in the switch history as *timed override* and *end of timed
override*.

## Status

`GET /api/v1/hooks` shows the endpoint like any other, with `bindings` containing `scte35:<stream>` for every stream that asks
it. The counters of [hooks.md](hooks.md#status-and-testing) are per question: `calls`, `ok`, `refused`, `errors`, `timeouts`.

### The test button

`POST /api/v1/hooks/test` sends one question about a made-up break (a `splice_insert` that leaves the network for 30 seconds,
starting in 5 seconds) with `"test": true`, in one attempt, without the cache or the breaker. It counts nothing and
switches nothing:

```json
{ "id": "breaks", "endpoint": { "type": "scte35_decide", "id": "breaks", "url": "https://hooks.example.net/gammity/breaks" },
  "stream": "news" }
```

`stream` is optional. With it the question has the inputs, the `slate` and the `params` of that stream (`422 unknown_binding`
when the stream does not exist or does not ask this hook); without it the first stream that asks the hook is used, else a
sample with the inputs `main` and `slate`. The answer is checked as in production: the summary says what the hook would do
(*For a 30 s break the hook switches to the slate*, with the input, the action and the break length), or why the answer is
no good.

### Metrics

The families of [hooks.md](hooks.md#metrics) apply with `point="scte35.decide"`. The number of breaks per action is the
number of log lines and events; there is no extra metric family. The cues themselves are in `gammity_scte35_cues_total`
([scte35.md](scte35.md#analysis)).

## Security notes

- **The hook decides what goes on air** during a break, within the inputs you configured. It cannot add an input, change an
  address or switch to anything that is not an input of that stream. A compromised hook can black out or replace breaks,
  nothing else. Protect it with a `secret`, TLS and signature verification.
- **A hook that fails is harmless:** the break passes. A hook that is asked for every cue of a busy stream is rate limited
  by the stream itself: one question per break.
- The request holds the cue (which can hold a UPID, such as an Ad-ID), the stream id and the input ids; never an address.
- **Never put a secret in `params`**; they are visible in the dashboard and the API.

## Example: a slate for breaks longer than 20 seconds

A channel carries short station breaks that it wants to keep, and long commercial breaks that it has no rights to
distribute on this platform and wants covered by a holding picture. The binding names the `slate` input; `params.min_break_s`
is the limit, so one hook serves every stream.

The handler sits in the endpoint of [hooks.md](hooks.md#writing-an-endpoint); its `verify` function is the one of
[Signing requests](hooks.md#signing-requests).

Python:

```python
@hook("scte35.decide")
def decide(request):
    limit_ms = int(request["params"].get("min_break_s", "20")) * 1000
    cue = request["cue"]
    length_ms = cue.get("duration_ms")  # absent: the cue does not say how long the break is
    if length_ms is None or length_ms <= limit_ms:
        return 200, {"action": "pass"}
    # The slate input of the binding. The break ends at the length of the cue or at the return cue.
    return 200, {"action": "slate"}
```

PHP (put it between `gammity_verify()` and the line `$body = file_get_contents('php://input');` of the skeleton):

```php
$handlers['scte35.decide'] = function (array $request): array {
    $limitMs = (int) ($request['params']['min_break_s'] ?? 20) * 1000;
    $lengthMs = $request['cue']['duration_ms'] ?? null;  // absent: the cue does not say how long the break is
    if ($lengthMs === null || $lengthMs <= $limitMs) {
        return [200, ['action' => 'pass']];
    }
    // The slate input of the binding. The break ends at the length of the cue or at the return cue.
    return [200, ['action' => 'slate']];
};
```

What happens: the cue of a 30 second break reaches the hook about two seconds before the splice point. The hook answers
`slate`; the slate input starts, and at the next keyframe of the slate after the splice point the stream shows it. 30
seconds later (or when the return cue passes) the stream returns to `main` at a keyframe, and `ad_break_end` is published. A
15 second break answers `pass` and nothing changes. If the hook is down, every break passes.

## Dashboard and API

The binding is the `decide` object of `processing.scte35` in the config of a stream. The state is `backup.external` of the
stream status, the events are `ad_break_start` and `ad_break_end` of the stream, and the endpoint is in
[`GET /hooks`](api.md#hook-endpoints).
