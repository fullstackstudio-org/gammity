# Changelog

All notable changes to gammity are documented in this file. The format is based on
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and gammity follows
[Semantic Versioning](https://semver.org/spec/v2.0.0.html). The release procedure is described in
[docs/releasing.md](docs/releasing.md).

## [Unreleased]

- DVB bitmap subtitles can be read with OCR (models downloaded with `gammity models fetch`, opt-in with `settings.subtitles.ocr`) and offered as text like teletext; subtitle tracks are also offered as TTML (`stpp`) in DASH and as an SRT download, and TS outputs can add teletext or DVB subtitle PIDs re-encoded from another subtitle track (`subtitles.insert`).
- HLS and DASH outputs offer teletext subtitle pages and CEA-608 closed captions as WebVTT subtitle tracks (setting `subtitles`, on by default); DVB bitmap subtitles still pass through untouched, and the dashboard shows the subtitle tracks of a stream.
