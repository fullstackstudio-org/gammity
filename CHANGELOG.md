# Changelog

All notable changes to gammity are documented in this file. The format is based on
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and gammity follows
[Semantic Versioning](https://semver.org/spec/v2.0.0.html). The release procedure is described in
[docs/releasing.md](docs/releasing.md).

## [Unreleased]

- Manual ad breaks (the "Ad break now" and "Return now" controls and `POST /streams/{id}/scte35`) are off unless `settings.manual_ad_breaks` is turned on.
- SCTE-35 ad cues: cue PIDs pass through every TS output and the multiplexer, the analyzer lists the cues (Analysis tab, `stream.event`, `gammity_scte35_cues_total`), HLS outputs can mark ad breaks with `EXT-X-DATERANGE` or `EXT-X-CUE-OUT`/`-IN` (`ad_markers`) and cut segments at splice points (`split_at_cues`), DASH outputs can carry them as an `EventStream`, and operators can insert a break by hand (`processing.scte35`, `POST /api/v1/streams/{id}/scte35`, a control on the stream page). See docs/scte35.md.
- HLS and DASH outputs offer teletext subtitle pages and CEA-608 closed captions as WebVTT subtitle tracks (setting `subtitles`, on by default); DVB bitmap subtitles still pass through untouched, and the dashboard shows the subtitle tracks of a stream.
- Per-session viewing statistics: every finished HTTP-TS, HLS, DASH or SRT session is recorded (stream, user, package, address, player, duration, bytes, why it ended) in daily files under `data_dir/sessions/`, with a Statistics tab on the Sessions page, `/api/v1/stats/*` endpoints, a CSV export, `session_start`/`session_end` webhook events, an InfluxDB `gammity_session` measurement and Prometheus counters. See docs/statistics.md.
- Streams can now be checked for a black or frozen picture, silence and loudness (EBU R128), using ffmpeg
  if it is installed. Problems show up in the dashboard, the logs, `/metrics`, webhooks, InfluxDB and Zabbix.
  Off by default; see docs/quality.md.
