# Changelog

All notable changes to gammity are documented in this file. The format is based on
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and gammity follows
[Semantic Versioning](https://semver.org/spec/v2.0.0.html). The release procedure is described in
[docs/releasing.md](docs/releasing.md).

## [Unreleased]

- Streams can now be checked for a black or frozen picture, silence and loudness (EBU R128), using ffmpeg
  if it is installed. Problems show up in the dashboard, the logs, `/metrics`, webhooks, InfluxDB and Zabbix.
  Off by default; see docs/quality.md.
