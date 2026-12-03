# HLS output

An `hls` output cuts the stream into segments in memory and serves a live playlist from the play listeners:

```json
{ "type": "hls", "id": "hls", "segment_s": 4, "window": 5 }
```

| Path below the base (`/hls/{id}` by default, `path` to change it) | What |
|---|---|
| `index.m3u8` | the media playlist (TS), or the multivariant playlist (fMP4, or TS with subtitle renditions) |
| `{sequence}.ts` | a TS segment |
| `media.m3u8` | the TS media playlist when `index.m3u8` is multivariant |
| `{track}.m3u8`, `{track}/init.mp4`, `{track}/{sequence}.m4s` | media playlists, init and media segments of `container: "fmp4"` |
| `sub0.m3u8`, `sub0/{sequence}.vtt`, `sub0.srt` | subtitles, see [subtitles.md](subtitles.md) |
| `key/{period}.key` | the AES-128 key of a period, with `encryption` (below) |
| `drm/{key id}.key`, `clearkey` | the ClearKey test endpoint of an output with `drm`, see [drm.md](drm.md) |
| `{track}/init-{p}.mp4` | the init segment of key period `p` of an output with `drm` and rotating keys, see [drm.md](drm.md) |
| `{sequence}.{part}.ts` | a part of a TS segment, with `low_latency` (below) |
| `{track}/{sequence}.{part}.m4s` | a part (one CMAF chunk) of an fMP4 media segment, with `low_latency` (below) |

