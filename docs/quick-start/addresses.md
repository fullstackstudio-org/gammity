# Media addresses

An input says where a stream comes from, an output where it goes to or how viewers get it. In the dashboard you
type an address in the wizard; in the config file every input and output is an object with a `type`. For several
input types you may also write the address as a `url`, the way Cesbo Astra does, with options after a `#`. The
dashboard, the API and `gammity check --verbose` always show the normalised result.

Every address here is an example (documentation ranges, reserved names); replace it with your own.

## Inputs

| Type | Address | Notes |
| --- | --- | --- |
| UDP multicast or unicast | `udp://eth0@239.255.0.1:1234` | `interface@` is optional, port defaults to 1234. IPv6 in brackets. |
| RTP | `rtp://239.255.0.2:5004` | Same as UDP with RTP switched on. |
| Source-specific multicast | `udp://239.255.0.1:1234#src=198.51.100.7` | Needs IGMPv3 on the network. |
| HTTP (MPEG-TS) | `http://203.0.113.10/live/news.ts` | Also `https://`. `#timeout=10`, `#ua=VLC/3.0`. |
| HLS | `https://cdn.example.net/live/news/index.m3u8` | Type `hls`. Follows the playlist and its segments. |
| SRT caller | `srt://203.0.113.5:9000#latency=200` | gammity connects. `#passphrase=`, `#streamid=`, `#pbkeylen=`. |
| SRT listener | `srt://:9001` | gammity waits for a sender on port 9001. |
| RTSP | `rtsp://203.0.113.20:554/cam1` | `rtsps://` for TLS. Put credentials in `username` and `password`. |
| RTMP pull | `rtmp://origin.example.net/live/main` | `"mode": "caller"`. A publisher can also send to gammity ([RTMP](../rtmp.md)). |
| File | `/var/lib/gammity/sample.ts` | Type `file`, `"loop": true` repeats it. Paced on the PCR. |
| DVB tuner | adapter `a1`, program number 101 | `{ "type": "dvb", "adapter": "a1", "pnr": 101 }`: see [DVB](../dvb.md). |
| Another stream or server | stream id, or a gammity peer | Types `stream` and `gammity` ([the link](../link.md)). |

Other input types: webcams and capture cards (`capture`, [capture](../capture.md)), a "no signal" picture (`image`),
and the output of a transcoder (`transcode`, [transcoding](../transcoding.md)).

A stream can have several inputs in priority order; gammity switches to the next one when the active one fails
([failover](../failover.md)).

In JSON:

```json
{ "type": "udp",  "id": "feed", "address": "239.255.0.1", "port": 1234, "interface": "eth0" }
{ "type": "udp",  "id": "feed", "url": "udp://eth0@239.255.0.1:1234" }
{ "type": "http", "id": "feed", "url": "http://203.0.113.10/live/news.ts", "timeout_s": 10 }
{ "type": "srt",  "id": "feed", "host": "203.0.113.5", "port": 9000, "latency_ms": 200 }
{ "type": "srt",  "id": "feed", "mode": "listener", "port": 9001 }
```

Secrets (a passphrase, a camera password) can come from the environment: `"password": "${env:CAM_PASSWORD}"`.

## Outputs

| Type | What viewers or receivers use | Notes |
| --- | --- | --- |
| `hls` | `http://<server>:8000/hls/<stream id>/index.m3u8` | Segments are cut in memory. Also fMP4, low latency, AES-128 and DRM: [HLS](../hls.md). |
| `dash` | `http://<server>:8000/dash/<stream id>/manifest.mpd` | |
| `http_ts` | `http://<server>:8000/play/<stream id>` | A plain MPEG-TS over HTTP, for players and set-top boxes. |
| `udp` | `udp://239.255.10.1:1234` | gammity sends: `address`, `port`, `interface`, `"rtp": true` for RTP, `cbr_kbps` for constant bit rate. |
| `srt` | `srt://<server>:9002` | `"mode": "listener"` waits for callers; `"mode": "caller"` with `host` and `port` connects out. |
| `rtmp` | `rtmp://<server>/live/<name>` | `"mode": "listener"` for players, or push to a platform with `url` and `key`: [RTMP](../rtmp.md). |
| `icecast` | `http://<server>:8000/radio/<stream id>` | The audio of a stream as an internet radio station. |
| `preview` | `http://<server>:8000/preview/<stream id>.jpg` | A JPEG still of the picture. |
| `http_push` | a URL you give | Sends a transport stream to another server as one long request ([push](../push.md)). |

`path` on `hls`, `dash`, `http_ts`, `icecast` and `preview` changes the address; `{id}` in it stands for the stream
id. The server part is the host and port of a listener with the `play` role.

In JSON:

```json
{ "type": "hls",     "id": "hls" }
{ "type": "http_ts", "id": "ts" }
{ "type": "udp",     "id": "out", "address": "239.255.10.1", "port": 1234, "interface": "eth0" }
{ "type": "udp",     "id": "rtp", "address": "239.255.10.2", "port": 5004, "rtp": true }
{ "type": "srt",     "id": "srt", "mode": "listener", "port": 9002 }
{ "type": "rtmp",    "id": "yt",  "url": "rtmp://a.rtmp.example.net/live2", "key": "${env:RTMP_KEY}" }
```

You can filter what each output carries (drop teletext, keep one audio language, ...): [Outputs](../outputs.md).

## Option reference

All `#` options of every URL form, the field each one maps to and the rules for escaping and for errors are in
[Input URLs with Astra-style options](../config-urls.md). The fields of every input and output type are in the
[JSON schema](https://github.com/fullstackstudio-org/gammity/blob/main/schema/gammity.schema.json) and in the
dashboard; [Inputs](../inputs.md) and [Outputs](../outputs.md) explain what applies to several types.
