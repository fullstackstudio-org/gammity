# Cluster alignment

The same channel can run on several servers of a cluster, each with its own path to the source: a DVB server may be
12 seconds behind another one, a CDN input 30 seconds behind both. A viewer or a balancer that moves from one server to
another, or a failover from one server to the next, then sees a jump forward or a repeat.

**Alignment** makes the servers you choose send the same picture of a channel at the same moment. Each server holds
the channel back by what it needs and no more: the server that receives the content last plays it with the smallest
delay you allow, every server that is ahead holds it for as much longer as it is ahead.

```json
{
  "settings": { "align": { "min_s": 3, "max_s": 45 } },
  "streams": [
    { "id": "news", "align": {} },
    { "id": "sport", "align": { "with": ["dvb-2", "cdn-1"], "min_s": 4, "max_s": 60, "retarget": "manual" } }
  ]
}
```

`align` on a stream turns it on; every key is optional and falls back to `settings.align`. The whole file is
[examples/align.json](../examples/align.json) (documentation addresses only). Alignment needs a
[cluster](cluster.md): a server that is alone in its set, or not in a cluster at all, plays with a plain fixed delay of
`min_s` and says `alone`.

## What it does

A stream with `align` has a **playout buffer** at the end of its stream task, in front of everything that reads the
stream: every output, the DVR and the pulls of other servers get the delayed stream. Because it sits behind the
stages (descrambling, filtering, timestamps, program tables) it works for every input type, including a DVB adapter that
several streams share.

Every second the cluster's controller (the **decider**) talks to every member of an align set. It tells each member
"the picture with this PTS goes out at this moment" (the **plan**) and reads back what the member sees: which
keyframes arrived when, its buffer, its error against the plan. The members need no knowledge of each other; the
buffer places each picture where the plan says, by content, so an outage, a switch of input, a late start and a
change of the group's delay are all the same mechanism: wait for early content, skip content that is late, leave a gap
where content is missing.

Which servers belong together:

- Servers share an **align key**: the stream id, unless `align.key` names another one (for node-local streams with
  different ids).
- `align.with` names the other servers and groups to align with, like `from` of a `gammity` input. Left out, every
  server that runs the channel with `align` is in the set. Each server applies its own `min_s` and `max_s`; the
  configs need not agree.
- A server whose input on air pulls the channel from another member of the set (a `gammity` input) is downstream of
  that member and cannot be aligned with it. It says `fed_by_member` and simply follows.

## The minimum and the maximum

Every server gets a **window** for its delay: from `min_s` (or the stable-mode delay of the input on air, when that is
larger) up to `max_s`. The channel has a **lag** on each server: how much later than the earliest server it
receives a given picture. A server whose lag is `L` and whose delay is `d` sends the picture `L + d` after the earliest
server received it, so servers are aligned when `L + d` is the same on all of them. That common value is the group's
**target** `T`, and each server's delay is `T - L`.

Each server can follow the targets from `L + min` to `L + max`. The decider picks the smallest `T` that lies in as many
of those ranges as possible, so the server that receives the content last buffers exactly its minimum and every other
server buffers its minimum plus how far it is ahead.

Worked example, `min_s` 3 and `max_s` 45: server DVB 2 has lag 0 s, DVB 1 has lag 12 s, the CDN server lag 30 s.

| Server | Lag | Can follow `T` from | to | Delay at `T = 33 s` |
| --- | --- | --- | --- | --- |
| DVB 2 | 0 s | 3 s | 45 s | 33 s |
| DVB 1 | 12 s | 15 s | 57 s | 21 s |
| CDN | 30 s | 33 s | 75 s | 3 s |

The smallest `T` all three can follow is 33 s, so DVB 2 buffers 33 s, DVB 1 21 s and the CDN server 3 s, and all three
send the same picture at the same moment. Nobody buffers more than the alignment needs.

The first target of a channel waits until the decider has matched the keyframes of every server it has heard from
(also a server that is slow to answer, or whose input was already running when it started and first reports content
the faster servers never received), at most `max_s` plus 10 seconds after it first saw the channel. A server on
another source does not hold it back.

A server that does not fit the chosen target is not hidden:

- **Behind** (`too_far_behind`): the server receives the channel too late for the others to wait for it
  (`T` is below `L + min`). It plays with its minimum and the state says by how many seconds it lacks.
- **Ahead** (`max_reached`): the server would need more than its `max_s` to wait for the others (`T` is above
  `L + max`). It buffers `max_s`, never more, and says how many seconds it would still need.

Both rejoin by themselves when a later plan fits them. If the spread of the servers is larger than `max_s - min_s`, the
decider keeps the largest group of servers that fit together; the others are reported, not silenced.

