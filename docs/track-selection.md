# Track selection

A viewer can ask for some of the streams of a programme instead of all of them: one audio language, the video
without audio, a single subtitle stream. The selection is part of the play request (`tracks` and `alang`), so
every viewer of the same output can choose differently. gammity then sends only the chosen elementary streams,
with a PAT and PMT that list exactly those.

```
https://tv.example.net/play/news?tracks=v1a2          HTTP-TS: the first video and the second audio stream
https://tv.example.net/hls/news/index.m3u8?alang=nld  HLS: the Dutch audio only (add tracks=v1 for the video)
srt://tv.example.net:9001?streamid=#!::r=news,tracks=v1a2,alang=nld   SRT: selection in the stream id
rtsp://tv.example.net:8554/news?tracks=v1&alang=eng               RTSP: the video and the English audio
```

## The parameters

`tracks` is a list of selectors. Each selector is a letter and a number; the number counts from 1 in the order of
the PMT:

| Letter | Selects | Example |
| --- | --- | --- |
| `v` | the n-th video stream | `v1` |
| `a` | the n-th audio stream | `a2` |
| `l` | the n-th DVB subtitle stream | `l1` |
| `t` | the n-th teletext stream | `t1` |

Each kind is counted on its own, as Flussonic does: in a PMT with a teletext stream and two DVB subtitle streams,
`t1` is the teletext stream and `l1`, `l2` are the subtitle streams, whatever their order. These are also the track
ids of [`media_info.json`](stream-info-json.md#tracks-and-ids), so an id read there can be used as a selector.

- Separators are optional: `v1a2`, `v1,a2`, `v1-a2` and `v1_a2` are the same. Letters may be upper case.
- `alang=nld,eng` selects audio streams by language (ISO 639-2, three letters) and adds them to what `tracks`
  names. `tracks=v1&alang=nld` is the first video stream and the Dutch audio; `alang=nld` alone is the Dutch audio
  and nothing else.
- Values may be percent-encoded: `tracks=a2%2Cv1` (what a browser's `URLSearchParams` writes for a comma) reads the
  same as `tracks=a2,v1`.
- At most 16 selectors, numbers from 1 to 999.

### What the numbers count

The numbers count over **the PMT the output sends**. An output with its own `filter`
([outputs.md](outputs.md#component-filters)) is counted after that filter: on an output that keeps only the Dutch
and English audio, `a1` is the first of those two. The selection is applied to what the output delivers, so a viewer
gets what both the output's filter and the selection let through. DVR catch-up counts over the programme as it was
recorded.

### What is delivered

- **Only what is named.** `tracks=a2` is the second audio stream alone, `tracks=v1` has no audio.
- The PAT and PMT are rewritten to list exactly the chosen streams. Every other table (SDT, EIT, NIT, TDT) and
  every CA stream is left out.
- The continuity counters of the delivered streams are the input's, so a player sees a continuous stream.
- A PCR that sits on a stream that is not selected keeps flowing as packets with a PCR and no payload, so the clock
  survives. An audio-only selection of a programme with the PCR on the video PID therefore shows the video PID
  with those packets only.

### A selection that matches nothing

A selector that matches no stream (`a9` on a programme with two audio streams) is not an error. The viewer gets the
PAT and the PMT of an empty programme and no media: HTTP answers `200`, an SRT caller is connected and receives only
those tables. This keeps a selection valid while a programme briefly loses a stream; the stream comes back in the
viewer's PMT when it returns.

### A malformed selection

A malformed value is refused, never ignored: a player that asks for one audio stream must not get all of them.
Malformed means a letter other than `v`, `a`, `l` or `t`, a selector without a number, the number 0, a language
that is not three letters, or more than 16 selectors (`tracks=a0`, `tracks=x1`, `alang=nl`). HTTP and RTSP answer `400`,
SRT refuses the caller during the handshake (see below), RTMP answers with an error status.

## Where it works

| Where | How to ask | Notes |
| --- | --- | --- |
| HTTP-TS | `?tracks=` and `?alang=` on the play URL | The connection is filtered continuously. |
| HLS with TS segments | on the playlist URL | The playlist keeps the query on every segment and low-latency part URI, so the selection travels along. Segment lengths are the filtered ones. |
| DVR catch-up | on the `/dvr/{stream}/...` playlist and segments | Also when the archive is relayed from another server (a `dvr.sync` proxy or the cluster fallback): the relayed segment is read whole (at most 64 MiB) and filtered here. |
| Embeddable player | on `/embed/{stream}` | Passed on to every media request. |
| SRT listener output | in the caller's stream id | See [SRT](#srt). Each caller chooses for itself. |
| RTSP play | `?tracks=` and `?alang=` on the `rtsp://` URL | The SDP describes exactly the named tracks RTSP can carry (the first video stream, AAC and Opus audio). A selection that names none of those gets `404`. See [rtsp.md](rtsp.md#playback-the-rtsp-output). |

A selection is part of the URL, so a CDN caches one copy per selection.

## Where it is refused

Everything that cannot be filtered per viewer refuses a selection instead of delivering every stream:

- **RTMP play**: a player that asks for `tracks` or `alang` (or sends a malformed value) gets an `onStatus` error
  and no stream. RTMP carries one video and one audio track from a conversion that every player shares. Use HTTP-TS,
  HLS, RTSP or SRT for a selection.
- **HLS with fMP4 segments and DASH**: `400`.
- **Encrypted output**: HLS with `encryption` and an archive with `encryption`: `400`.
- **The archive's other forms** (`timeshift_*.ts`, `archive-*.ts`, MP4, DASH): `400`.
- **SRT caller outputs** (gammity calls a remote listener): there is no viewer to ask. Use the output's `filter` to
  choose what the remote side gets.

## SRT

SRT has no URL, so an SRT listener output reads the selection from the stream id the caller sends. Two forms are
accepted:

- **The SRT access control syntax**: `#!::r=news,tracks=v1a2,alang=nld`. `tracks` and `alang` are fields next to
  the usual ones (`r`, `u`, `s`, `m`, ...), which keep their meaning for the access policy
  ([auth-backend.md](auth-backend.md#srt-stream-ids)). Because `,` separates the fields, a comma inside a value
  continues it: `#!::r=news,tracks=v1,a2,alang=nld,eng` is `tracks=v1a2` with `alang=nld,eng`.
- **A query string**: `tracks=v1a2&alang=nld`, either as the whole stream id or after a `?`
  (`news?tracks=v1a2`). Values may be percent-encoded.

The keys are lower case (`tracks`, `alang`). When a key is given twice, the first one counts. Any other stream id is
not a selection and the caller gets the whole programme, as before.

- A malformed selection is refused **during the handshake** with SRT reject code `1400` (bad request); the caller
  sees the connection refused and gammity logs the reason (at most one warning per 10 seconds, since some
  callers, `srt-live-transmit` among them, retry a refused connection many times a second). The caller never
  receives data.
- A caller with a selection gets its own filter: the PAT and PMT are rewritten for it and the continuity counters
  stay continuous. Its media starts with the next PAT and PMT of the stream (they repeat several times a second).
  Callers without a selection share the output's packets as before, at no extra cost.
- The session list shows the selection of every caller (as `tracks` and `alang` next to the stream id).
- A caller that is refused for its selection counts as a refused caller of the output.

## Examples

HTTP-TS with curl, then a look at what arrived:

```sh
curl -s 'https://tv.example.net/play/news?tracks=v1a2' --max-time 10 -o news.ts
ffprobe -hide_banner news.ts
```

HLS with ffprobe (the selection travels with the segment URIs):

```sh
ffprobe -hide_banner 'https://tv.example.net/hls/news/index.m3u8?tracks=v1&alang=nld'
```

SRT with ffprobe or ffmpeg. Put the stream id in single quotes. In a URL the access control form is the easiest,
because a `&` inside the stream id would end the `streamid` parameter (write it as `%26` if you use the query form):

```sh
ffprobe -hide_banner 'srt://tv.example.net:9001?streamid=#!::r=news,tracks=v1a2'
ffmpeg -i 'srt://tv.example.net:9001?streamid=tracks=a2%26alang=eng' -c copy -f mpegts audio.ts
```

SRT with `srt-live-transmit`, written to a file:

```sh
srt-live-transmit 'srt://tv.example.net:9001?streamid=#!::r=news,tracks=v1,a1' file://con > news.ts
```

The embeddable player with the second audio stream:

```html
<iframe src="https://tv.example.net/embed/news?tracks=v1a2" allow="autoplay; fullscreen"
        style="border:0;width:100%;aspect-ratio:16/9"></iframe>
```
