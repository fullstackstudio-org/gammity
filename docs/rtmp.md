# RTMP (ingest, pull, push and play)

gammity speaks RTMP in four ways:

- **Listener input** (below): gammity runs one RTMP server for the whole process; a publisher (OBS, vMix, a hardware
  encoder, ffmpeg) sends H.264, H.265 or AV1 with AAC to it (H.265 and AV1 over enhanced RTMP, see
  [enhanced-rtmp.md](enhanced-rtmp.md)).
- **Caller input** ([Pulling from an RTMP server](#pulling-from-an-rtmp-server)): gammity connects to an RTMP(S)
  server and plays a stream from it.
- **Output** ([Pushing to an RTMP server](#pushing-to-an-rtmp-server)): gammity publishes a stream to YouTube, Twitch
  or another RTMP server.
- **Play** ([Playing from gammity](#playing-from-gammity)): players (ffplay, VLC, set-top boxes, Flash-era
  players) connect to the same RTMP server and play a stream, over RTMP or RTMPS.

An input of type `rtmp` with `mode: "listener"` registers a publish name on the server; the input turns what is
published into an ordinary transport stream: processing, failover, HTTP-TS, HLS/DASH, UDP and SRT outputs and
previews work as for any other source.

```json
{
  "rtmp": { "listeners": [{ "bind": "0.0.0.0:1935" }], "app": "live" },
  "streams": [
    { "id": "studio",
      "inputs": [{ "type": "rtmp", "id": "obs", "mode": "listener", "key": "${env:STUDIO_RTMP_KEY}" }],
      "outputs": [{ "type": "hls", "id": "hls" }] }
  ]
}
```

The publisher sends to `rtmp://<host>/<app>/<name>?key=<key>`. In OBS (Settings, Stream, Service "Custom"):

| OBS field | Value |
|---|---|
| Server | `rtmp://gammity.example/live` (or `rtmps://gammity.example:443/live` for an RTMPS listener) |
| Stream key | `studio?key=<the key>` |

The input tab of the stream in the dashboard shows both values ready to copy, and the connected publisher.

With ffmpeg:

```sh
ffmpeg -re -i in.mp4 -c:v libx264 -c:a aac -f flv 'rtmp://gammity.example/live/studio?key=KEY'
# H.265 and AV1 need enhanced RTMP (ffmpeg 6.1 or newer):
ffmpeg -re -i in.mp4 -c:v libx265 -c:a aac -f flv 'rtmp://gammity.example/live/studio?key=KEY'
ffmpeg -re -i in.mp4 -c:v libsvtav1 -g 50 -c:a aac -f flv 'rtmp://gammity.example/live/studio?key=KEY'
```

## The server (`rtmp`)

| Field | Default | Meaning |
|---|---|---|
| `listeners` | none | `{ "bind": "0.0.0.0:1935", "tls": { "cert": "...", "key": "..." } }` entries. Without a listener the server is off. With `tls` the listener speaks RTMPS (rustls; the certificate files are reloaded when they change, like the HTTP listeners'). |
| `app` | `live` | The application in the URL: `rtmp://host/<app>/<name>`. Another application is refused (`NetConnection.Connect.Rejected`). |
| `max_connections` | 256 | Most connections at the same time over all listeners, publishing or not yet. At most half of them (128 by default) may still be in admission (handshake, `connect`, `publish`); the other half can only be held by admitted publishers, so connections that never publish cannot lock reconnecting publishers out of those slots. |
| `max_connections_per_ip` | 16 | Most connections at the same time from one client network: an IPv4 address (IPv4-mapped IPv6 included) or an IPv6 /64. |

A changed `rtmp` section restarts only the RTMP server: connected publishers are disconnected and reconnect (OBS
does this by itself), the streams keep running. `GET /rtmp` shows the listeners and whether they are bound.

**Plain RTMP sends the stream key in clear text.** Use an RTMPS listener when publishers come over an untrusted
network.

## The input

| Field | Default | Meaning |
|---|---|---|
| `mode` | (required) | `listener`: wait for a publisher on the RTMP server. `caller`: pull from a server, see below. |
| `name` | the stream id | The publish name, the last part of the URL. Letters, digits, `.`, `_` and `-`; unique over all RTMP listener inputs (disabled ones included). |
| `key` | none | The stream key the publisher must send as `?key=`. A secret (`${env:NAME}` allowed, redacted in the API, never logged), compared in constant time. A new key restarts the input and disconnects its publisher. A key shorter than 16 characters gets a validation warning: use a long random one. |
| `publish` | `auth.publish` | The access policy for publishers of this input. Only `allow`, `deny` and `backend` apply. |
| `priority`, `timeout_s` | | As for every input. `timeout_s` (default 5) is how long a connected publisher may send no media before it is dropped. |

An input without a `key` must have a publish policy that restricts publishers (a `backend`, or a non-empty `allow`
list, in `publish` or `auth.publish`): an open publish point is a validation error.

The input's status is `waiting for publisher` until somebody publishes, then `running`. Every start and end of a
publish is a stream event (`rtmp_publish_start`, `rtmp_publish_end`) with the publisher's address.

## Admission

The server is an unauthenticated TCP surface until `publish`, so every connection must finish the (TLS and RTMP)
handshake, `connect` and `publish` within 10 seconds and the connection limits above apply. Until a publish is
admitted, a client is held to small limits: messages of at most 64 KiB, at most 128 KiB of partly received messages,
at most 1024 AMF values per command, and data messages are not decoded. A partly received message only takes the
memory of the bytes that arrived, whatever length it announces. An admitted publisher may send media messages of up
to 8 MiB and commands and data (`onMetaData`) of up to 1 MiB with 16384 AMF values; chunks are at most 64 KiB. A
client that exceeds a limit is disconnected with a protocol error.

A `publish` is then checked in this order; the first refusal wins:

1. a client network (IPv4 address or IPv6 /64) with 5 failed publishes (an unknown name or a wrong or missing key)
   within a minute is refused at once, even with the right key, until that minute is over;
2. the name must be registered by a running listener input, and
3. the input's `key`, when set, must match the `key` parameter. Refusals 1 to 3 all answer
   `NetStream.Publish.Unauthorized` with the same description, so a client cannot find out which names exist; the
   log says which it was;
4. the publish policy decides with protocol `rtmp_publish` (see [auth-backend.md](auth-backend.md#rtmp)):
   `token`, `user` and `password` (and every other parameter, except `key`) come from the query of the stream key.
   A 401 refusal answers `NetStream.Publish.Unauthorized`, a 403 refusal `NetStream.Publish.Forbidden`;
5. one publisher per name: a second one gets `NetStream.Publish.BadName` while the first is connected. A second
   `publish` on the connection of an admitted publisher gets `NetStream.Publish.BadName` too; the first publish goes
   on.

Re-checks (`recheck_s`) and `max_duration_s` of the backend apply to a running publish: a refusal disconnects the
publisher. An operator can disconnect a publisher with `DELETE /rtmp/publishers/{id}` (it may reconnect; change or
remove the key to keep it out).

Logs show the publish name without its query; the key and the other parameters never appear in a log line, and the
`NetStream.Publish.Start` description sent back names the stream without its query.

## What happens to the media

| FLV content | Result |
|---|---|
| H.264 (codec id 7, or enhanced RTMP `avc1`) | stream type 0x1B |
| H.265 (enhanced RTMP `hvc1`) | stream type 0x24 |
| AV1 (enhanced RTMP `av01`) | stream type 0x06 with the `AV01` registration and AV1 video descriptors (AOM "AV1 in MPEG-2 TS"), see [enhanced-rtmp.md](enhanced-rtmp.md) |
| AAC (sound format 10, or enhanced RTMP `mp4a`) | ADTS, stream type 0x0F |
| VP9 (`vp09`): no standard MPEG-TS mapping | that track is ignored; logged once per connection |
| MP3, Speex, G.711, Opus, FLAC, AC-3, E-AC-3 (legacy or enhanced RTMP), VP6, H.266, multitrack, HEVC with the non-standard codec id 12, ... | that track is ignored; logged once per connection |

gammity builds a single-program stream (program 1, PMT on PID 0x1000, video on 0x100, audio on 0x101):

- the decoder configuration records (AVC/HEVC) give the parameter sets, which are put in front of every keyframe that
  lacks them; for AV1 the configuration record gives the sequence header OBU, put in front of every key frame that
  lacks it; the AudioSpecificConfig gives the ADTS headers;
- the stream starts once both sequence headers arrived, or 2 s after the first one (audio-only and video-only
  publishers); nothing is sent before the first keyframe;
- RTMP millisecond timestamps are unwrapped onto one 90 kHz timeline; the composition time gives the PTS; a jump of
  more than 10 s (an encoder that restarted its clock) is folded away so the timeline keeps running;
- a sequence header that changes the codecs (for example H.264 to H.265) continues the stream with a new PMT version,
  continuous continuity counters and `discontinuity_indicator`; new parameter sets of the same codec are only taken
  over;
- frames are released at the pace of their timestamps. A publisher that sends faster than real time (ffmpeg without
  `-re`) is not passed on in bursts; once more than 5 s of media waits, gammity drops to the newest keyframe and
  counts the dropped frames (`dropped_frames` in `GET /rtmp`, `gammity_rtmp_publisher_dropped_frames` in the metrics);
- the PCR runs on the video PID, 800 ms behind the newest timestamp, at least every 30 ms.

## Pulling from an RTMP server

```json
{ "type": "rtmp", "id": "origin", "mode": "caller",
  "url": "rtmp://origin.example.com/live/main?key=SECRET", "timeout_s": 10 }
```

`mode: "caller"` makes gammity connect to the server at `url` (`rtmp://` or `rtmps://`, default ports 1935 and 443),
send `connect`, `createStream` and `play` and turn the media into a transport stream by the same rules as for a
listener input ([What happens to the media](#what-happens-to-the-media)). The RTMP server section is not needed.

| Field | Default | Meaning |
|---|---|---|
| `url` | (required) | `rtmp[s]://host[:port]/app/stream[?query]`. A caller input needs a stream name. Whatever the server wants as a key goes into the query of the stream name; the query is masked in the API and in logs. |
| `timeout_s` | 5 | Seconds without media after which the input counts as failed, so failover switches to the next input. The connect and the start of the playback have 10 s each. |
| `priority` | | As for every input. |

`name`, `key` and `publish` belong to listener inputs and are refused on a caller input.

A session that ends (the server closes the connection or the stream, no media for `timeout_s`, a refusal) is retried
after 1 s, doubling up to 30 s; the wait starts again after a session that delivered media. While the input is not on
air, its trouble is logged at debug level only; an input that is on air logs the loss once and then a summary of the
repeated failures. TLS (`rtmps://`) uses rustls with the platform's certificate verifier. The stream name and its
query never appear in a log, a status or an error: texts the server sends back are cleaned of them.

## Pushing to an RTMP server

```json
{ "type": "rtmp", "id": "youtube", "url": "rtmp://a.rtmp.youtube.com/live2", "key": "${env:YOUTUBE_STREAM_KEY}" }
```

An `rtmp` output publishes the stream to a server with one TCP connection (TLS for `rtmps://`). This is the default
`mode` (`push`); `mode: "listener"` makes the output a play endpoint instead, see
[Playing from gammity](#playing-from-gammity).

| Field | Default | Meaning |
|---|---|---|
| `ad_markers` | `none` | `cue_point`: send SCTE-35 cues as `onCuePoint` data messages, see [SCTE-35 cue points](#scte-35-cue-points). |
| `url` | (required) | `rtmp[s]://host[:port]/app`. Without `key` the URL ends in the stream name (`rtmp://host/app/name?query`), which is then your secret: prefer `key`. |
| `key` | none | The stream key, sent as the stream name (what YouTube and Twitch call the stream key). A secret (`${env:NAME}` allowed, redacted in the API, never logged). Not together with a stream name in `url`. To publish to a gammity listener input with a key, use `<name>?key=<key>`. |
| `reconnect_s` | 5 | Wait before reconnecting after a lost or refused connection; it doubles up to 30 s (or this value if larger) while the server stays unavailable, and starts again after a connection that carried frames. |

What is sent:

- H.264 as classic FLV (`avcC` decoder configuration), H.265 as enhanced RTMP (`hvc1`, `hvcC`), AV1 as enhanced
  RTMP (`av01`, `av1C`; AV1 in the transport stream as the AOM specification carries it), AAC (the
  AudioSpecificConfig from the ADTS headers). The first video stream of the program and its first AAC stream are used;
  other tracks are left out.
- For H.265 and AV1 the `connect` announces the codec (`fourCcList`, `videoFourCcInfoMap`). A server whose reply names
  its codecs without this one is not published to: the status is `failed` with "the RTMP server does not accept AV1
  (av01) video: its connect reply lists ...". A server that names no codecs is tried anyway. A codec change of the
  stream to another enhanced codec reconnects to announce it. See [enhanced-rtmp.md](enhanced-rtmp.md).
- The connection starts with `@setDataFrame`/`onMetaData` (size and codecs), the sequence headers and a keyframe: the
  first frame sent is the first keyframe after the connection was made (at most one GOP of the stream is skipped; audio
  before it is dropped). Time stamps start at zero for every connection. Frames carry their composition time.
- An input switch that changes the codec configuration (another encoder, a new SPS) sends new sequence headers in
  front of the next keyframe; a timestamp jump of the new input (more than 10 s forward or 1 s back on either track)
  starts a new timeline for audio and video together, one frame after the old one, so the time stamps never go back
  and the audio/video offset of the new input is kept (no lip-sync error at YouTube or Twitch).
- MPEG-2 and MPEG-4 part 2 video and MP2, AC-3, E-AC-3 and DTS audio cannot be carried: the output status is
  `unsupported_codec` with the reason, nothing connects (an open connection is closed), and the output sends again as
  soon as the stream has H.264/H.265/AV1 and AAC (or one of them alone). The rest of the stream is not affected.
- The output never holds up the stream. What the socket does not take waits in a buffer of at most 4 MiB; a server that
  takes nothing for 5 s, or lets the buffer fill, is a slow consumer: the connection is closed and opened again.
- `on_demand` streams cannot have an `rtmp` output (it pushes data), and an `rtmp` output is not possible in a
  multiplex.

The stream key never appears in a log line, a status, an error or the API: the target of the output is shown as
`rtmp://host/app`, and what the server answers is cleaned of the stream name. A refusal of the server (for example
`NetStream.Publish.BadName`) shows as the status `failed` with the server's code.

### The key from your own service

A platform key that is rotated, or that lives in a vault, can be asked for at every connection with an
[`output.resolve`](hooks-output-resolve.md) hook:

```json
{ "type": "rtmp", "id": "platform", "url": "rtmp://live.example.net/app", "key": "${env:PLATFORM_KEY}",
  "resolve": { "hook": "vault", "params": { "channel": "news" } } }
```

The hook answers with `{ "key": "...", "ttl_s": 3600 }` (and optionally another `url` on a host that the hook's
`allowed_hosts` lists). `url` and `key` stay required: they are what gammity publishes with when the hook has no
opinion or fails with `on_error: "configured"`, and `gammity check` still wants a `key` or a stream name in the URL.
The key from the hook is used for the connection and is never shown in a status, the API or a log, as above. When the
server refuses the key (`NetStream.Publish.BadName` or a refused `connect`) the next attempt asks the hook again with
the reason `rejected`, which skips the cache. `resolve` is for `mode: "push"` only: on a listener it is a config error.
The output's `resolve` status shows whether the key came from the hook, the cache or the config.

## Playing from gammity

```json
{
  "rtmp": { "listeners": [{ "bind": "0.0.0.0:1935" }, { "bind": "0.0.0.0:443", "tls": { "cert": "...", "key": "..." } }] },
  "streams": [
    { "id": "news",
      "inputs": [{ "type": "udp", "id": "in", "address": "239.1.1.1", "port": 5000 }],
      "outputs": [{ "type": "rtmp", "id": "play", "mode": "listener", "name": "news", "max_clients": 200,
                    "play": { "backend": "list" } }] }
  ]
}
```

An `rtmp` output with `mode: "listener"` registers its play name on the shared RTMP server (the same listeners and
`rtmp.app` as the publishers use). Players play `rtmp://<host>/<app>/<name>`, over `rtmps://` through an RTMPS
listener:

```sh
ffplay 'rtmp://gammity.example/live/news?token=TOKEN'
ffprobe 'rtmps://gammity.example:443/live/news?token=TOKEN'
ffmpeg -i 'rtmp://gammity.example/live/news?token=TOKEN' -c copy -t 30 out.flv
```

| Field | Default | Meaning |
|---|---|---|
| `mode` | `push` | `listener`: wait for players. `push` publishes to a server, see above. |
| `name` | the stream id | The play name, the last part of the URL. Letters, digits, `.`, `_` and `-`; unique over all RTMP listener outputs (disabled ones included). It is a separate namespace from the publish names of the inputs. |
| `max_clients` | unlimited | Most players at the same time; the next one is refused. |
| `play` | `streams[].play`, `auth.play` | The access policy for the players of this output. `allow` and `backend` apply; `require: "user"` is a validation error (there is no login over RTMP). |
| `ad_markers` | `none` | `cue_point`: SCTE-35 cues as `onCuePoint` data messages. |

`url`, `key` and `reconnect_s` belong to push mode and are refused on a listener output; `name`, `max_clients` and
`play` are refused on a push output. A listener output needs an entry in `rtmp.listeners`. Unlike a push output it
only waits for clients, so an `on_demand` stream may have one (the first player starts the stream).

**What a player gets.** The server answers `play` with Stream Begin, `NetStream.Play.Reset` and
`NetStream.Play.Start`, then sends `onMetaData` (size and codecs), the video and audio sequence headers and the frames.
The conversion is the one of the push output ([Pushing](#pushing-to-an-rtmp-server): H.264 as classic FLV, H.265 and
AV1 as enhanced RTMP, AAC; the same timeline rules, so an input switch never makes a time stamp go back), done once for all
players of the output. A player that joins later is sent the latest metadata and sequence headers and then starts at
the next keyframe (for a stream without video at the next audio frame): its time stamps count from that keyframe, with
audio and video on the same origin. While nobody plays, the output does no conversion.

**Admission.** The same bounds as for publishers apply to every connection: the connection limits (`max_connections`,
`max_connections_per_ip`, the admission slots), the 10 s to finish the handshake, `connect` and `play`, and the small
message limits of an unauthenticated peer; a player keeps those limits after it was admitted (it only sends
acknowledgements, pings and commands), a `publish` or a second `play` on its connection is refused. A `play` is checked
in this order:

1. a client network (IPv4 address or IPv6 /64) with 5 failed plays within a minute is refused at once until that
   minute is over (failed plays are counted separately from failed publishes);
2. the play name must be registered by a running listener output that can send the stream now;
3. the access policy decides through the access gate with protocol `rtmp` (see
   [auth-backend.md](auth-backend.md#rtmp)): every query parameter of the stream name reaches the policy and
   the backend, `token` as the token. The `allow` list and the backend (a `static` list of tokens and users, or an
   `http` service) apply as for every protocol.

Every refusal (unknown name, refused by the policy, backing off, no free slot, an output that cannot send the stream)
gets the same answer, `NetStream.Play.StreamNotFound` "stream not found", so a client cannot find out which names exist
or why it was refused; the log says why (without the query). Refused policy decisions and unknown names count as
failures for step 1.

**Sessions.** A player is a session like an HTTP-TS viewer (`protocol: "rtmp"`, listed in `/sessions`, counted in the
statistics, closable by an administrator). The session's query shows `token` and the like as `***`. `max_duration` and
`recheck_s` of the backend apply: a refused re-check ends the session with `access_revoked`.

**Slow players are dropped, never waited for.** Every player has its own queue and task; the output only hands tags
over. A player whose queue is full, whose socket takes nothing for 5 s or whose unsent data passes 4 MiB is closed with
the reason `slow_consumer`; the stream and the other players never wait. A
changed `rtmp` section restarts the RTMP server and with it disconnects the players (they reconnect by themselves, as
publishers do).

**Codecs.** MPEG-2 and MPEG-4 part 2 video and MP2, AC-3, E-AC-3 and DTS audio cannot be carried: the output status is
`unsupported_codec` with the reason, the players are closed and new ones are refused until the stream has
H.264/H.265/AV1 and AAC (or one of them alone) again.

**Plain RTMP sends the token in clear text.** Use an RTMPS listener for players on an untrusted network.

## SCTE-35 cue points

With `ad_markers: "cue_point"` on an `rtmp` output (push or listener) every SCTE-35 cue of the stream (see
[scte35.md](scte35.md)) becomes an `onCuePoint` data message, in order with the frames:

```
onCuePoint({
  name: "scte35", type: "event", time: 12.48,
  parameters: { event_id: 100, cue: "out", duration: 30.0, immediate: false, scte35: "/DA6AAAA..." }
})
```

- `time`: the splice time in seconds on the timeline of the frames (the time stamps the player sees), so a player knows
  when the break starts before it arrives; a cue without a splice time (`immediate`) takes the time of the latest
  frame.
- `cue`: `out` (a break starts), `in` (it ends) or `other` (for example a time signal for something else);
  `event_id` and `duration` (seconds, only with an out cue that has a planned duration) when the cue has them.
- `scte35`: the whole `splice_info_section` in base64, as in a DASH event, for players and servers that decode it.

A cue is sent once (repeats are dropped as for HLS and DASH), and only after the stream started for the connection:
cues that arrive before the first keyframe of a connection or of a player are not sent to it. The counter
`cue_points` of the output counts them.

## API and metrics

`GET /rtmp` lists the listeners, the publish names of the running listener inputs, the play names of the running
listener outputs (`plays`) and the connected publishers (address, user, codecs, bytes, frames, keyframes, dropped
frames, discontinuities). Players are not listed there; they are sessions (`GET /sessions`). `DELETE /rtmp/publishers/{id}`
disconnects one (operator). `/metrics` has `gammity_rtmp_publishers`, and per input with a publisher
`gammity_rtmp_publisher_bytes` and `gammity_rtmp_publisher_dropped_frames`.