Every request goes through the stream access policy (protocol `hls`, see [api.md](api.md#stream-access-authplay));
the query string of the playlist (a `token`) is appended to every URI in it. Clients get one session per token,
or per address and user agent, which ends three segment durations after the last request.

More about HLS elsewhere:

- On-demand outputs (`on_demand`, `idle_s`): [operations.md](operations.md#on-demand-hls-and-dash-outputs).
- Pushing the files to an origin, a CDN ingest or an S3-compatible store (`push`): [push.md](push.md).
- HTTPS on the play listener: [operations.md](operations.md#https-on-a-listener).
- DRM (common encryption `cenc`/`cbcs` with key providers, `drm`): [drm.md](drm.md).
- SCTE-35 ad markers (`ad_markers`, `split_at_cues`): [scte35.md](scte35.md).
- Subtitle renditions: [subtitles.md](subtitles.md).
- The M3U playlist of all channels: [operations.md](operations.md#m3u-playlists).
- The embeddable player page and `?tracks=` / `?alang=` (only some of the streams in the segments of an output with TS
  segments): [track-selection.md](track-selection.md).
- Testing in a browser (hls.js): [testing.md](testing.md#hls-in-hlsjs).
- ABR ladders (`variants`): [below](#abr-ladders-variants) and
  [transcoding.md](transcoding.md#adaptive-bitrate).

## AES-128 encryption

```json
{ "type": "hls", "id": "hls", "encryption": { "method": "aes-128", "rotate_s": 3600 } }
```

- **What is encrypted.** Every TS segment, or with `container: "fmp4"` every media segment (`.m4s`), is
  encrypted whole with AES-128-CBC and PKCS#7 padding (`#EXT-X-KEY:METHOD=AES-128`, RFC 8216). fMP4 init
  segments and WebVTT subtitle segments stay clear. The IV is the media sequence number, so the playlists carry no
  `IV` attribute (with one exception: should an fMP4 media playlist list a segment whose number differs from the
  one the playlist implies, its key tag names the IV explicitly).
- **Once, when the segment is made.** The output task encrypts a segment as it enters the window and keeps only the
  ciphertext. Memory use and the work per request are the same as without encryption; the clear data is released
  right away.
- **Keys rotate by time.** The key period of a segment is `floor(segment start in Unix seconds / rotate_s)`
  (default 3600: a new key every hour; `0` keeps one key). The playlist has an `#EXT-X-KEY` tag before its first
  segment and before every segment whose period differs from the previous one. In an fMP4 media playlist a later
  `#EXT-X-MAP` is preceded by `#EXT-X-KEY:METHOD=NONE` (the init segment is clear) and followed by the key tag again.
- **Keys are derived, not stored.** One 32-byte secret per installation, `<data_dir>/keys/hls.key` (created with
  mode 0600 the first time an encrypted output starts; the directory is 0700), and
  `key = HMAC-SHA256(secret, "gammity-hls-key\0" stream "\0" output "\0" period)[0..16]` with the period as a
  64-bit big-endian number. Restarts, reloads and a second server with the same secret give the same keys. Back the
  file up with the config; deleting it changes every key (players then fetch the new ones with the next playlist).
  A file that is not exactly 32 bytes long is an error: the output does not start rather than rotate every key by
  accident. A secret file that the group or others may read (or a key directory they may enter) is logged as a
  warning at start; gammity does not change the modes. The secret is written to a temporary file with a random name
  and linked into place, so a crash while creating it leaves no short secret and does not block the next start.
- **Key material in memory.** The secret and the derived keys are overwritten with zeros when gammity drops them.
  This is best effort: copies the compiler, the allocator, the TLS stack or the operating system make (moved values,
  socket buffers, swap, core dumps) are not covered. Protect the host, disable core dumps and use encrypted swap if
  that matters.
- **The key endpoint is a play resource.** The playlists name `key/{period}.key` with the client's query string
  (its token) appended. `{base}/key/{period}.key` runs the same access check as a segment request (a refused
  client gets the same status, `401`, `403`, `404` or `429`, for the key as for a segment), then answers the
  16 bytes with `Content-Type: application/octet-stream` and `Cache-Control: no-store`, but only for the periods of
  the segments the output keeps (the playlist window plus its margin of two); any other period is a `404`. A key
  request counts towards the client's session (and its bytes) and never opens a session of its own: a key request
  from a client without a session (a CDN or caching proxy that fetches keys separately from the segments, or a
  client whose session expired) is answered after the access check but not counted anywhere. A session closed by an
  administrator gets `403` for the key too.
- **Status.** The output in `GET /api/v1/streams/{id}/status` has
  `"encryption": { "method": "aes-128", "rotate_s": 3600, "key_period": 490083 }` (the period new segments use now);
  the dashboard shows it next to the output's state. No key material appears in the API, the logs, `Debug`
  output or the metrics.
- **HTTPS.** Serve the play listener over HTTPS (or behind a TLS-terminating proxy): over plain HTTP the key
  travels in clear text next to the segments it opens. The config validation warns when no listener with the
  `play` role has `tls`.
- With `on_demand` the keys follow the segments: after an idle stop no period is in use (keys are `404`), and the
  restarted segmenter uses the period of the current time again.
- `low_latency` (partial segments, below) does not combine with `encryption` on the same output; the
  validation refuses the pair.

### Keys from an external key server

With `encryption.keyserver` the keys do not come from the installation secret: gammity fetches the 16 key bytes of
every key period from your key server and the playlists send players there for the key.

```json
"encryption": { "method": "aes-128", "rotate_s": 3600, "keyserver": {
  "url": "https://kms.example.com/aes/{stream}/{period}",
  "publish": "https://keys.example.com/{stream}/{period}.key",
  "token": "${env:KMS_TOKEN}"
} }
```

| Field | Meaning | Default |
| --- | --- | --- |
| `url` | Where gammity `GET`s a key, `https://` only. The answer is exactly the 16 key bytes. | (required) |
| `publish` | The key URI written into `EXT-X-KEY` (absolute `http(s)://`). Players fetch the key there, with the key server's own authorisation; the client's query string (gammity's token) is not added. | (required) |
| `token` | `Authorization: Bearer` on gammity's key requests. Secret. | none |
| `headers` | Extra request headers; values are secrets. | none |
| `tls` | `ca`, `cert`, `key` (PEM files): a private CA, mutual TLS. | system trust store |
| `timeout_s`, `retries`, `max_stale_s` | As for DRM key providers ([drm.md](drm.md#how-keys-are-fetched)). | 10, 2, 600 |

`{stream}`, `{output}` and `{period}` are replaced in `url` and `publish`; the key period is the segment's start in UTC
seconds divided by `rotate_s` (0 without rotation), the same number gammity's own keys use. With `rotate_s` both must
contain `{period}`. Keys are fetched ahead of the period that needs them and kept in memory only. When the key server
fails, a new period goes on with the last key for at most `max_stale_s`; past that, or before its first answer, **no
segment is published** (the window is emptied, the output is `failed` with the reason) until it answers again: never a
clear segment and never a key that the key server did not give. gammity's own key route answers `404` for these
outputs and an HTTP push does not upload keys. The DVR archive (`streams[].dvr.encryption`) keeps gammity's own keys; a `keyserver` there is refused.

## Low-latency HLS

```json
{ "type": "hls", "id": "hls", "segment_s": 2, "low_latency": { "part_ms": 500 } }
```

With `low_latency` every segment is also offered in parts (LL-HLS, the partial segments of RFC 8216bis), so a
player can stay a few parts instead of a few segments behind the live edge. Present enables it; `part_ms`
(default 500) is the part target, 200 to 2000 and at most half of `segment_s`. Both containers have parts (TS
below; fMP4 in [Low latency with fMP4 segments](#low-latency-with-fmp4-segments)), not together with
`encryption`.

- **Where parts end.** A part ends at the first video frame start (a PES start on the video PID) at or after
  `part_ms`, and always with its segment; radio streams end parts at audio frame starts. A part that starts with a
  keyframe is `INDEPENDENT=YES` (radio: every part). Parts never move the segment boundaries: the segments, their
  files and the playlist of an output without `low_latency` are exactly what they were.
- **No copies.** A part is a list of slices of the same buffers the segment holds; the parts of a segment,
  concatenated, are the segment byte for byte (part 0 starts with the PAT/PMT header). The output keeps the
  parts of the segment in progress and of the newest three complete segments; that adds only bookkeeping to the
  memory use.
- **The playlist.** `index.m3u8` (or `media.m3u8` when there are subtitle renditions) becomes a version 9 playlist:

  ```text
  #EXTM3U
  #EXT-X-VERSION:9
  #EXT-X-TARGETDURATION:2
  #EXT-X-SERVER-CONTROL:CAN-BLOCK-RELOAD=YES,CAN-SKIP-UNTIL=12.000,PART-HOLD-BACK=1.560
  #EXT-X-PART-INF:PART-TARGET=0.520
  #EXT-X-MEDIA-SEQUENCE:1764300000
  #EXT-X-DISCONTINUITY-SEQUENCE:0
  #EXT-X-PROGRAM-DATE-TIME:2025-11-28T03:20:00.000Z
  #EXTINF:2.000,
  1764300000.ts
  #EXT-X-PART:DURATION=0.520,URI="1764300001.0.ts",INDEPENDENT=YES
  #EXT-X-PART:DURATION=0.520,URI="1764300001.1.ts"
  #EXT-X-PART:DURATION=0.520,URI="1764300001.2.ts"
  #EXT-X-PART:DURATION=0.440,URI="1764300001.3.ts"
  #EXTINF:2.000,
  1764300001.ts
  #EXT-X-PART:DURATION=0.520,URI="1764300002.0.ts",INDEPENDENT=YES
  #EXT-X-PRELOAD-HINT:TYPE=PART,URI="1764300002.1.ts"
  ```

  The parts of the newest three segments are listed before their `#EXTINF`, the parts of the segment in progress
  after the last segment, followed by `EXT-X-PRELOAD-HINT` for the next part. Because a part ends at the first
  frame at or after `part_ms`, a part can be up to a frame longer than the target: `PART-TARGET` is the
  configured target or the longest listed part, whichever is longer (rounded up to the millisecond), and
  `PART-HOLD-BACK` is three times that. `EXT-X-PROGRAM-DATE-TIME` is written before the first segment, after
  every discontinuity and before every segment whose date does not follow on from the previous one (see
  *Program date-time* below). Every URI carries the client's query string (token), as usual.
- **Parts as resources.** `{base}/{sequence}.{part}.ts` serves a part with the same access check, session
  accounting and cache headers as a segment (`immutable`: a name never refers to other content). A part that does
  not exist, or no longer, is a `404`.
- **Blocking playlist reloads.** A request for the low-latency media playlist with `_HLS_msn=M` is held until
  segment `M` is complete; with `_HLS_part=N` as well, until part `N` of segment `M` exists (a part index past the
  last part of a segment that closed means the first part of the next segment). The answer is the playlist of
  that moment, so a player that always asks for the hinted part gets each new part the moment it is cut. A
  request that is already satisfied is answered at once. The wait follows the output's own counter of new parts
  and segments (no polling) and lasts at most three segment durations; then the answer is
  `503 Service Unavailable`. When the output stops, waiting requests get a `404`. Directives that are not
  decimal numbers, `_HLS_part` without `_HLS_msn` and an `_HLS_msn` more than two segments ahead of the newest
  complete segment are a `400 Bad Request`. Other playlists (the multivariant `index.m3u8` of an output with
  subtitle renditions, the subtitle playlists) and the playlists of outputs without `low_latency` ignore
  `_HLS_msn`/`_HLS_part`. The `_HLS_` parameters are never copied into the URIs of the playlist (the token is).
  A blocking reload can also ask for a delta update (`_HLS_skip`, see *Playlist delta updates* below).
- **The hinted part.** A request for the part named in `EXT-X-PRELOAD-HINT` (the next part of the segment in
  progress) is held until that part is complete and then answered in full, with a `Content-Length`. If the
  segment closes without that part (rare: it can only happen when the playlist was read in the instant between
  the last part and the end of its segment), the answer is a `404`. Parts further ahead than the hint are a `404`
  at once.
- **Limits and sessions.** One client (its session key: the `token`, else address plus `User-Agent`) can have at
  most `window` requests waiting at once; more are refused with `429 Too Many Requests`. A client that closes the
  connection while waiting frees its place at once, and a waiting request holds no segment data. A waiting
  request counts as activity: the session does not expire while a request of the client waits, and the
  answered playlist or part is accounted as usual. Errors (`400`, `429`, `503`) are `no-store`; the blocked
  playlist is `no-cache` like every playlist, parts are `immutable` like segments.
- **Rendition reports.** `EXT-X-RENDITION-REPORT` describes the other media renditions of a multivariant
  playlist. An output with TS segments has a single media playlist (the subtitle renditions do not get rendition
  reports), so its playlists carry none; with fMP4 every track's playlist reports the other tracks (below).
- **Program date-time.** A segment is dated from the moment its first part (or the segment) arrived, minus its
  duration, and follows on exactly from the previous segment as long as that is at most a second earlier. The
  date never runs ahead of the arrival: when the source's clock runs fast against the wall clock (its durations add
  up to more than the time that passed), the next segment is dated from its arrival again instead of from the
  chain, and the playlist writes its `EXT-X-PROGRAM-DATE-TIME`. Before, chaining alone let the newest part drift
  up to a second ahead (about 300 ms on average measured with an ffmpeg `testsrc`). What remains is the drift
  within the segment in progress, whose parts can only be counted from their durations (a part has no date of
  its own): with that source about 80 ms at most over a 4 s segment, 15 to 25 ms on average.
- **Latency.** A player that keeps `PART-HOLD-BACK` (three part targets) behind the live edge plays about four
  part targets behind the input: the hold-back plus the part in progress, so about 2 s with `part_ms: 500`. The
  stream status in the dashboard shows the part target the playlist announces and this estimate for every
  running low-latency output (`low_latency` of the output in `GET /api/v1/streams/{id}/status`).
- **Players.** hls.js (`lowLatencyMode: true`, the default) and Apple's players use blocking reloads and preload
  hints; players without LL-HLS support (ffmpeg, older players) ignore the parts and play the segments as before.
  The dashboard form has `low_latency` with the part length next to the segment length.

### Low latency with fMP4 segments

```json
{ "type": "hls", "id": "hls", "segment_s": 2, "container": "fmp4", "low_latency": { "part_ms": 500 } }
```

With `container: "fmp4"` every part is one CMAF chunk per track: a `moof` + `mdat` with the samples of the part
(`tfdt`, sample durations and composition offsets as in a whole segment; the first sample of a video chunk that
starts with a keyframe is a sync sample and the part `INDEPENDENT=YES`; audio parts are always independent).

- **Chunks make the segment.** The first chunk of a track in a segment starts with `styp`, and the media
  segment `{track}/{sequence}.m4s` is exactly the track's chunks one after the other: a valid fragmented MP4
  segment of several fragments that every fMP4 player reads (the DASH output and outputs without `low_latency`
  keep their one-fragment segments). Once a segment is complete its chunks are served as slices of it; only the
  chunks of the segment in progress use memory of their own.
- **Audio follows the video by time.** A video part holds the pictures the cutter put in it; the audio part of
  the same index holds the audio frames that start before that video part ends on the timeline (frames that
  arrive early wait for the next part, frames that arrive late go into the next one). Every track numbers its
  own parts, so a track that has no frame in a part simply has one part fewer in that segment.
- **Playlists.** `index.m3u8` stays the multivariant playlist; every track's media playlist (`video.m3u8`,
  `audio0.m3u8`, ...) becomes a version 9 low-latency playlist with that track's parts
  (`{track}/{sequence}.{part}.m4s`), its own `PART-TARGET` and `PART-HOLD-BACK`, `EXT-X-PRELOAD-HINT`,
  `EXT-X-PROGRAM-DATE-TIME` (the date of the segment moved to where the track starts: audio frames rarely start
  exactly with the picture) and an `EXT-X-RENDITION-REPORT` for each other track with its newest segment and part:

  ```text
  #EXTM3U
  #EXT-X-VERSION:9
  #EXT-X-TARGETDURATION:2
  #EXT-X-SERVER-CONTROL:CAN-BLOCK-RELOAD=YES,CAN-SKIP-UNTIL=12.000,PART-HOLD-BACK=1.560
  #EXT-X-PART-INF:PART-TARGET=0.520
  #EXT-X-MEDIA-SEQUENCE:1764300000
  #EXT-X-DISCONTINUITY-SEQUENCE:0
  #EXT-X-MAP:URI="video_1764299990/init.mp4"
  #EXT-X-PROGRAM-DATE-TIME:2025-11-28T03:20:00.000Z
  #EXTINF:2.000,
  video_1764299990/1764300000.m4s
  #EXT-X-PART:DURATION=0.520,URI="video_1764299990/1764300001.0.m4s",INDEPENDENT=YES
  #EXT-X-PART:DURATION=0.520,URI="video_1764299990/1764300001.1.m4s"
  ...
  #EXT-X-PRELOAD-HINT:TYPE=PART,URI="video_1764299990/1764300002.1.m4s"
  #EXT-X-RENDITION-REPORT:URI="audio0.m3u8",LAST-MSN=1764300002,LAST-PART=0
  ```

- **Blocking per track.** `_HLS_msn`/`_HLS_part` on a track's playlist wait for that track's segment and part,
  and a request for a track's hinted part waits for that chunk; everything else (timeouts, `400`, `429`, cache
  headers, sessions) is as for TS.
- **New decoder configuration.** A new period (another encoder after an input switch, a new SPS) starts with a
  new segment: when the configuration changes within a segment, the segment in progress is closed at the
  keyframe where the new configuration starts (the pictures of that part before it are the closed segment's last
  part), and the rest continues as the next segment, with its own `EXT-X-MAP` after `EXT-X-DISCONTINUITY`.

### Playlist delta updates (`_HLS_skip`)

A player that already has the playlist does not need its old segments again on every reload. gammity answers
playlist delta updates (RFC 8216bis, `EXT-X-SKIP`) on every live media playlist that offers them; nothing needs
to be configured.

- **The offer.** `EXT-X-SERVER-CONTROL` carries `CAN-SKIP-UNTIL`, the skip boundary: six target durations (the
  minimum the specification allows), `12.000` with 2 s segments. A low-latency playlist always offers it. A plain
  live playlist (TS or fMP4, also on outputs without `low_latency`) offers it with an
  `#EXT-X-SERVER-CONTROL:CAN-SKIP-UNTIL=...` line of its own once it is longer than the boundary, which is where
  it pays off: a long `window` (a timeshift window of thousands of segments) would otherwise be read in full on
  every reload. An output with `ad_markers` `daterange` or `both` also offers `CAN-SKIP-DATERANGES=YES`. The
  multivariant playlist, subtitle playlists of short windows and the playlists pushed with `push` (a static origin
  cannot answer `_HLS_skip`) never offer it; DVR catch-up playlists are complete recordings and do not either.
- **The answer.** With `_HLS_skip=YES` the playlist comes back with its oldest segments replaced by
  `#EXT-X-SKIP:SKIPPED-SEGMENTS=n`, version 9 or higher:

  ```text
  #EXTM3U
  #EXT-X-VERSION:9
  #EXT-X-TARGETDURATION:2
  #EXT-X-SERVER-CONTROL:CAN-BLOCK-RELOAD=YES,CAN-SKIP-UNTIL=12.000,PART-HOLD-BACK=1.560
  #EXT-X-PART-INF:PART-TARGET=0.520
  #EXT-X-MEDIA-SEQUENCE:1764300000
  #EXT-X-DISCONTINUITY-SEQUENCE:0
  #EXT-X-SKIP:SKIPPED-SEGMENTS=24
  #EXT-X-PROGRAM-DATE-TIME:2025-11-28T03:20:48.000Z
  #EXTINF:2.000,
  1764300024.ts
  ...
  ```

  Only segments that end at least the boundary before the newest complete segment are skipped, so the playlist
  of the last six target durations, the parts, the preload hint and the rendition reports are always there. A
  playlist that is not longer than the boundary has nothing to skip and comes back whole (still a valid answer
  to `_HLS_skip`).
- **Numbering and state.** `EXT-X-MEDIA-SEQUENCE` and `EXT-X-DISCONTINUITY-SEQUENCE` keep their values (they
  belong to the first, skipped, segment); the player puts its own copy of the skipped segments back. Whatever
  the skipped segments set for the rest of the playlist is repeated right after `EXT-X-SKIP`, unless the first
  remaining segment sets it itself: the `EXT-X-MAP` in effect (fMP4), then the `EXT-X-KEY` tags in effect (AES-128
  or one per DRM system with `drm`, so a key that rotated inside the skipped range is never lost and a key never
  applies to a clear init segment), and the `EXT-X-PROGRAM-DATE-TIME` of the first remaining segment.
- **Date ranges.** With `_HLS_skip=YES` the `EXT-X-DATERANGE` tags of skipped segments stay in the playlist
  (right after `EXT-X-SKIP`). With `_HLS_skip=v2` on an output that offers `CAN-SKIP-DATERANGES=YES` they are left
  out as well, the playlist is version 10, and `RECENTLY-REMOVED-DATERANGES` lists (tab separated) the ids of
  date ranges whose segments left the window during the last eight segments and that no longer appear in the
  playlist. Elsewhere `v2` is treated as `YES`.
- **With everything else.** `_HLS_skip` combines with `_HLS_msn`/`_HLS_part` (the wait happens first, then the
  delta update of that moment), with the play `token`, `tracks=` and any other query parameter (they stay on every
  URI; the `_HLS_` parameters never do), and with ABR ladders (`v/{stream}/...` playlists). A value other than
  `YES` or `v2` is a `400 Bad Request` (`no-store`).
- **Players.** hls.js and Apple's players ask for delta updates by themselves when the playlist offers them;
  other players never send `_HLS_skip` and keep getting full playlists.

### Checking a low-latency output

- Apple's `mediastreamvalidator` (HTTP Live Streaming Tools, macOS) checks a live LL playlist:
  `mediastreamvalidator -t 60 http://<host>:<port>/hls/<stream>/index.m3u8`. It is not run automatically (macOS
  only); a run should report no errors for the playlist, the parts, the blocking reloads and the delta updates
  (it requests `_HLS_skip` itself when the playlist offers `CAN-SKIP-UNTIL`; a long `window` makes that happen).
- hls.js smoke test: a page with hls.js (1.5 or newer) and
  `new Hls({ lowLatencyMode: true }).loadSource('http://<host>:<port>/hls/<stream>/index.m3u8')`; once playing,
  `hls.latency` (seconds behind the live edge) should stay under 3 s on a LAN with `part_ms: 500`, and the network
  tab should show playlist requests with `_HLS_msn`/`_HLS_part` that each return after about one part.
- `crates/gammity-e2e` `tests/ll_hls.rs` runs the automatic check for both containers (docs/testing.md); with fMP4
  it also lets `ffprobe` and `ffmpeg -c copy` read the multivariant playlist as ordinary clients.

### What it protects, and what not

AES-128 with an authenticated key endpoint stops casual copying: a playlist or segment URL that leaks without a
valid token is useless, a recorded segment cannot be played without the key of its period, and with a token that
expires (a static token with `expires`, an `http` backend that answers `max_duration_s`) a copied URL stops working. It does **not** stop a determined client:
anybody allowed to watch receives the key and can decrypt and redistribute what they watch. For that, DRM
(Widevine, FairPlay, PlayReady with a licence server) is needed; it is planned separately and not part of
gammity yet.

### Playing it

ffmpeg, VLC, hls.js, Safari/AVPlayer, ExoPlayer and Shaka Player fetch the key themselves. For example:

```sh
ffmpeg -i "https://tv.example.net/hls/news/index.m3u8?token=..." -t 20 -c copy out.ts
```

Without the token the key request fails (`401`) and the player cannot decrypt anything.

## ABR ladders (`variants`)

```json
{ "type": "hls", "id": "hls", "variants": ["tv1-sd", "tv1-ld"] }
```

An HLS output of one rendition of a transcoder can list the streams of the other renditions as `variants`. Its
`index.m3u8` is then a multivariant playlist over its own rendition and every variant that runs, from the highest
average bit rate down, with measured `BANDWIDTH` and `AVERAGE-BANDWIDTH`, `CODECS`, `RESOLUTION` and `FRAME-RATE`.
The variants' playlists, segments, parts and keys are served below this output's path, at `v/{stream}/` (for
example `/hls/tv1-hd/v/tv1-sd/media.m3u8`), after this output's access check and in this output's session: one
token opens the whole ladder. Each variant stream needs an enabled HLS output with the same container.

- **TS** (`container` `ts`): the playlist lists the variants' TS media playlists (audio muxed in each); this output's
  own media playlist moves to `media.m3u8`.
- **fMP4**: the playlist lists the variants' video playlists; the audio renditions (all tracks and languages) are
  this output's, shared by every variant through the group `aud`.
- **Low latency**: every variant's main media playlist carries `EXT-X-RENDITION-REPORT`s for the others.
- **Encryption**: every variant keeps its own keys (`v/{stream}/key/{period}.key`).
- **Alignment**: the renditions of one transcoder are cut on one grid and numbered alike, so equal segments have
  equal media sequence numbers, durations and `EXT-X-PROGRAM-DATE-TIME`s in every media playlist (see
  [transcoding.md](transcoding.md#adaptive-bitrate)). Another stream (the untranscoded source) may be a
  variant; the validation warns that it is not aligned.
- A variant that is down is left out of the playlist until it is back.
