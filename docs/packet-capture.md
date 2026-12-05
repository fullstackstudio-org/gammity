# Packet captures of a stream

A packet capture records what one **input** of a stream receives or one **output** sends, for a chosen time, into a
file that can be downloaded: a **pcap** file for Wireshark, `tcpdump` and TSDuck, or a plain **`.ts`** file. It is the
answer to "send me a piece of what you get" without logging in to the server and running `tcpdump` there.

(Looking for webcams and capture cards? Those are [capture devices](capture.md). A quick `.ts` of a stream without
the asynchronous machinery is `GET /streams/{id}/capture`, see [the API](api.md#capture).)

## What a capture holds

| The input or output is | A pcap file holds | `.ts` holds |
|---|---|---|
| `udp` (UDP or RTP) | The **real datagrams**, as the input received them or the output sent them (the RTP header included), each with its capture time and the destination address and port. | The TS bytes only (the RTP header is not part of it). |
| SRT, HTTP, HLS, RTMP, RTSP, DVB, `stream`, `file`, ... | The TS **as gammity sees it**, cut in datagrams of up to 7 TS packets inside synthetic UDP/IP frames (documentation addresses `192.0.2.1` to `233.252.0.1`, port 5000), timed by the moment gammity handled each chunk. Wireshark, `tcpdump` and TSDuck read these like a UDP stream. | The TS bytes only. |

Two details of the UDP input: the **source address** of a received datagram is not recorded (gammity does not read it
from the socket, only a source-specific multicast setting names it, without a port), so it shows as `192.0.2.1:50000`;
the destination is the group (or address) and port the input listens on. An input capture records what the input
receives *before* the stream processes it (descrambling, PID filters, PNR selection); an output capture records what
that output takes from the stream, *after* the processing.

A capture of a non-UDP output shows what gammity hands to the output, not the bytes on its wire (HLS segments, SRT
packets, ...). That is deliberate: it is the TS you can analyse.

## Which outputs can be captured

Every output that runs can be captured. What the capture holds, per kind:

| Output | What a capture records |
|---|---|
| `udp` (UDP or RTP) | The real datagrams as sent (pcap), or their TS (`.ts`). |
| `srt` (caller or listener), `rist`, `rtmp` (push and play), `rtsp`, `webrtc`, `http_push`, `modulator` | The TS the output takes from the stream, before it is packed for its protocol (SRT packets, FLV tags, RTP, ...). |
| `http_ts` | The TS the output serves, through the output's own `filter`, recorded **once for the output**, not per viewer. It records **whether or not anybody watches**: with no viewer it records what a viewer would get. Subtitle PIDs added with `subtitles.insert` are in it, as viewers get them. A viewer's own track selection (`?tracks=`) and the PAT/PMT a new viewer gets first are not in it. |
| `hls`, `dash` | The TS the output segments, all the time (the segments, playlists and manifests are not in it; for fMP4 and DASH it is the TS before it is packed into fragments). An `on_demand` output that is idle records nothing until a player asks for it. |
| `icecast` | The TS the audio is taken from. |
| `preview` | The TS the pictures are taken from, while previews can be made. |

A `link` output runs no task of its own (the API serves its peers): a capture of it is `409 output_not_running`.

## Limits

A capture never disturbs the stream. It is a copy through a bounded queue: when the disk cannot keep up, the capture drops
records (counted in `dropped`) and the stream carries on. Per server:

| Limit | Value |
|---|---|
| Captures at the same time | 3 (`429 rate_limited`) |
| Length of one capture | 1 to 600 s, default 30 s |
| Size of one file | 1 to 1024 MiB, default 128 MiB; the capture ends with `ended_by: "size"` and the file never exceeds it |
| Disk for all captures together | 4 GiB, running captures counted with the size they may still grow to (`409 capture_disk_full`) |
| How long a finished capture is kept | 24 hours, then it is removed (a janitor runs every ten minutes) |

A capture only taps a source that runs: a standby input that is not receiving is `409 input_not_running` (a capture
never opens a socket, tunes a frontend or widens PID filters). Captures of an unfinished server (it stopped
meanwhile) are marked `failed` and removed with the others after a day.

The files are in `<data_dir>/captures` (default `data/captures` next to the config file) as `<id>.pcap` or `<id>.ts` and
a small `<id>.json` record, readable only by the server's user. The id is
`<stream>-<input|output>-<id of the input or output>-<UTC time>`.

## The dashboard

On the **Inputs** and **Outputs** tab of a stream, **Capture...** next to **Add input** or **Add output** (operators and
administrators). The dialog asks which input or output (the input on air is preselected), how long (10 s to 10 min) and
what to record (**Packets (pcap)** or **Transport stream (.ts)**) and says what that gives for this kind. Under the list
a **Captures** section shows the captures of that side of the stream with their state, size, number of datagrams and
time, **Download**, **Stop** (while recording) and **Delete**; it refreshes while one records. The browser downloads
through the page, so for a file of hundreds of MiB use the command line.

## The command line

```sh
gammity capture start news --input udp --seconds 30 -o news.pcap      # record, wait, download
gammity capture start news --output srt --format ts --wait            # record a .ts and wait for the result
gammity capture list
gammity capture download news-input-udp-20261203T101500Z -o news.pcap
gammity capture stop <id>
gammity capture delete <id>
```

Every command takes `-c <config>` (the first api listener of that file), `--url` and `--token` (or `GAMMITY_TOKEN`);
the token needs the operator role. `start` without `--wait` or `-o` returns at once and prints the download command.
`-o` refuses to overwrite a file without `--force`.

## The API

| Request | Role | What it does |
|---|---|---|
| `POST /api/v1/captures` | operator | Starts a capture: `{ "stream", "side": "input"\|"output", "target": <id>, "format": "pcap"\|"ts", "seconds", "max_mb" }` (the last three optional). Answers the record. Audited as `capture.start`. |
| `GET /api/v1/captures` | any role | The records, newest first, with `max_running`, `max_seconds`, `max_total_bytes`, `used_bytes` and `retention_hours`. |
| `GET /api/v1/captures/{id}` | any role | One record. |
| `GET /api/v1/captures/{id}/download` | operator | The file (`application/vnd.tcpdump.pcap` or `video/mp2t`, `Content-Disposition: attachment`); a running capture gives what is written so far. Audited as `capture.download`. |
| `POST /api/v1/captures/{id}/stop` | operator | Ends a running capture; the file keeps what was recorded. Audited as `capture.stop`. |
| `DELETE /api/v1/captures/{id}` | operator | Stops it if it runs and removes the files. Audited as `capture.delete`. |

The record has `state` (`running`, `done`, `stopped`, `failed`), `ended_by` (`time`, `size`, `stopped`, `error`),
`content` (`udp`, `ts_in_udp`, `ts`), `size_bytes`, `records` (datagrams in a pcap file, TS packets in a `.ts`),
`dropped`, `file_name`, `by` (who started it) and the times. Errors: `400 bad_request` (a limit), `404
stream_not_found`, `input_not_found`, `output_not_found`, `capture_not_found`, `409 stream_not_running`,
`input_not_running`, `output_not_running`, `capture_disk_full`, `429 rate_limited`.

## Replaying a capture

A pcap file made here (or by anybody) plays back as an input: see [pcap.md](pcap.md). The TS tools of
[ts-tools.md](ts-tools.md) repair and retime the `.ts` files.