**A buffer never exceeds `max_s`, on any server.** The one exception is a jump of the source's own clock of more than a
second (an encoder restart): the buffer may briefly hold more to catch up in one step instead of dropping frames.

### The target is sticky

The target is not recomputed for every change; each move of it is visible to viewers (see below), so the rule that
avoids moves is also the rule that keeps buffers.

- While the current `T` fits as many servers as any other choice (tested with a margin of 250 ms), it stays. When the
  latest server fails, leaves or becomes faster, the others keep their buffers; the server that returns with its old
  lag fits again at once.
- The last lag of a server that is away stays in the calculation (for 24 hours), so a restart of one server, or of the
  whole cluster, lands on the same target.
- With `retarget: auto` (the default) the target **rises by itself** when a server has been behind for `raise_after_s`
  (60 s), a higher target fits more servers, and the target did not move in the last ten minutes. It never rises above
  the smallest `max_s` of the servers that fit, so no server is asked for more than its maximum.
- With `retarget: manual` the target never moves by itself.
- The target **never falls by itself**. **Tighten** (stream page, the Alignment tab, `POST .../align/retarget`) computes
  the smallest fitting target again for the servers that are present now, and moves the group to it.

## What viewers see

A transport stream cannot change its delay invisibly: raising the delay by x seconds is an x second pause, lowering it
skips x seconds of content (stretching time would break receivers that lock on the PCR). That is why the target moves
rarely, and why every move happens on **all members at the same picture and the same moment**:

- A **rise** is a pause of the difference on every member, a **fall** (Tighten) is the same stretch skipped on every
  member. The servers stay aligned with each other throughout; their viewers pause or skip together. The new target
  holds from a picture 5 seconds ahead, so the change is planned, and the dashboard confirmation of Tighten names the
  skip.
- A **single server that deviates** (after an outage, a local input switch, a late start) is put back on the unchanged
  group schedule by itself, with a wait or a skip at a keyframe. Nothing happens to the other servers.
