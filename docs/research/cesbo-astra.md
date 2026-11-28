# Research: Cesbo Astra (November 2026)

Sources: [astra.cesbo.com](https://astra.cesbo.com/en/), [llms-full.txt](https://astra.cesbo.com/llms-full.txt),
[streams](https://astra.cesbo.com/en/streams/), [changelog](https://astra.cesbo.com/en/changelog/),
[SRT input](https://astra.cesbo.com/en/receiving/srt/), [remap](https://astra.cesbo.com/en/streams/processing/remap/),
[CC errors](https://astra.cesbo.com/en/troubleshooting/stream/cc-error/).

Astra is a Linux application (one binary, Lua inside, closed source, licence with an online check) that works at
the **MPEG-TS level**: no transcoding, but demux/remux, PID editing, descrambling and monitoring.

## Inputs
Address format: `scheme://...#option1&option2=value`.

| Type | Address | Important options |
|---|---|---|
| UDP/RTP (multicast/unicast) | `udp://[iface@]addr[:port]` (default 1234) | `src` (IGMPv3 SSM), `sync`, `renew`, `socket_size`, `pnr` |
| HTTP(S) MPEG-TS | `http://…` | user-agent, timeouts, `referrer` |
| HLS | `http://….m3u8` | bandwidth choice (variant), segment timeouts |
| SRT caller | `srt://addr:port` | `latency` (120 ms), `passphrase`, `pbkeylen`, `streamid`, `timeout` (5 s), `packetfilter` (FEC), `oheadbw` |
| SRT listener | `srt://[iface]@:port` | same (no streamid) |
| RTSP | `rtsp://…` | interleaved TCP, user-agent |
| File | `file://…` | looping |
| DVB-S/S2/T/T2/C, ATSC, ISDB-T | `dvb://<adapter-id>` | tuning, LNB/DiSEqC, BISS, CI/CAM, T2-MI, SAT>IP |

## Redundancy (per stream, multiple inputs)
- **Active backup** (default): switch on failure, keep analysing the primary input, return after `return_delay`.
  All down → keep streaming the last input (variant: stop streaming then).
- **Passive**: switch and stop the previous one; after the last one go back to the first.
- **Disabled**: manual only, via UI/API.
- Delays: initial delay (UDP/SRT 5 s, HTTP/HLS/RTSP 10 s, DVB 120 s), start delay 5 s, return delay.
- Make the PID remap equal on all inputs so the switch is seamless.

## Processing
SPTS (one program) or MPTS (several). Demux on `pnr`, PID filter, PID remap (32–8190), service name/provider
(SDT), keep PMT/SDT versions up to date, build an MPTS with NIT/SDT/LCN/EPG, EPG export, CBR with null packets,
descrambling (BISS, newcamd softcam, DVB-CI), Simulcrypt encryption (ECMG/EMMG). **No transcoding, no DVR.**

## Outputs
- UDP/RTP multicast: `ttl` (32), `cbr`, `sap`, `join`, `reload=HHMM`, `ts_size=204`, localaddr.
- HTTP MPEG-TS and HLS (segment 3 s, playlist of 4 segments, named by PCR hash or sequence number) via "HTTP Play"
  with M3U playlist, categories, logos.
- SRT caller/listener (`streamid`, `statsout`).
- DVB modulators (HiDes, RESI, TBS).
- Mosaic/screenshots in the dashboard. **No DASH** found.

## Access
Users (roles: control / observer / stream only), IP allow/deny (CIDR), securetoken, external
auth backend (HTTP), middleware (Ministra, Smarty, IPTVPortal), session list with close, rate limit on login,
`trusted_proxies` for X-Forwarded-For.

## Monitoring
Per stream: onair, bitrate, packets, CC, PES, scrambled and PCR errors. PSI analyzer (PAT/PMT/CAT/NIT/SDT/EIT
with descriptors). Adapter status (signal/SNR/BER/UNC). Logs (ring buffer 2000, file, syslog). Export to
InfluxDB/Grafana/Zabbix. No Prometheus or webhooks found.

## Config and API
- One JSON file (`-c`): `settings`, `users`, `auth`, `log`, `dvb_tune` (adapters), `make_stream` (streams),
  `softcam`, `cas`, `categories`, `servers`.
- Changes via UI/API are written to the file ~1 s later; per stream only that stream restarts.
- API: `POST /control/ {"cmd": …}` and `GET /api/<cmd>/<id>`; WebSocket for live events.
  Commands include `set-stream`, `toggle-stream`, `restart-stream`, `set-stream-input`, `stream-status`,
  `sessions`, `close-session`, `set-auth`, `restart`.

## What we want to do differently/extra (gammity)
- Rust, open own codebase, config **fully** declarative in JSON (the file is the source of truth, hot reload).
- Outputs that Astra does not have: **DASH**, **JPEG preview** as its own output.
- **EPG from XMLTV** (local file or URL) injected per stream as EIT.
- DVB later: the input trait must leave room for that.
