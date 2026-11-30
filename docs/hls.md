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
| `{sequence}.{part}.ts` | a part of a TS segment, with `low_latency` (below) |

Every request goes through the stream access policy (protocol `hls`, see [api.md](api.md#stream-access-authplay));
the query string of the playlist (a `token`) is appended to every URI in it. Clients get one session per token,
or per address and user agent, which ends three segment durations after the last request.

More about HLS elsewhere:

- On-demand outputs (`on_demand`, `idle_s`): [operations.md](operations.md#on-demand-hls-and-dash-outputs).
- HTTPS on the play listener: [operations.md](operations.md#https-on-a-listener).
- SCTE-35 ad markers (`ad_markers`, `split_at_cues`): [scte35.md](scte35.md).
- Subtitle renditions: [subtitles.md](subtitles.md).
- The M3U playlist of all channels: [operations.md](operations.md#m3u-playlists).
- Testing in a browser (hls.js): [testing.md](testing.md#hls-in-hlsjs).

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
  client gets the same status, `401`/`403` or the promo redirect, for the key as for a segment), then answers the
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

## Low-latency HLS

```json
{ "type": "hls", "id": "hls", "segment_s": 2, "low_latency": { "part_ms": 500 } }
```

With `low_latency` every segment is also offered in parts (LL-HLS, the partial segments of RFC 8216bis), so a
player can stay a few parts instead of a few segments behind the live edge. Present enables it; `part_ms`
(default 500) is the part target, 200 to 2000 and at most half of `segment_s`. TS segments only for now
(`container: "fmp4"` with `low_latency` is a validation error), and not together with `encryption`.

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
  #EXT-X-SERVER-CONTROL:CAN-BLOCK-RELOAD=YES,PART-HOLD-BACK=1.560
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
  `PART-HOLD-BACK` is three times that. `EXT-X-PROGRAM-DATE-TIME` is written before the first segment and after
  every discontinuity. Every URI carries the client's query string (token), as usual.
- **Parts as resources.** `{base}/{sequence}.{part}.ts` serves a part with the same access check, session
  accounting and cache headers as a segment (`immutable`: a name never refers to other content). A part that does
  not exist, or no longer, is a `404`.
- **Not yet.** Blocking playlist reloads (`_HLS_msn`, `_HLS_part`) and a request for the hinted part that waits
  until it is complete come next; until then the playlist is answered at once and players poll it, which works but
  gives away part of the latency gain. Rendition reports, the dashboard form and LL with fMP4 (CMAF chunks)
  follow as well.

### What it protects, and what not

AES-128 with an authenticated key endpoint stops casual copying: a playlist or segment URL that leaks without a
valid token is useless, a recorded segment cannot be played without the key of its period, and with a token that
expires (signed tokens, an access backend) a copied URL stops working. It does **not** stop a determined client:
anybody allowed to watch receives the key and can decrypt and redistribute what they watch. For that, DRM
(Widevine, FairPlay, PlayReady with a licence server) is needed; it is planned separately and not part of
gammity yet.

### Playing it

ffmpeg, VLC, hls.js, Safari/AVPlayer, ExoPlayer and Shaka Player fetch the key themselves. For example:

```sh
ffmpeg -i "https://tv.example.net/hls/news/index.m3u8?token=..." -t 20 -c copy out.ts
```

Without the token the key request fails (`401`) and the player cannot decrypt anything.
