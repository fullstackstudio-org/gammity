# RTMP ingest (OBS, encoders)

gammity runs one RTMP server for the whole process. An input of type `rtmp` with `mode: "listener"` registers a
publish name on it; a publisher (OBS, vMix, a hardware encoder, ffmpeg) sends H.264 or H.265 with AAC to that name
and the input turns it into an ordinary transport stream: processing, failover, HTTP-TS, HLS/DASH, UDP and SRT
outputs and previews work as for any other source.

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
# H.265 needs enhanced RTMP (ffmpeg 6.1 or newer):
ffmpeg -re -i in.mp4 -c:v libx265 -c:a aac -f flv 'rtmp://gammity.example/live/studio?key=KEY'
```

## The server (`rtmp`)

| Field | Default | Meaning |
|---|---|---|
| `listeners` | none | `{ "bind": "0.0.0.0:1935", "tls": { "cert": "...", "key": "..." } }` entries. Without a listener the server is off. With `tls` the listener speaks RTMPS (rustls; the certificate files are reloaded when they change, like the HTTP listeners'). |
| `app` | `live` | The application in the URL: `rtmp://host/<app>/<name>`. Another application is refused (`NetConnection.Connect.Rejected`). |
| `max_connections` | 256 | Most connections at the same time over all listeners, publishing or not yet. |
| `max_connections_per_ip` | 16 | Most connections at the same time from one client address. |

A changed `rtmp` section restarts only the RTMP server: connected publishers are disconnected and reconnect (OBS
does this by itself), the streams keep running. `GET /rtmp` shows the listeners and whether they are bound.

**Plain RTMP sends the stream key in clear text.** Use an RTMPS listener when publishers come over an untrusted
network.

## The input

| Field | Default | Meaning |
|---|---|---|
| `mode` | (required) | `listener`: wait for a publisher on the RTMP server. |
| `name` | the stream id | The publish name, the last part of the URL. Letters, digits, `.`, `_` and `-`; unique over all RTMP listener inputs (disabled ones included). |
| `key` | none | The stream key the publisher must send as `?key=`. A secret (`${env:NAME}` allowed, redacted in the API, never logged), compared in constant time. A new key restarts the input and disconnects its publisher. |
| `publish` | `auth.publish` | The access policy for publishers of this input. Only `allow`, `deny` and `backend` apply. |
| `priority`, `timeout_s` | | As for every input. `timeout_s` (default 5) is how long a connected publisher may send no media before it is dropped. |

An input without a `key` must have a publish policy that restricts publishers (a `backend`, or a non-empty `allow`
list, in `publish` or `auth.publish`): an open publish point is a validation error.

The input's status is `waiting for publisher` until somebody publishes, then `running`. Every start and end of a
publish is a stream event (`rtmp_publish_start`, `rtmp_publish_end`) with the publisher's address.

## Admission

The server is an unauthenticated TCP surface until `publish`, so every connection must finish the (TLS and RTMP)
handshake, `connect` and `publish` within 10 seconds, messages are limited to 8 MiB and chunks to 64 KiB, and the
connection limits above apply. A `publish` is then checked in this order; the first refusal wins:

1. the name must be registered by a running listener input, else `NetStream.Publish.BadName`;
2. the input's `key`, when set, must match the `key` parameter, else `NetStream.Publish.Unauthorized`;
3. the publish policy decides with protocol `rtmp_publish` (see [auth-backend.md](auth-backend.md#rtmp-publishers)):
   `token`, `user` and `password` (and every other parameter, except `key`) come from the query of the stream key.
   A 401 refusal answers `NetStream.Publish.Unauthorized`, a 403 refusal `NetStream.Publish.Forbidden`;
4. one publisher per name: a second one gets `NetStream.Publish.BadName` while the first is connected.

Re-checks (`recheck_s`) and `max_duration_s` of the backend apply to a running publish: a refusal disconnects the
publisher. An operator can disconnect a publisher with `DELETE /rtmp/publishers/{id}` (it may reconnect; change or
remove the key to keep it out).

Logs show the publish name without its query; the key and the other parameters never appear in a log line.

## What happens to the media

| FLV content | Result |
|---|---|
| H.264 (codec id 7, or enhanced RTMP `avc1`) | stream type 0x1B |
| H.265 (enhanced RTMP `hvc1`) | stream type 0x24 |
| AAC (sound format 10) | ADTS, stream type 0x0F |
| MP3, Speex, G.711, Opus, VP6, VP9, AV1, HEVC with the non-standard codec id 12, ... | that track is ignored; logged once per connection |

gammity builds a single-program stream (program 1, PMT on PID 0x1000, video on 0x100, audio on 0x101):

- the decoder configuration records (AVC/HEVC) give the parameter sets, which are put in front of every keyframe that
  lacks them; the AudioSpecificConfig gives the ADTS headers;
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

## API and metrics

`GET /rtmp` lists the listeners, the publish names of the running listener inputs and the connected publishers
(address, user, codecs, bytes, frames, keyframes, dropped frames, discontinuities). `DELETE /rtmp/publishers/{id}`
disconnects one (operator). `/metrics` has `gammity_rtmp_publishers`, and per input with a publisher
`gammity_rtmp_publisher_bytes` and `gammity_rtmp_publisher_dropped_frames`.
