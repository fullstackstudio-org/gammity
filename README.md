<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="docs/brand/gammity-lockup-dark.svg">
    <img src="docs/brand/gammity-lockup.svg" alt="gammity" height="56">
  </picture>
</p>

# gammity

**The open-source TV headend.**

Bring channels in from DVB and IP, clean, transcode and record them, and deliver every one over
the protocol each viewer needs. One static binary written in Rust, one JSON file, a realtime
dashboard built in. Linux is the target platform.

## Status

Install the latest release as a systemd service on Linux (x86_64 or aarch64):

```sh
curl -fsSL https://gammity.com/install.sh | sh
```

The first release is 0.1.0. It runs 93 production channels on a test server; DVB tuners, CAMs and
modulators still need checking on real hardware. See [CHANGELOG.md](CHANGELOG.md) for what it does.

## Building

Requirements: a recent stable Rust toolchain (installed automatically by `rustup` from
`rust-toolchain.toml`) and Node.js 24 for the web UI.

```sh
# Web UI (embedded into the binary; optional for a plain `cargo build`)
cd ui && npm ci && npm run build && cd ..

# Binary
cargo build --release -p gammity
```

`cargo build` never calls npm. When `ui/dist` has not been built, a small placeholder page is
embedded instead.

Run it with the example configuration (it listens on `127.0.0.1:8000` only) and open
<http://127.0.0.1:8000>:

```sh
cargo run -p gammity -- run -c examples/minimal.json
```

A config without `http.listeners`, and the one `gammity init` writes, listens on all interfaces
(`0.0.0.0:8000`); a config without users gets the account `admin` / `gammity`, which must choose a new password at
the first login, and every start warns loudly while that password is unchanged on a reachable listener.

Other useful commands:

```sh
cargo fmt --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
cargo deny check          # licences and advisories
```

Coming from Cesbo Astra? `gammity import astra /etc/astra/astra.conf -o gammity.json` converts
the config and reports what it could not map ([docs/import.md](docs/import.md)).

For UI development run `npm run dev` in `ui/`; the dev server proxies `/api` to
`127.0.0.1:8000`.

## Updating

