# Inputs

Every stream has one or more inputs; the failover controller puts the best healthy one on air
([failover.md](failover.md)). The settings of every input type are in the JSON schema
(`schema/gammity.schema.json`) and in the dashboard. Some input types have their own page:
[rtsp.md](rtsp.md), [rtmp.md](rtmp.md), [dvb.md](dvb.md), [link.md](link.md) (the `gammity`
input). This page covers what applies to several network inputs.

## Unstable internet sources

Streams pulled from the internet (HLS from a CDN, MPEG-TS over HTTP, SRT or UDP over a long path)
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

### Stable mode

`stable` on an `hls`, `http`, `srt` or `udp` input:

| Setting | Default | Meaning |
|---|---|---|
| `delay_s` | 15 (10 to 60) | How far the output runs behind the source: the buffer that absorbs stalls. |
| `max_delay_s` | 2 × `delay_s` | When the buffer holds more than this after an outage, it skips forward to `delay_s` at a keyframe. |
| `hold_s` | 5 (1 to 60) | How long the output holds (no packets) when the buffer runs dry, before the input counts as failed and the normal failover takes over. |
| `max_bitrate_mbps` | 20 (1 to 200) | Bit-rate cap that bounds the memory of the buffer. |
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
  default `processing.psi.mode: regenerate`.

**Memory.** The buffer holds at most `max_delay_s × max_bitrate_mbps` (with the defaults 30 s × 20
Mbit/s = 75 MB per stable input); beyond that the oldest GOPs are dropped as described above. On top
of that come one GOP being collected per source and, with redundant sources, the GOPs waiting for
the comparison (at most `max_delay_s` of them per source).

### Robust fetching

These apply to every HLS input, and to HTTP inputs where they make sense, with or without stable
mode:

- **Mirrors** (`mirrors: [url, ...]` on `hls` and `http`): the same content on other hosts (other
  CDN edges). Every request goes to the best mirror that is up: a success raises its score, a
  failure halves it, two failures in a row put it down for a while (2 s, doubling up to 60 s). A
  failing request moves to the next mirror at once, **per segment**, not per input. A segment or
  variant URL from a playlist is moved to another mirror by its place under the mirror's URL (same
  directory structure, other host). Event `mirror_down` when a mirror goes down.
- **Retries**: a segment that fails is retried with backoff (200 ms, doubling up to 2 s) on the next
  healthy mirror while it is still useful: within its own duration (1 to 4 s), or in stable mode
  within 60 % of the delay. Then it is skipped (a discontinuity downstream, or a gap the merge of
  redundant sources may fill).
- **Every address of a host**: all A and AAAA records are used and their order rotates per lookup;
  a connect that fails tries the next address.
- **Keep-alive**: connections are reused between requests (pool idle time 90 s, TCP keep-alive).
- **Stuck playlist**: when the media sequence does not advance for 1.5 target durations, the
  playlist is fetched again with `Cache-Control: no-cache`; when it is still stuck at the next check,
  the mirror counts as failed and the next one is used.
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
