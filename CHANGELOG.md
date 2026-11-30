# Changelog

All notable changes to gammity are documented in this file. The format is based on
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and gammity follows
[Semantic Versioning](https://semver.org/spec/v2.0.0.html). The release procedure is described in
[docs/releasing.md](docs/releasing.md).

## [Unreleased]

### Added

- Alert routing: one event pipeline with several sinks. New exporter types `slack` (an incoming webhook URL as a
  secret; Mattermost and Discord's Slack-compatible endpoint work as well) and `telegram` (`bot_token` as a secret,
  `chat_id`; Bot API `sendMessage`, a `429` answer is waited out as Telegram asks). The `webhook` exporter and the new ones share
  `events`, `errors_threshold`, `timeout_s`, `retries`, `queue` and the new `cooldown_s` (minimum seconds between
  two events of one kind for one stream) and `template`: text with `{{field}}` placeholders (`event`, `stream`,
  `stream_name`, `input`, `from`, `reason`, `value`, `time`, `host`, `version`, `url`; values are JSON-escaped
  where the body is JSON, an unknown field is a validation error). The webhook also gets `content_type`, and
  `monitoring.dashboard_url` makes `{{url}}` a link to the stream. The events `rtmp_publish_start` and
  `rtmp_publish_end` can be sent (only when listed in `events`). `POST /monitoring/exporters/{id}/test` sends a
  clearly marked test message through one exporter and returns the delivery result, `GET /monitoring` shows what
  each exporter delivered, and Settings, Monitoring has a status table with a *Send test* button. Webhook requests
  are unchanged for existing configs. Secrets (the Slack URL, the bot token) are hidden in the API and the
  dashboard and never logged or shown in error messages. See docs/alerts.md.
- E-mail alerts: an exporter of type `email` submits plain-text mail to an SMTP server (`host`, `port`, `tls`:
  `starttls` (default, port 587; a server without `STARTTLS` is an error, never a clear text fallback), `tls`
  (implicit, 465) or `none` (flagged); `username` and `password` for `AUTH PLAIN` or `LOGIN`; `from`, `to[]`,
  `subject` and `template`). Server certificates and names are verified. Events within 10 seconds are combined into
  one message (the subject of the first, a line per event); messages have a `Date`, a `Message-ID`, UTF-8 encoded
  headers and cannot be given extra headers by event text. It uses the `lettre` crate with rustls on the `ring`
  provider (no OpenSSL, native-tls or aws-lc). See docs/alerts.md.

## [0.2.0] - 2026-11-29

### Added

- RTMP ingest: OBS, encoders and ffmpeg publish H.264 or H.265 (enhanced RTMP) with AAC to gammity. A new top-level
  `rtmp` section starts one RTMP server (`listeners`, optionally RTMPS with `tls`; `app`, default `live`; connection
  limits), and an input `{ "type": "rtmp", "mode": "listener", "name": ..., "key": ... }` receives what is published
  to `rtmp://host/live/<name>?key=<key>` (OBS: server `rtmp://host/live`, stream key `<name>?key=<key>`) and turns it
  into a transport stream for every output. The stream key is a secret compared in constant time; publishers can
  also be checked by `allow`/`deny` and access backends (`inputs[].publish`, `auth.publish`, protocol
  `rtmp_publish`, with `token`, `user` and `password` from the stream key's query). One publisher per name; a
  publisher that sends faster than real time is paced and dropped to the newest keyframe after 5 s of backlog.
  `GET /rtmp` and `DELETE /rtmp/publishers/{id}`, the events `rtmp_publish_start` and `rtmp_publish_end`, the metric
  `gammity_rtmp_publishers`, and an RTMP panel on the stream's Inputs tab (server URL and stream key to copy, the
  connected publisher) and an "RTMP server" settings page in the dashboard. A changed `rtmp` section restarts only
  the RTMP server. See docs/rtmp.md.
- On-demand HLS and DASH outputs: `on_demand: true` (with `idle_s`, default 120) on an `hls` or `dash` output
  runs the segmenter only while somebody watches. It holds no segments until the first request; that request
  waits (at most `2 * segment_s + 5` seconds, concurrent requests share the wait) for the first segments, and
  after `idle_s` without a request every segment is freed. A restart keeps the media sequence increasing and
  starts a new discontinuity (new period in fMP4 and DASH, same `availabilityStartTime`). The output shows
  `idle` while it is stopped. The default stays `false`; `gammity import` now creates `on_demand: true` HLS
  outputs for Astra's `http_play_hls`, which is meant for occasional viewers. See docs/operations.md.

### Changed

- The `no_data` failover condition no longer fires on a one second stall of a network input. The window is now
  configurable (`settings.failover.no_data_after_ms` and `streams[].backup.no_data_after_ms`, 200 to 30000 ms,
  applied live) and defaults to 2000 ms for `http`, `hls`, `srt` and `rtsp` inputs and 1000 ms for `udp`, `dvb`,
  `file`, `image` and `stream` inputs; an explicit value applies to all inputs. On HTTP sources this removes
  most of the "input unavailable cause=no_data" blips that recovered within a fraction of a second.
- Backup inputs are cold by default and silent while they are not on air. `warm_on_degraded` now defaults to
  `false`: a backup is started only when the input on air is really failing (`start_delay_s`), not for a short
  blip or a burst of continuity errors; set `warm_on_degraded: true` or `warm_standby: true` to keep the old
  behaviour. An input that is not on air no longer logs its own health or reconnects above debug level (no
  "input unavailable/available", no "lost, retrying" lines for UDP, HTTP, HLS, SRT or RTSP sources); the API,
  dashboard and metrics still show it. An input on air that keeps failing to reconnect logs the first loss
  and then one "still retrying" line per minute instead of every attempt.

### Fixed

- Idle SRT listeners no longer burn CPU. libsrt's receive worker (one `SRT:RcvQ:w` thread per bound port)
  read with a blocking `recvmsg` and a 100 µs receive timeout, so on Linux it woke up every kernel tick: with
  92 SRT listener outputs and no receivers that was about 40,000 wake-ups per second and more than half a
  core. The vendored libsrt is patched so that a multiplexer without connected or connecting sockets waits in
  `poll()` until a packet or a wake-up arrives (at most 1 s); connected sockets keep the upstream timing.
  The same 92 idle listeners now cost 92 wake-ups per second and no measurable CPU.

## [0.1.1] - 2026-11-29

### Added

- `gammity service install | uninstall | status`: installs the running binary as the systemd service
  `gammity` in one command (binary, system user, config directory, starter config with a generated admin
  password, unit file, socket buffer sysctl, enable and start), safe to run again. `uninstall` removes the unit;
  `--purge` also removes config, data, binary and user. `status` exits 0 when the service is active, 3 when not.
- One-line installer: `curl -fsSL https://gammity.com/install.sh | sh` downloads the latest release for x86_64
  or aarch64, checks it against `SHA256SUMS` (and the minisign signature when `minisign` is installed), installs
  the binary and, after asking (default yes), runs `gammity service install`. Running it again upgrades. The
  script is `packaging/install.sh` and is checked with shellcheck in CI.

## [0.1.0] - 2026-11-29

The first release. gammity receives MPEG-TS from network sources and DVB tuners, processes it and sends it
out again, from one static Linux binary with an embedded dashboard and one JSON config file.

### Added

- Inputs: UDP and multicast (with source-specific multicast), HTTP-TS, HLS, SRT (caller and listener), RTSP,
  files, DVB tuners (satellite, terrestrial, cable, with scanning), still images as a "no signal" slate, and
  other gammity streams.
- Outputs: UDP and multicast with a paced sender, HTTP-TS, HLS, DASH, SRT, a preview for the dashboard and DVB
  modulators (experimental).
- Failover between inputs, passive or active, with seamless switches: the backup is warmed up first and takes
  over on a keyframe with continuous timestamps. A degraded input (continuity errors, low bitrate) starts its
  backup early.
- Processing: PID filtering and remapping, service selection, a multiplexer that builds an MPTS
  from several streams, and a TS analyzer (continuity, PCR, PSI/SI, bitrates) per stream.
- Conditional access: BISS descrambling and scrambling, newcamd softcams, and a DVB Simulcrypt head-end. All
  of it is off unless the config turns it on.
- Subtitles: teletext and CEA-608 as WebVTT in HLS and DASH, DVB bitmap subtitles as text through OCR
  (`gammity models fetch`), TTML in DASH, SRT downloads, and teletext or DVB subtitle PIDs inserted into TS
  outputs.
- SCTE-35: cue pass-through, HLS `EXT-X-DATERANGE` and `EXT-X-CUE-OUT`/`-IN` markers, DASH `EventStream`, and
  manual ad breaks behind `settings.manual_ad_breaks`.
- Quality monitoring with ffmpeg: black or frozen picture, silence and EBU R128 loudness.
- EPG from XMLTV sources and DVB EIT, served as XMLTV and inserted into TS outputs.
- Access control: users with roles, API tokens, signed play URLs, packages, IP networks and HTTP or middleware
  backends.
- Per-session viewing statistics in daily files, with a Statistics tab, an API and a CSV export.
- Monitoring: Prometheus `/metrics`, webhooks, InfluxDB and Zabbix.
- The dashboard: streams, multiplexes, adapters, sessions, logs and every setting, editable in place while
  streams run. Saving a change restarts only what it affects, and the review dialog says beforehand what will
  restart. Lists have bulk actions.
- `gammity import astra` converts a Cesbo Astra config (JSON or Lua) and reports what it could not map; the
  same import is under Settings > Tools in the dashboard.
- `gammity update` installs a newer release from GitHub after checking its minisign signature and checksum,
  and `gammity update --rollback` puts the previous binary back.