`gammity update --check` reports whether a newer release exists; `sudo gammity update` downloads it, verifies the
minisign signature (release key in [`packaging/minisign.pub`](packaging/minisign.pub)) and the checksum, and
replaces the binary atomically (`gammity update --rollback` undoes it). The dashboard shows a notice when an
update is available; it never installs anything itself and can be turned off with `settings.update_check:
false`. See [docs/operations.md](docs/operations.md#updating).

## Conditional access

gammity can descramble (BISS, newcamd softcams) and scramble (BISS outputs, DVB Simulcrypt on streams and
multiplex services); every function is off unless the config turns it on. Only descramble content you hold the
rights to or have the provider's permission for; sharing control words or cards is prohibited in many countries.
gammity ships no keys, card data or server addresses, and you are responsible for lawful use. See
[docs/cas.md](docs/cas.md).

## Documentation

- [docs/quick-start](docs/quick-start/README.md): install, the dashboard, a first stream, media addresses, updating, the service, backup, hardware requirements and the host tuning script (`packaging/tune.sh`).
- [docs/api.md](docs/api.md): the REST and WebSocket API.
- [docs/tls.md](docs/tls.md): TLS certificates for the listeners: upload, Let's Encrypt (built in, or with certbot), renewal, the expiry alert and lock-out protection of listener changes.
- [docs/letsencrypt.md](docs/letsencrypt.md): the built-in Let's Encrypt (ACME) client: one button, automatic renewal, the HTTP-01 challenge, backoff and rate limits.
- [docs/dashboard.md](docs/dashboard.md): the dashboard: navigation and names, the overview, the streams list, the new stream wizard, the stream page, DVB, settings.
- [docs/dvb.md](docs/dvb.md): receiving from DVB tuners (satellite, terrestrial, cable): configuration, scanning, running without root, troubleshooting.
- [docs/capture.md](docs/capture.md): webcams, HDMI capture sticks and sound cards (V4L2 and ALSA) as inputs: configuration, the device picker, hot-plug, status, permissions (`scripts/capture-loopback-e2e.sh` is an opt-in loopback test). `scripts/capture-loopback-e2e.sh` is an opt-in loopback test (`v4l2loopback`, `snd-aloop`).
- [docs/packet-capture.md](docs/packet-capture.md): recording what an input receives or an output sends, as a pcap (real UDP datagrams, or the TS in synthetic UDP/IP) or `.ts` file: dashboard, `gammity capture`, API, limits.
- [docs/pcap.md](docs/pcap.md): replaying a pcap or pcapng recording as an input: the flow, RTP, pacing on the capture timestamps, looping.
- [docs/ts-tools.md](docs/ts-tools.md): `gammity ts fix|resync|retime`: repair and retime transport stream files.
- [docs/cas.md](docs/cas.md): conditional access: BISS, softcam (newcamd) descrambling, BISS output
  scrambling and the DVB Simulcrypt head-end.
- [docs/hooks.md](docs/hooks.md): hooks: your own HTTP endpoints (or, insecurely, local scripts) that give an input or a push output its address and credentials, vet config changes, deliver an EPG that is not XMLTV, receive every viewer session, or provide a provider's channel list; signed requests, status and metrics. Pages: [input.resolve](docs/hooks-input-resolve.md), [output.resolve](docs/hooks-output-resolve.md), [session.events](docs/hooks-sessions.md), [source.discover and provisioning](docs/hooks-source-discover.md), [stream.metadata](docs/hooks-stream-metadata.md), [input.select](docs/hooks-input-select.md), [scte35.decide](docs/hooks-scte35-decide.md), [play.redirect](docs/hooks-play-redirect.md), [alert.enrich](docs/hooks-alert-enrich.md), [record.done](docs/hooks-record-done.md), [config.changed](docs/hooks-config-changed.md), [config.validate](docs/hooks-config-validate.md), [epg.fetch](docs/hooks-epg.md), [local scripts](docs/hooks-scripts.md).
- [docs/auth-backend.md](docs/auth-backend.md): access control: the IP allow list (addresses, networks, ranges), static tokens and users, and an HTTP backend that answers with a status.
- [docs/viewer-tokens.md](docs/viewer-tokens.md): signed, expiring viewer tokens (JWT, HS256 or Ed25519) checked offline, key rotation, and the per-viewer concurrent stream limit.
- [docs/modulators.md](docs/modulators.md): DVB modulator outputs (experimental).
- [docs/epg.md](docs/epg.md): the program guide.
- [docs/pid-selectors.md](docs/pid-selectors.md): PID selectors (`audio:aac:nld`, `video#0`) for `drop_pids`, `keep_pids` and `pid_map`, and the global SDT provider.
- [docs/track-selection.md](docs/track-selection.md): per-viewer track selection (`tracks`, `alang`) on HTTP-TS, HLS, DVR, the player page and SRT.
- [docs/rist.md](docs/rist.md): RIST inputs and outputs (librist): simple, main and advanced profile, PSK encryption, bonding and redundant paths, link statistics.
- [docs/srt-shared-port.md](docs/srt-shared-port.md): many SRT outputs on one UDP port (default 8891); callers pick the stream by stream id.
- [docs/subtitles.md](docs/subtitles.md): teletext, CEA-608 and (with OCR) DVB subtitles as WebVTT, TTML and SRT in HLS and DASH outputs; teletext or DVB subtitle PIDs inserted into TS outputs.
- [docs/scte35.md](docs/scte35.md): SCTE-35 ad cues: pass-through, HLS and DASH markers, manual insertion.
- [docs/tr101290.md](docs/tr101290.md): the ETSI TR 101 290 report (priority 1, 2 and 3 indicators) per input and
  outgoing stream, in the dashboard, the API, Prometheus metrics and alerts.
- [docs/multiplex.md](docs/multiplex.md): multiplexes.
- [docs/quality.md](docs/quality.md): picture and audio quality monitoring per stream (black and frozen picture,
  silence, EBU R128 loudness) with events, metrics and alerts; needs ffmpeg.
- [docs/operations.md](docs/operations.md): installing and updating, TLS, metrics, playlists, "no signal" slates, radio, the mosaic, several servers in one dashboard, logging.
- [docs/astra-migration.md](docs/astra-migration.md): moving from Cesbo Astra: concepts, config options and API commands mapped to gammity.
- [docs/import.md](docs/import.md): converting an Astra config (JSON or Lua) with `gammity import astra` or Config > Import, and what is mapped or reported.
- [docs/testing.md](docs/testing.md): tests and the manual checks per release.
- [docs/releasing.md](docs/releasing.md): cutting a release (changelog, tag, signing).
- [CHANGELOG.md](CHANGELOG.md): what changed per release.

## License

Licensed under either of

- Apache License, Version 2.0 ([LICENSE-APACHE](LICENSE-APACHE))
- MIT license ([LICENSE-MIT](LICENSE-MIT))

at your option.

Unless you explicitly state otherwise, any contribution intentionally submitted for inclusion in
this project by you, as defined in the Apache-2.0 license, shall be dual licensed as above,
without any additional terms or conditions.
