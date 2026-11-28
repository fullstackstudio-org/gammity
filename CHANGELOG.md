# Changelog

All notable changes to gammity are documented in this file. The format is based on
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and gammity follows
[Semantic Versioning](https://semver.org/spec/v2.0.0.html). The release procedure is described in
[docs/releasing.md](docs/releasing.md).

## [Unreleased]

- Per-session viewing statistics: every finished HTTP-TS, HLS, DASH or SRT session is recorded (stream, user, package, address, player, duration, bytes, why it ended) in daily files under `data_dir/sessions/`, with a Statistics tab on the Sessions page, `/api/v1/stats/*` endpoints, a CSV export, `session_start`/`session_end` webhook events, an InfluxDB `gammity_session` measurement and Prometheus counters. See docs/statistics.md.