- **While a server starts** (a restart, a stream turned on) it holds its output back until it has its plan, for at
  most 8 seconds after the first content arrived, and then starts on the schedule: its first keyframe is aligned like
  every other one. Content that is already overdue on the plan by then is skipped, so the start is at most a few
  seconds later than it would be with the minimum alone. Without a plan in those 8 seconds (no controller, or the
  very first start of a cluster, where the decider first collects every server's keyframes) it plays with its
  minimum and steps onto the plan when it comes. A server that is `alone` does not wait. See
  [Measured](#measured).
- Output timestamps stay continuous across every wait and skip (PCR, PTS, DTS and continuity counters are folded), so
  receivers see a pause or a jump in content, not a timestamp error. This also means `processing.timestamps:
  passthrough` is not kept through an aligned buffer (a validation warning says so).
- During a gap in the input the program tables are repeated every 400 ms, so players keep the stream open.
- Segments of HLS and DASH outputs are cut from the delayed stream; their numbers and cut points are still per
  server, so only the moment of the content is aligned, not the segment names.

## Radio and scrambled channels

A channel without clear video has no keyframe to line up on: a radio programme, or a TV channel that is passed on
scrambled (no descrambling on the server, so the picture data cannot be read). Such a channel is identified by its
**PCR** instead:

- The buffer takes a point on a fixed grid of the program clock: the first packet with a PCR at or after every half
  second of PCR time (a multiple of 45 000 ticks of the 90 kHz base). Every server that receives the same transport
  stream finds the same packets, wherever it started receiving. Each point is a sample of its PCR and a digest of that
  packet's payload (of the scrambled bytes when it is scrambled; the adaptation field with the PCR is always clear).
- The plan is in PCR time for such a channel, and the waits and skips happen at the grid points, so a step moves
  content in half-second units instead of GOPs. Output timestamps stay continuous as for video.
- A stream counts as scrambled when the transport scrambling bits of its video packets are set. The first packets
  decide; after that a change needs 32 packets in a row, so a stray packet does not flip it.
- When a channel changes between the two (scrambling ends, or video appears on a radio service), the samples change
  kind. Samples only match samples of their kind, so that is a jump to another timeline: the server says
  `different_source` (`timeline_jump`), plays on without a step, and the decider lays the plan on the new timeline
  while every server keeps its delay.
- Only a channel **without any PCR** is `unsupported` (`no_pcr`): it has nothing to sample. Such a stream does not play
  through the buffer at all, as before. A source counts as without PCR after 10 000 packets without one; until then it
  says `no_plan`.
- Stable mode cuts such a channel on the same grid, so a merge of two inputs of a radio or scrambled channel also
  happens at half-second units.

**Mixed cluster.** Samples of the PCR grid travel in a separate list of the exchange (`pcr_samples`), next to the
keyframes (`samples`). A decider of stage 1 does not know that list and ignores it, so it never takes a PCR sample for
a keyframe: with such a controller, radio and scrambled channels stay `no_plan` on the upgraded servers and play with
their minimum, and video channels align as before. A server of stage 1 under a newer controller reports radio as
`unsupported` (`no_video`, shown as such) and is left out of the plan. Once every server runs the new version,
including the controller, radio and scrambled channels align.

## The same encode with other timestamps

A server may receive the same encode through a hop that **restamps** it: a provider's remux or a relay that rebases
PTS and PCR, or another gammity with `continuous` timestamps after it failed over between inputs. The pictures are the
same, but every timestamp is moved by a constant. Such a server is aligned too:

- When no run of keyframes matches with equal PTS, the decider matches on the **digest of the picture data alone**: a
  run of eight consecutive keyframes found in another server's history with the same digests, one lag and one PTS
  difference (within two ticks of the 90 kHz clock, taken around the 33-bit wrap, so a hop whose timestamps wrap at
  another moment is no problem).
- The server then gets a **PTS shift** with its plan (`pts_shift` of the exchange): its buffer adds it to every PTS
  before it places content, so it plays to the same schedule as the others. Nothing changes in its output timestamps.
- Which timestamps the plan is on is chosen once: the servers that are already on the plan keep their shift, otherwise
  the most servers keep their own timestamps. When the hop restarts with another offset the server is matched again
  and gets its new shift in a new generation of the plan; the target and every other server's delay stay. A server
  that is off the plan's timestamps for a minute forgets its old shift.
- When the matches contradict each other (A matches B and B matches C at equal PTS, but A matches C at another
  difference), the matches most other servers confirm win, then the ones with equal PTS; a contradicting match is left
  out. A server most of whose matches contradict the others is set apart.
- A picture that does not change (a test card, black) has the same digest at every keyframe, so any PTS difference
  would fit: that is **no match**, and a restamped server stays `different_source` until the picture moves again. A
  shift found before the picture stood still is kept. With equal PTS a still picture matches as before.
- Content that **repeats** (a loop, a clip played twice, a test pattern) would match itself a few seconds or minutes
  off. A PTS difference closer than five minutes to zero or to the difference the two servers already had is
  therefore only taken with **evidence**: the other server recorded the moments those pictures would have at the old
  difference, and has other pictures there (at least four keyframes, none the same). A loop gives no such evidence (the
  other server has the same pictures there, or has not recorded those moments yet); a hop does. So a gammity relay with
  `continuous` timestamps, which starts on the source's own timestamps and moves them by frames to seconds when it fails
  over, is followed through every failover. A move of less than five minutes is recognised as soon as the other server
  has recorded the moments in question: at once for a move back, after about as long as the move for a move forward. A
  larger difference needs no evidence.
- **Radio and scrambled channels** are matched on their PCR grid, whose digest contains the PCR itself; a restamped
  one stays `different_source`.
- **Another encode** of the programme has other picture data, so other digests: it stays `different_source`.

Measured in the integration test (three processes on one machine, lags of 0, 4 and 9 s, the middle server behind a hop
whose timestamps wrap 15 s after it starts): all three aligned 6 s after the last source started, held 11, 7 and 2 s,
and sent every keyframe after the wrap within 6.5 ms of each other (three runs). When the hop then moved its
timestamps by 1.3 s, the server was aligned on a new plan with its new shift 10 s later, with the same target and
delays.

**Mixed versions.** A server reports in its facts that it applies shifts (`applies_pts_shift`). The decider never
gives a shift to a server that does not (an older version), and a server that stops reporting it loses its shift: the
plan may still be on that server's timestamps, with the others shifted onto them, but a server that would need a shift
itself stays `different_source`, exactly as before. When the plan's timestamps are chosen, servers that can be on the
plan count first, then servers that keep the shift they have, then servers that keep their own timestamps: an older
server can pull the plan onto its timestamps, but a plan that is already running is not moved just because more
servers would then need no shift. An older controller sends no shifts at all, so under it a restamped server stays
`different_source` too. The fields are additive; nothing else in the exchange changes.

## States and reasons

The state of a stream on one server (`align.state` in the API, the first word on the stream page):

| State | Meaning |
| --- | --- |
| `aligned` | On the plan, within `tolerance_ms` (100). |
| `converging` | On a plan that fits, not within the tolerance yet: a step or the slow correction is under way. |
| `behind` | Too late for the group: plays with its minimum. Reason `too_far_behind`, with the seconds it lacks. |
| `ahead` | Too early for the group: holds its maximum. Reason `max_reached` (the seconds it would still need) or `byte_cap` (the `max_bitrate_mbps` cap leaves less room than the maximum). |
| `alone` | Alone in its set, or no cluster: plays with its minimum. |
| `no_plan` | No plan yet (a first start, or no decider): holds the output back for up to 8 s after the start, then plays with its minimum. |
| `different_source` | The content is not on the timeline of the plan (another encoder, a jump of the source, a restamped picture that does not change; see [the same encode with other timestamps](#the-same-encode-with-other-timestamps)). Reason `timeline_jump`. The server plays on without a step until the decider has a plan for the new timeline. |
| `unsupported` | The stream has no clear video and no PCR to sample: reason `no_pcr`. A server of stage 1 says `no_video` for every stream without video. |
| `fed_by_member` | The input on air pulls the channel from another member of the set. |
| `off` | `align` is off. |
| `no_memory` | The memory budget of the server (`settings.align.memory_mb`) is spent: the stream plays with its minimum, whatever the plan asks, and shows it. See [Memory](#memory). |

Next to the state the dashboard shows the delay, its distance to the target, the lag and the reason in words; every
server of the set shows in a table (server, delay, lag, state). A member that did not answer the decider's last
exchange shows as `absent`.

`aligned` is within `tolerance_ms` of the plan. Steps at keyframes put a server on the plan exactly and a slow servo
(`slew_ppm`, at most 200 ppm, so at most 0.2 ms per second) holds it there against oscillator drift; the servo is also
what stops the buffer of a long-running channel from creeping empty or full. A server within the tolerance is not
stepped, so with the default 100 ms two servers can be about 100 ms apart and both say `aligned`; for a tighter group
lower `tolerance_ms` (see [Measured](#measured)).

Events (see [alerts.md](alerts.md#events)): `align_lost` when a stream has been `behind`, `ahead`, `no_plan`, `no_memory` or on
`different_source` for 10 seconds, `align_restored` when it is back, and `align_retarget` when the decider moves the
target; its text says who asked, and a request forwarded from another server reads `<actor> via <node>` (the actor is cut at 64 characters, the node is the one that signed the request). A stream that is `alone`, `off`, `unsupported` or `fed_by_member` never raises `align_lost`: those are
deliberate setups, not faults.

## Memory

A server that is ahead holds the content for as long as it is ahead, so the buffer of a channel is `delay x bit
rate`, bounded by `max_s x max_bitrate_mbps`. The fastest server of a set holds the whole spread for every channel:
200 channels of 8 Mbit/s with a spread of 30 s is 6 GB on that server.

- `max_bitrate_mbps` (default 20) is the cap of the bytes one channel's buffer may hold: where it leaves less room than
  `max_s`, the buffer keeps within it, and the state is `ahead` with the reason `byte_cap`.
- Validation estimates the worst case (`max_s` times `max_bitrate_mbps` per aligned stream) and warns on
  `settings.align` when it is large next to what the machine has. Lower `max_s` for the channels that need no wide
  window.
- **The node-wide budget** `settings.align.memory_mb` (default 1024, 64 to 65536; a setting of the node, streams
  cannot override it) caps the bytes all playout buffers of the server hold together. A buffer that would grow past
  the cap is refused: it plays with its minimum delay (the first step drops what it held above it, at a keyframe),
  reports the state `no_memory` (in the stream's `align` block, the Alignment view and the
  `gammity_stream_align_state` gauge) and raises `align_lost` once after 10 seconds. The plan is kept while it waits:
  when streams that took memory shrink or stop and the room for its plan (a quarter more than it needed when it was
  refused) is free, it steps back onto the plan and `align_restored` follows. A buffer is always granted what it
  needs to play with its minimum (about one and a half times the minimum plus a second of content), also when the
  cap is lower than that, so a budget never stops a channel, it only denies it the extra delay. Streams are served
  first come first served; a change of `memory_mb` applies at once and never cuts a buffer, the ones that hold more
  shrink on their own steps. Validation warns on `settings.align` when the worst case (`max_s` times
  `max_bitrate_mbps` per aligned stream) is above the budget.
- Defaults are 2 s and 30 s (1 to 60 and up to 120 are allowed). Raise `max_s` only as far as the real spread needs.

## Stable mode and failover

- **Stable mode** keeps its own buffer, in front of the failover, because that buffer is what hides a stalling source.
  Its delay counts as the server's floor: the playout buffer adds only what the alignment still needs, so no second is
  held twice. On an aligned stream an unwritten `stable.delay_s` follows `align.min_s` (but is at least 10 s, stable
  mode's own default) and an unwritten `stable.max_delay_s` is twice that delay, kept below `align.max_s`. Written
  values at or above `align.max_s` are errors. Changing
  `align.min_s` or `align.max_s` can therefore restart a stable input, as a change of its own delay does. See
  [inputs.md](inputs.md#stable-mode).
- **Failover** between the inputs of one stream (see [failover.md](failover.md)) happens in front of the playout
  buffer. On an aligned stream a switch between two inputs of the same content **joins the content**: see
  [Switching inputs without a jump](#switching-inputs-without-a-jump).
- An **inline transcoder** is aligned on its input side: the stream in front of it carries `align`, and `align` on a
  rendition stream is a validation error pointing at the source. Renditions of different servers then differ by the
  difference in encoder latency, which is not corrected.
- An `hls` input without `stable` on an aligned stream with `min_s` below 10 gets a warning, because HLS arrives in
  bursts and the buffer can run dry between segments.
- `align` on an on-demand stream is allowed, with a warning: its first byte comes one delay after the start.

## Switching inputs without a jump

The inputs of one stream often carry the same channel over different paths (a DVB receiver and a CDN pull of the same
encode), each at its own delay. On an aligned stream a switch between two such inputs neither repeats nor skips
content, as long as both carry the same timeline (the same keyframes with the same PTS, or for radio and scrambled
channels the same transport with the same PCR) and the input on air still delivers:

- **The content is joined at a keyframe.** The input on air stops right before a keyframe and the new input starts at
  exactly that keyframe: what the new input delivers before it (the overlap) is dropped. The audio is trimmed with it:
  the new input's audio starts with the first frame after the last one of the old input, whatever the timestamps
  setting (`continuous` or `passthrough`), so no audio frame repeats or goes missing either. The timestamp stage keeps
  its offsets at such a join, since the timeline does not change; its own audio trim then has nothing left to do.
- **Radio and scrambled channels** are joined at a packet of the PCR grid (see [Radio and scrambled
  channels](#radio-and-scrambled-channels)): the old input stops before that packet and the new one starts with it.
- **The new input lags** (or is level): the old input stops at its next keyframe and the cut waits until the new input
  delivers that keyframe. The playout buffer bridges the wait when it holds enough: with `cover_backups` (below) it
  does; without it the output pauses for the lag and the stream returns to the group schedule by itself.
- **The new input leads**: the old input plays on until it reaches a keyframe the new input has buffered, then the cut
  replays the new input from there at once and the buffer places it by its content. Nothing waits.
- The switch event and log line say `content joined at a keyframe` (or `at a PCR packet`; the log field `join`).

The usual cut (at the new input's next keyframe, see [failover.md](failover.md)) stays for inputs further apart than
`max_s`, for inputs that are not on one timeline, for a join that does not come about within `max_s`, and for a
failover after the input on air **stopped**: then there is nothing left to join to, and the switch can skip up to the
rest of a GOP (or, at a pause, up to the time it took to notice the outage).

**`cover_backups`.** A switch to an input that lags can only be seamless when the buffer already holds at least that
lag. With `cover_backups: true` the playout buffer learns the lag of every input of the stream while that input is on
air (the low envelope of its arrival against its content, like the live edge) and raises its floor by how much later
than the input on air the latest of them delivers. A switch to that input then joins the content without a pause. The
cost is the delay and memory of that lag on top of the minimum, and only the server's own floor grows: the decider sees
the higher floor (`floor_ms`, with `cover_ms` the part for the backups) and plans the group with it, so all servers of
the set hold the extra delay. The first switch to an input whose lag is not known yet pauses once. A jump of the source
timeline forgets the lags; an input that is removed is forgotten too. The cover never exceeds `max_s`.

## Clocks

Alignment does not use the wall clock, so NTP is not needed for it (it stays needed for signatures, logs and the DVR
index). Every exchange between the decider and a member carries both servers' cluster clocks in microseconds. The
decider keeps, per member, the offset of the exchange with the smallest round trip of the last 32 (the NTP method),
accurate to half that round trip: well under a millisecond on a LAN, a few milliseconds between sites. Lags are
converted with that offset and plans are converted back with the same offset. Drift is estimated from the older and the
newer half of the last minutes, and a step of a clock is detected and refitted.

A member whose best round trip is above 100 ms is still aligned but shown with the bound of its clock error
(`clock_uncertain_ms`, a mark above 100 ms on the Alignment tab). The error against the plan is reported
(`error_ms`), not promised.

## What the cluster remembers

- **Plans are fenced by the controller's term.** A member answers only the controller it believes in, in that term.
  In a hot-standby pair by the roles: only the active peer (see [The hot-standby pair](#the-hot-standby-pair)).
- **A member that hears no decider keeps its plan.** Every server plays at the rate of the same source, so alignment
  holds for hours. After ten minutes without a plan for a stream, it holds the delay it has.
- **A new controller moves nothing.** It adopts the plan that most aligned members apply and rebuilds the targets from
  what the members report; the sticky target and the last lags survive.
- **Members persist the last plan and the lag table** in `<data_dir>/align/plans.json` (mode `0600`), written at most
  once a minute and on a clean shutdown. A killed process can lose up to a minute of changes; the server then takes
  the plan from the decider again.
- **Mixed versions.** The exchange is one new signed route, `POST /cluster/v1/align/exchange`. A node that answers 404
  is `unsupported`, left out of every set and retried after 30 seconds; upgrading it brings it in without a restart of
  the others. Nothing else in the cluster protocol changed. Samples of radio and scrambled channels came later in a
  field of their own; see [mixed cluster](#radio-and-scrambled-channels).
- **Enabling or disabling `align` restarts the stream** (inserting a buffer is a pause anyway). Changing its values
  (`min_s`, `max_s`, `with`, `key`, `retarget` and the advanced ones) applies live.

## The hot-standby pair

A [hot-standby pair](cluster.md#the-hot-standby-pair) (`cluster.standby`) has no controller. There the **active**
node is the decider: it exchanges with its peer while the pair hears it, and the passive node takes plans only from its
peer while that peer says it is active and the node is not active itself (the roles are the fence; an exchange that was
under way during a switch is refused with `409 not_decider`). A pair never asks a controller and a cluster member never
takes plans from a standby peer, so one stream never has two deciders.

Align a channel on both nodes the same way as in a cluster (`align` on the stream, both nodes in the set). When the two
nodes receive the channel at different moments (two receivers, two CDN paths), both send it at the moment of the later
one plus its `min_s`.

**A switch moves nothing.** At a switch (by hand, a failure or a preemption) the new active node starts its decider from
the plans it received as the passive node and adopts the plan the members apply, its own streams first (their clock is
its own, so the takeover needs no wait for the clocks): the target and the generation stay, nobody pauses or skips.
Until it has taken over it sends nothing, and both nodes keep what they apply. The output of the new active node then
continues at the content position of the old one: in the integration test within 2.5 ms of it, against the 3 s the
two nodes received the channel apart; see [What viewers see at a switch](cluster.md#what-viewers-see-at-a-switch). Retarget requests go to the active node
(forwarded by the passive one).

**Mixed versions.** A peer of an older version does not know the exchange route: an active node of the new version
counts it `unsupported` and asks again every 30 seconds; a passive node of the new version under an older active one
hears no decider and plays with its floor (`no_plan`). Nothing breaks; the channel is aligned once both nodes run a
version with the route.

## Settings

`streams[].align` (its presence turns alignment on) and `settings.align` (defaults for every aligned stream, without
`with` and `key`; shareable through the cluster's shared configuration as `settings.align`):

| Key | Default | Meaning |
| --- | --- | --- |
| `with` | empty | Nodes and groups to align with. Empty: every server that runs the channel with `align`. This server's own id is ignored. |
| `key` | the stream id | Channels with the same key are the same channel. |
| `min_s` | 2 (1 to 60) | The delay of the server that receives the channel last. |
| `max_s` | 30 (`min_s` + 1 to 120) | The most any server holds the channel to wait for the others. |
| `retarget` | `auto` | `auto`: the target may rise for a server that stays behind. `manual`: only on request. |
| `max_bitrate_mbps` | 20 (1 to 200) | Memory bound of the buffer. |
| `tolerance_ms` | 100 (50 to 2000) | Within this of the plan a server counts as aligned. |
| `slew_ppm` | 200 (0 to 20000) | Limit of the correction that holds a server on the plan. |
| `raise_after_s` | 60 (10 to 3600) | How long a server must be behind before the target rises. |
| `memory_mb` | 1024 (64 to 65536) | Memory all alignment buffers of this server may hold together (`settings.align` only). Beyond it a stream plays with its minimum: `no_memory`. |
| `cover_backups` | `false` | The buffer allows for the lag of the stream's backup inputs, so a switch to a lagging input joins the content without a pause. See [Switching inputs without a jump](#switching-inputs-without-a-jump). |

Validation errors: ranges, `with` naming something that is no node or group (or a link upstream), `align` on a
rendition stream, `max_s` not above `min_s`, a stable delay at or above `max_s`. Warnings: `with` that names no other
server, no `cluster` section, on-demand, a bursty `hls` input, passthrough timestamps and the memory estimate.

## In the dashboard

- **The stream page**, tab Cluster: the section **Align across servers**: one switch, **Align with** (all servers that
  run this channel, or a pick of servers and groups), **Shortest delay** and **Longest delay** with the plain
  explanation of who gets which, the rest under More options, and under it the live line (state, delay, distance to the
  target, the reason in words) and the table of the servers of the set. **Tighten** asks first and names the skip.
- **The streams list**: the bulk recipe **Align across servers** turns alignment on, changes the values or turns it
  off for a selection.
- **Settings, Link & cluster**: the group **Alignment defaults** (under More options).
- **Nodes, Alignment**: every aligned channel of the cluster in one table (aligned count such as "3 of 3", target,
  spread, worst error), a row opens the servers of the channel, a filter for the channels that are not aligned, bulk
  **Tighten** for a selection and the clock bound of every server. A note names servers that run an older version
  and do not know alignment yet.

![The Alignment tab under Nodes](images/dashboard/cluster-alignment.png)

See [dashboard.md](dashboard.md#alignment) for the screens.

## API, metrics and events

`GET /api/v1/streams/{id}/status` gains an `align` block, `GET /api/v1/streams/{id}/align` gives the whole set,
`GET /api/v1/cluster/align` every set the server knows, and `POST .../align/retarget` (`tighten` or `fit`) is for
operators and above, audited and forwarded to the decider. A WebSocket topic `align` carries the same as the Alignment
tab shows. The full description is in [api.md](api.md#cluster-alignment); the metric families
(`gammity_stream_align_*`, `gammity_cluster_align_clock_bound_seconds`) are in
[operations.md](operations.md#prometheus-metrics-get-metrics).

## The balancer

A viewer that is sent from one server to another by the cluster balancer ([cluster.md](cluster.md#the-balancer)) should
not see another moment of the channel. Every server publishes in its stream catalogue whether each aligned stream
holds its plan (`aligned` in the catalogue entry): `true` while the state is `aligned` or `converging`, `false` while
it is `behind` or `ahead`, absent for every other state and for streams without `align`.

For a request that names a stream, the balancer ranks the nodes whose stream is `behind` or `ahead` **after** the
others: when at least one node that can serve holds the plan, the viewer goes to one of those, and the redirect is
counted with the reason `unaligned`. A node that is not aligned is never excluded. If every node is unaligned, or
the aligned nodes are all full (over `max_load`) or draining, the unaligned nodes serve as usual, so alignment never
turns a viewer away. The load tiers come first: an aligned node over `max_load` ranks below an unaligned node with
room. Alignment narrows the candidates before the client's zone does and the zone narrowing then works among the
aligned nodes; an archive request keeps its reason `dvr_range`.

In the dashboard the Balancer tab shows, per node, how many of its aligned streams are `behind` or `ahead`
(`unaligned_streams` in `GET /api/v1/cluster/balancer`). The flag moves with the catalogue, so a change of state
reaches the balancer within a poll of the catalogue (the cluster heartbeat).

## Limits

Alignment needs channels that come from **the same encode**: the servers must cut at the same keyframes, as when one
encoder feeds several receivers, or one CDN several servers. A server recognises a member's timeline by a run of
keyframes with the same PTS and the same digest of their picture data, at one constant lag; or, for a hop that restamps
the stream, by the digests alone with one PTS difference ([the same encode with other
timestamps](#the-same-encode-with-other-timestamps)).

- **Radio and scrambled channels** are identified by their PCR (see [Radio and scrambled
  channels](#radio-and-scrambled-channels)), so the servers must receive the same transport stream with the same PCR;
  a server that restamps the PCR is `different_source`. Their steps move content in half-second units of the PCR grid
  instead of whole GOPs.
- **One program** per stream.
- **Same encode.** Another encoding of the same programme is `different_source` until a later stage matches it by an
  operator offset. A restamped stream aligns by its keyframe digests, except while its picture does not change.
- **Failover between inputs** of one stream joins the content only while the input on air still delivers (a manual
  switch, a return, a switch for low bit rate or a stalling source); after an input stopped the switch can skip up to
  the rest of a GOP. A switch to a lagging input pauses for its lag unless `cover_backups` holds it.
- **HLS and DASH segments** are not interchangeable between servers; only the moment of the content is aligned.
- **The link** does not use alignment yet: a viewer that is moved between servers lands at the same moment of the
  content, but a link pull does not choose its source by alignment state. The [balancer](#the-balancer) does.
- The memory budget is first come first served: when it is spent, the streams that were refused play with their minimum until memory is free; nothing chooses which channels matter most.

## Measured

Figures from the end-to-end test `three_servers_send_the_same_keyframes_within_100_ms_for_the_whole_window`
(`tests/e2e/tests/align.rs`). Only what the test measured is listed here.

**Setup.** One live encode (ffmpeg, 640x360, 25 fps, H.264 with a keyframe every 2 s, AAC, MPEG-TS over UDP) goes
through three relays that delay it by 0, 5 and 11 s (plus 0 to 15 ms of jitter, no reordering) to three gammity
processes on one machine. Each has the stream `news` with `align` (`min_s` 2, `max_s` 30) and sends UDP to its own
port. TSDuck (`tsp`, kernel receive timestamps) captures the three outputs. Keyframes are matched by a digest of the
picture data, so the same keyframe is compared on all three servers; the spread is the latest minus the earliest
arrival of that keyframe. Keyframes sent before all three were `aligned` are not counted. Environment: Linux aarch64
VM shared with other jobs, debug build, TSDuck 3.45, ffmpeg 8.0.1.

| Run | `tolerance_ms` | Window | Keyframes compared | Spread while all aligned (max / p95 / p50) |
|---|---|---|---|---|
| A | 50 | 600 s | 288 | 12.0 ms / 7.8 ms / 3.6 ms |
| B | 250 | 240 s | 108 | 97.9 ms / 95.6 ms / 5.9 ms |
| C | 100 | 4 x 100 s | 145 | 12.2 ms / 8.5 ms / 4.3 ms |

- Run C is four runs of 100 s each at the default `tolerance_ms` 100 (two with the restart of the middle server,
  two with the slowest; two before and two with the start hold), pooled: the spread at 100 is the same as at 50. Two
  attempts at a single 600 s run at 100 failed while the VM was loaded by other jobs (load 4 to 14 on 14 cores): the
  input of one server fell up to 1.4 s behind, an output carried a damaged keyframe, and in one run the controller
  moved and the new decider's plan left all three `behind`. These are not counted.
- All three servers were `aligned` 22 s after the start; the target stayed at 13.17 s (13171 to 13176 ms in run A).
- No keyframe on any output was foreign to the source, and the servers that were not restarted never left `aligned`.
- **Tolerance.** In run B the third server settled about 38 ms early on average and sometimes 95 ms: it was within
  the 250 ms tolerance, so it was not stepped and the servo (at most 0.2 ms per second) moves slowly. The spread of a
  group stays below its `tolerance_ms`, which is why the default is 100 (it was 250 when run B was made); a group that
  needs a tighter spread sets it lower; the test uses 50.
- **Restart.** The slowest server was stopped (SIGKILL) at 40% of the window and started 8 s later; both runs
  show `aligned` again 5.5 s after it was running. The other two servers did not move. While it started, the restarted server
  sent 2 keyframes about 175 ms away from the others (177.7 ms in run A, 176.5 ms in run B). Every keyframe after that
  was within the steady-state spread. Runs A and B were made before the start hold (below).
- Not measured: a restart of the fastest server or of the controller, runs on release builds or on separate machines
  (the relays and the three servers share one VM clock), and real satellite or CDN input.

### A restart, keyframe by keyframe

The same test with a 100 s window and `tolerance_ms` 100 lists the first keyframes the restarted server sent, with
the state its buffer was in when it placed each one (from its debug log) and the offset to the other two servers (its
arrival minus theirs, from the captures). Times are seconds after the server was started again.

Before the start hold, both keyframes sent before the plan came were placed in `no_plan`, played with the minimum:

| Restarted server | Plan came at | Keyframe out at | State | Offset |
|---|---|---|---|---|
| slowest (lag 11 s, holds 2.17 s) | 3.2 to 5.2 s | 3.2 s, 5.2 s | `no_plan` | -171 ms, -167 ms |
| | | 7.4 s and after | `aligned` | -6 to +5 ms |
| middle (lag 5 s, holds 8.18 s) | 2.7 to 4.7 s | 2.7 s, 4.7 s | `no_plan` | -6188 ms, -6181 ms |
| | | 12.9 s and after | `aligned` | -8 to +8 ms |

So the ~175 ms were not a convergence: they are the difference between the minimum (2 s) and what the plan asks of
the slowest server (2.17 s; the group target sits a little above `lag + min_s` of the slowest server). A server that
is not the slowest was seconds early, then paused for the difference when the plan came (6.2 s for the middle one).

With the start hold (the server sends nothing until the plan comes, at most 8 s after its first content):

| Restarted server | Plan came at | First keyframe out at | Offset of the first keyframes |
|---|---|---|---|
| slowest | 3.17 s | 4.44 s | -2.5 ms, -0.4 ms, -2.7 ms |
| middle | 3.44 s | 9.90 s | -5.3 ms, -3.1 ms, -4.8 ms |

The slowest server starts 1.2 s later than without the hold (its first GOP was overdue on the plan by the time the
plan came, and was skipped); the middle server starts 7.2 s later than with its minimum, but without the 6.2 s pause
that followed. Both were `aligned` again 4.0 to 4.6 s after the start.

