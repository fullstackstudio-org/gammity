# Inputs

Every stream has inputs; the failover controller puts the best healthy one on air
([failover.md](failover.md)). The settings of every input type are in the JSON schema
(`schema/gammity.schema.json`) and in the dashboard. Some input types have their own page:
[rtsp.md](rtsp.md), [rtmp.md](rtmp.md), [rist.md](rist.md), [dvb.md](dvb.md), [capture.md](capture.md) (webcams, capture cards and
sound cards), [pcap.md](pcap.md) (replay a pcap or pcapng recording), [link.md](link.md) (the `gammity` input), [media-library.md](media-library.md) (the pictures and
videos of `image` and looping `file` inputs used as a fallback). This page covers what applies to several network inputs.

## A stream without inputs

A stream may have no inputs at all (`"inputs": []`, or the key left out): "Skip — add a source later" on the
Source step of the New stream page creates one. Such a stream plays its fallback
([failover.md](failover.md#a-stream-without-inputs)); without a fallback it stays off air and its state is **No
input** (`no_input` in `GET /streams`), shown calmly, not as an error, with an "Add input" link to the Inputs tab.
Its outputs are bound all the time, so its play paths answer like those of any stream without a signal (HLS: no
playlist yet). The validation warns "has no input: it is off air unless a fallback applies" when no fallback applies.
Adding the first input later is an ordinary input change.

## Taking another stream as input (dashboard)

On the Inputs tab, **Add input** has a card **Another stream**. Its first tab, *On this server*, lists the other
streams of this server (search by name or id, with the state, codec and bit rate) and makes a `stream` input. The stream
itself is not offered, nor any stream that already takes it as input, directly or through other streams: that would
make a loop. The second tab, *In the cluster and other servers*, lists the streams of the other cluster nodes and
link upstreams and makes a `gammity` input (`from` and `stream`), as the card **External gammity** does for a server
outside the cluster. Inputs are numbered 1, 2, 3 ... by the dashboard (nobody types an id); a `stream` input shows the
name of the source stream in its row, as a link to that stream. The server checks the input again on save and its
message shows at the field. What the input does is in [Another stream as input](#another-stream-as-input).

## Another stream as input

A `stream` input reads the output of another stream of this server: what that stream's outputs get, after its
processing (PID mapping, service settings, descrambling, ...). It is read in process, without the network.

```json
{ "id": "news-backup", "inputs": [
    { "id": "main", "type": "udp", "address": "239.1.1.1", "port": 1234 },
    { "id": "news", "type": "stream", "stream": "news", "pnr": 1 }
] }
```

| Field | Meaning |
| --- | --- |
| `stream` | the id of the other stream (required) |
| `pnr` | the program to take when the other stream carries several |
| `priority`, `timeout_s`, `enabled` | as for every input |

- **Shared**: every stream that reads the same stream shares one reader (like two inputs with the same URL).
- **On demand**: an on-demand stream is started by the first stream that reads it, and stays up while a reader runs.
  A backup `stream` input that is not running does not keep it up.
- **Failure**: the input counts as failed by the normal `fail_on` rules (no data, no PAT/PMT) while the other stream
  delivers nothing: stopped, disabled, removed, or itself without a working input. Then the stream fails over to its
  next input like for any source.
- **Restarts**: a restart of the other stream (a config change, `POST /streams/{id}/restart`) keeps its bus, so the
  reader carries on; a stream that is removed and added again is found again within a quarter of a second. Changing
  `stream` of the input restarts only the reading stream.
- **Validation**: the other stream must exist (a disabled one is a warning: it never delivers), a stream cannot read
  itself, and streams cannot read each other in a loop (`a -> b -> a`, also through a fallback); the message is at
  the field that closes the loop.

A stream of this server is also a possible [fallback](failover.md#global-fallback) for one stream or all of them.


## Stable mode

Stable mode makes an unstable internet source usable for a channel that must not stutter. Streams pulled from the internet (HLS from a CDN, MPEG-TS over HTTP, SRT or UDP over a long path)
stall, lose segments, serve stale playlists and drop connections. Three things make such a source
usable for a channel that must not stutter:

1. **Stable mode** (`stable`): a delay buffer between the input and the stream.
2. **Robust fetching**: retries, mirrors and the other measures below, on every HLS and HTTP input.
3. **Redundant sources** (`stable.redundant`): two or more copies of the same programme fetched at
   the same time and merged GOP by GOP.

```json
{
  "id": "news",
  "inputs": [
    {
      "id": "cdn-a",
      "type": "hls",
      "url": "https://edge1.cdn-a.example/live/news/index.m3u8",
      "mirrors": ["https://edge2.cdn-a.example/live/news/index.m3u8"],
      "stable": { "delay_s": 15, "redundant": ["cdn-b"] }
    },
    {
      "id": "cdn-b",
      "type": "hls",
      "url": "https://cdn-b.example/hls/news/master.m3u8",
      "enabled": false
    }
  ]
}
```

On a stream that is [aligned across servers](alignment.md) the stable buffer keeps its place in front of the failover, and
its delay counts as the server's smallest delay: the alignment adds only what it still needs, so no second is held twice.
An unwritten `delay_s` then follows `align.min_s` (at least 10 s), see
[Stable mode and failover](alignment.md#stable-mode-and-failover).

### Stable mode settings

`stable` on an `hls`, `http`, `srt` or `udp` input:

| Setting | Default | Meaning |
|---|---|---|
| `delay_s` | 15 (10 to 60) | How far the output runs behind the source: the buffer that absorbs stalls. |
| `max_delay_s` | 2 × `delay_s` | When the buffer holds more than this after an outage, it skips forward to `delay_s` at a keyframe. |
| `hold_s` | 5 (1 to 60) | How long the output holds (no packets) when the buffer runs dry, before the input counts as failed and the normal failover takes over. |
| `max_bitrate_mbps` | 20 (1 to 200) | Bit-rate cap that bounds the memory of the buffer. |
| `refill` | `half` | After the buffer ran dry: play on once it holds half the delay (`half`, a short pause) or the whole delay again (`full`, a longer pause, full protection). |
| `redundant` | none | Other inputs of the stream (ids) with the same programme, merged with this one. |

How it works:

- The input is cut into GOPs (from one keyframe to the next) and every packet gets a time on the
  source's own clock (its PCR). The buffer plays the packets out `delay_s` behind live **at the rate
  of that clock**, not in the bursts in which they arrived: a downloaded segment or a reconnect that
  delivers a backlog comes out as a steady stream. Nothing is played until the buffer holds the
  delay, so a stable input starts `delay_s` later (its start grace in the failover grows by as much).
- A stall shorter than the delay is invisible downstream. When the buffer runs dry, the output
  holds (sends nothing) until it holds half the delay again; the media stays continuous, a stall
  shows as a pause, not as lost content. After `hold_s` without output the input is reported as
  failed (event `input_stalled`) and the failover may switch to a backup.
- Catch-up: the buffer never plays faster than the source clock, so decoders see no speed-up. An HLS
  source fetches the segments of an outage afterwards as fast as it can; the extra delay is kept
  until the buffer holds more than `max_delay_s`, and then whole GOPs are dropped at the front until
  it is back at `delay_s` (the cut is at a keyframe; the timeline is folded so timestamps stay
  continuous). A live source that cannot deliver the past (HTTP-TS, UDP, SRT) refills only by
  holding: after an outage the buffer runs at a lower fill until it next runs dry.
- Continuity downstream: continuity counters continue across source switches, skipped GOPs,
  reconnects and HLS discontinuities; a jump of the source clock is folded so PCR, PTS and DTS
  continue without a step and the PCR never goes backwards. PSI versions stay stable with the
  default `processing.psi.mode` (`auto`, which rebuilds the tables for a stable input).

**Memory.** A stable input holds at most `max_delay_s × max_bitrate_mbps` in total (with the
defaults 30 s × 20 Mbit/s = 75 MB): the delay buffer, the GOP being collected per source and, with
redundant sources, the GOPs waiting for the comparison all count. The merge queue has a budget of a
quarter of it (the oldest GOPs of unaligned sources go first) and a GOP is cut at a quarter of it at
the latest; when the total is over the limit, the buffer drops its oldest GOPs as described above.
Only the GOP being played comes on top. When the source's bit rate is above `max_bitrate_mbps`, the
delay does not fit: the buffer starts playing once it is full, logs a warning and the stream page
says "bit-rate cap limits the delay" (API `inputs[].stable.capped`). Raise the cap or lower the delay.

**Awkward sources.** A source whose PMT names a PCR PID that carries no PCR is paced on the PID that
does (after about a second); a source without any PCR is timed by its estimated bit rate (API
`inputs[].stable.untimed_packets` counts those packets) so nothing piles up waiting for a clock. A
changed PMT (other PIDs after an encoder restart) is followed.

### Robust fetching

These apply to every HLS input, and to HTTP inputs where they make sense, with or without stable
mode:

- **Mirrors** (`mirrors: [url, ...]` on `hls` and `http`): the same content on other hosts (other
  CDN edges). Every request goes to the best mirror that is up: a success raises its score, a
  failure halves it, two failures in a row put it down for a while (2 s, doubling up to 60 s). A
  failing request moves to the next mirror at once, **per segment**, not per input. Another mirror
  is asked for a segment through its own playlists (its own master and media playlist, after its own
  redirects, with the query of its own URL), so a token of one host never goes to another; a
  refusal (401, 403, 410) by such a mirror only counts against that mirror. Custom `headers` and
  the `user_agent` do go to every mirror (and to every host a playlist names). Event `mirror_down`
  when a mirror goes down (also for the mirrors of redundant partners).
- **Retries**: a segment that fails is retried with backoff (200 ms, doubling up to 2 s) on the next
  healthy mirror while it is still useful. Every attempt may take the full `segment_timeout_s`, so a
  slow but working link is never cut short; a new attempt only starts within the retry budget: the
  segment's duration or `segment_timeout_s`, whichever is longer, or in stable mode 60 % of the
  delay. Then the segment is skipped (a discontinuity downstream, or a gap the merge of redundant
  sources may fill).
- **Every address of a host**: all A and AAAA records are used and their order rotates per lookup;
  a connect that fails tries the next address.
- **Keep-alive**: connections are reused between requests (pool idle time 90 s, TCP keep-alive).
- **Stuck playlist**: when the media sequence does not advance for 1.5 target durations, the
  playlist is fetched again with `Cache-Control: no-cache` (with `cache_buster: true` on `hls` also
  with a `_gammity=<n>` query parameter, but never on a URL that already has a query: it may be
  signed); when it is still stuck at the next check, the mirror counts as failed and the next one is
  used.
- **Expiring URLs**: a 401, 403 or 410 on a segment or a media playlist reloads the master playlist
  (fresh tokens) at once and continues at the same media sequence; when the fresh URL is refused
  as well, the input backs off like after any failure.
- **Adaptive variant** (`abr: true` on `hls`, off by default): when segments download at less than
  1.2 times real time for three segments in a row, the next lower variant of the master playlist is
  played; after a minute at twice real time it moves back up, never above the configured `variant`.
- `#EXT-X-DISCONTINUITY` is passed on (and smoothed in stable mode).
- **HTTP-TS**: in stable mode a lost connection is retried after 100 ms, backing off to at most 5 s
  (without stable mode `reconnect_delay_s`, up to 30 s); with mirrors every reconnect goes to the
  best one. The reconnect is spliced: counters and timestamps continue.

### Redundant sources (hot standby merge)

`stable.redundant` lists other inputs of the same stream that carry the same programme: another CDN,
another edge, or another variant of the same encoder output. They are fetched **at the same time**
and cut into GOPs. GOPs of different sources with the same key (the PTS of the keyframe) carry the
same pictures; the output takes each GOP from whichever source delivers it complete and clean first
(SMPTE 2022-7 applied to internet sources). A lost segment, a stall or a dead connection on one
source is therefore invisible as long as another source has that GOP.

- A GOP missing everywhere is waited for up to half the delay (less when the buffer gets low, not
  at all once every source is past it); then the output continues with the next GOP (a gap).
- A source whose timestamps never line up with the others (another encoder) is used as a **hot
  standby** only: the output switches to it when the others deliver nothing, and stays there while
  it works. The log says so once, and the stream page shows the source as `unaligned`.
- The partners are built from their own input settings. A partner may stay a normal input of the
  stream as well (a failover target of its own; it is then fetched twice while it is on air on its
  own), or be `enabled: false` to serve the merge only.
- With redundant sources a GOP is only played once it is complete, so the latency is `delay_s` plus
  about one GOP.

### Statistics and events

- **Stream page, Inputs tab**: one line under a stable or fetching input, for example
  `buffer 14.8 s · 2 retries/min · mirror b`; the details (underruns, skips, sources and their
  alignment, mirror scores) are in its tooltip. The API has them in `inputs[].stable` and
  `inputs[].fetch` of the stream detail.
- **Prometheus** ([operations.md](operations.md)): `gammity_input_stable_buffer_seconds`,
  `gammity_input_stable_delay_seconds`, `gammity_input_stable_buffer_bytes`,
  `gammity_input_stable_underruns_total`, `gammity_input_stable_stall_seconds_total`,
  `gammity_input_stable_skips_total`, `gammity_input_stable_gaps_total`,
  `gammity_input_stable_source_units_total{source}`, `gammity_input_fetch_segments_total`,
  `gammity_input_fetch_segment_failures_total`, `gammity_input_fetch_retries_total`,
  `gammity_input_fetch_refetches_total`, `gammity_input_mirror_up{host}`,
  `gammity_input_mirror_score{host}`.
- **Events** ([alerts.md](alerts.md)): `input_stalled`, `mirror_down`, `buffer_underrun`.

Real stream addresses belong in a local `*.local.json`, never in the repository.

## Addresses from your own service: `resolve`

An `http`, `hls` or `rtsp` input, an `rtmp` input in caller mode and an `srt` input in caller mode that is not bonded
can ask a [hook](hooks.md) for its address and credentials every time it connects, for example a CDN URL with a token
that expires or an SRT passphrase kept in a vault:

```json
{ "type": "hls", "id": "main", "url": "https://origin.example.net/live/news/index.m3u8",
  "resolve": { "hook": "provider", "params": { "channel": "news-hd" } } }
```

The hook supplies the address and the credentials, never the tuning; an HLS input refreshes the address before it expires and
an input that is refused asks again at once. A slow or dead hook falls back to an earlier answer, then to a failed attempt (the
normal backoff and failover) or to the configured address, as `on_error` says. See
[hooks-input-resolve.md](hooks-input-resolve.md).

## Address guard: `guard`

The inputs that channel provisioning writes carry a `guard`: every address they connect to (DNS answers, redirects, HLS
playlists and segments, `rtsp`, `rtmp` and unbonded `srt` caller addresses) is checked when they connect, and loopback,
link-local, unspecified and multicast addresses are refused unless the host is in the guard's `allowed_hosts`. See
[hooks-source-discover.md](hooks-source-discover.md#the-address-guard). You can set it on an input of your own too.

## SRT listener addresses

An `srt` input in `listener` mode with `"interface": "eth0"` (a name, no `host`) listens on **all IPv4 addresses
of the interface**, on the same port (still one sender at a time over all of them), as Astra's `srt://eth0@:9101`
does. The addresses are resolved when the input (re)starts; the input's status shows them ("Listening on", `listening` in
`GET /api/v1/streams/{id}`) and the "SRT listening on" log line lists them. IPv6 addresses are bound only on request (see below). To listen on a single address, set `host` to that address or put the IP address in `interface`. In `caller` mode the
connection leaves from the first IPv4 address of the interface.

### IPv6

By default an interface name binds its IPv4 addresses only, so a listener that works today does not change. Two
settings (under More options) add IPv6:

| Setting | Default | Meaning |
|---|---|---|
| `ip_version` | `v4` | `v4`: the IPv4 addresses of the interface. `v6`: its global IPv6 addresses (a `2001:db8::` address, or a ULA). `both`: all of them, on the same port. With `both`, an interface without IPv6 just binds its IPv4 addresses; with `v6` it is an error. |
| `link_local` | `false` | Also bind the link-local address (`fe80::`) of the interface, with the interface as its scope. Needs `ip_version` `v6` or `both`. A caller must then connect to the scoped address (`fe80::1%eth0`). |

The status and the "listening" log line show the bound addresses, IPv6 ones in brackets (`[2001:db8::10]:9101`,
`[fe80::1%2]:9101`; after the `%` is the interface index). Both settings only apply to an interface **name**: a `host`
or an IP address in `interface` pins that one address, IPv4 or IPv6 (`"host": "::1"`). They are ignored in `caller`
mode. On a bonded listener every path with an interface name follows the `ip_version` and `link_local` of the input
or output.

## SRT bonding

An `srt` input can run over two or more network paths at once (`bonding`: `broadcast` sends every packet over every
path, `backup` keeps standby paths for when the main path fails), as caller or listener; the sender must support SRT
bonding too. See [srt-bonding.md](srt-bonding.md).
