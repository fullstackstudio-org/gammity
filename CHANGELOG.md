# Changelog

All notable changes to gammity are documented in this file. The format is based on
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and gammity follows
[Semantic Versioning](https://semver.org/spec/v2.0.0.html). The release procedure is described in
[docs/releasing.md](docs/releasing.md).

## [Unreleased]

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
