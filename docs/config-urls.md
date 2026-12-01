# Input URLs with Astra-style options

Besides the structured fields, an input can carry its settings in its URL, after a `#`, the way Cesbo Astra writes
them. This makes it easy to paste addresses from an Astra config.

```json
{ "id": "main", "type": "http", "url": "http://host.example/live.ts#ua=VLC/3.0&timeout=10&no_reload" }
{ "id": "main", "type": "srt",  "url": "srt://203.0.113.5:9000#passphrase=...&latency=200&streamid=live/a" }
{ "id": "main", "type": "udp",  "url": "udp://eth0@239.1.1.1:1234#src=10.0.0.1&renew=60&socket_size=2097152" }
```

The loader maps the options onto the typed fields before anything else sees the config, so the dashboard, the API
and `gammity check --verbose` show the normalised result:

```sh
gammity check --verbose gammity.json
# a.main: {"id":"main","timeout_s":10,"type":"http","url":"http://host.example/live.ts","user_agent":"VLC/3.0"}
```

## Rules

- Options are `key=value` pairs joined by `&`, or a bare `key` for a flag. Use `%XX` to write a character that is
  special (`&`, `#`, `%`); a `/` needs no escaping.
- **Structured fields win.** When the same setting is also given as a field (`user_agent`, `latency_ms`, `address`, ...)
  with a different value, the field is kept and `check` and the log warn at `streams[n].inputs[m].url`. The warning
  names the field and never prints the value, as it may be a secret.
- **Unknown options are ignored with a warning.** An option that does not exist for that input type is reported the
  same way.
- **A bad value is an error**, for example `timeout=soon`, naming the path and the option.
- `passphrase` stays a secret: it is stored as one, never shown in `Debug` output and hidden by `check --verbose`. For
  a value that must not appear in the file at all, use the `passphrase` field with `${env:NAME}`.
- `http`, `hls` and `rtsp` inputs keep a `url` field (the fragment is removed). `udp` and `srt` inputs have no `url` field in
  the model; for them `url` is a shorthand that is expanded and dropped (it is in the JSON schema as an optional
  string).

## `http` and `hls`

| Option | Field | Notes |
|---|---|---|
| `ua` | `user_agent` | sent as the `User-Agent` header (default `gammity/<version>`) |
| `timeout` | `timeout_s` | seconds without data before the input counts as failed |
| `pnr` | `pnr` | program number to select |
| `no_reload` | none | accepted for Astra configs, with a warning: gammity only restarts inputs whose configuration changed |
| `connect_timeout` | `connect_timeout_s` | `http` only |
| `reconnect_delay` | `reconnect_delay_s` | `http` only |
| `tls_verify` | `tls_verify` | `http` only; `0` or `1` |
| `segment_timeout` | `segment_timeout_s` | `hls` only |

## `rtsp`

`rtsp://[user:pass@]host[:port]/path` (port 554) or `rtsps://` (port 322, TLS, interleaved TCP only). The `url`
field is kept; credentials in the user info are hidden in the API and logs, but prefer the `username` and
`password` fields (`password` may be `${env:NAME}`). See [rtsp.md](rtsp.md).

| Option | Field | Notes |
|---|---|---|
| `ua` | `user_agent` | sent as the `User-Agent` header (default `gammity/<version>`) |
| `tcp` / `udp` | `transport` | RTP interleaved in the RTSP connection (default) or over UDP |
| `transport` | `transport` | `tcp` or `udp` |
| `tracks` | `tracks` | `all`, `video` or `audio` |
| `connect_timeout` | `connect_timeout_s` | seconds |
| `reconnect_delay` | `reconnect_delay_s` | seconds |
| `tls_verify` | `tls_verify` | `rtsps://` only; `0` or `1` |
| `timeout`, `pnr` | `timeout_s`, `pnr` | as above; `timeout` is also the RTSP response timeout |

## `srt`

`srt://host:port` is a caller. `srt://:port` (no host) is a listener, as is `#mode=listener` with a local address to
bind: `srt://0.0.0.0:9000#mode=listener`. IPv6 hosts go in brackets: `srt://[2001:db8::1]:9000`.

| Option | Field | Notes |
|---|---|---|
| `mode` | `mode` | `caller` or `listener` |
| `passphrase` | `passphrase` | 10 to 79 characters |
| `pbkeylen` | `pbkeylen` | 16, 24 or 32 |
| `latency` | `latency_ms` | milliseconds |
| `streamid` | `streamid` | |
| `interface` | `interface` | local interface |
| `connect_timeout` | `connect_timeout_s` | seconds |
| `packetfilter` | `packetfilter` | libsrt packet filter, e.g. `fec,cols:10,rows:5` |
| `statsout` | `statsout_s` | seconds between JSON statistics log lines |
| `timeout`, `pnr` | `timeout_s`, `pnr` | as above |

## `udp`

`udp://[interface@]address:port`. `rtp://` is the same with RTP switched on (unless `rtp` says otherwise). The
address must be an IP address; the port defaults to 1234 when left out. IPv6 addresses go in brackets.

| Option | Field | Notes |
|---|---|---|
| `src` | `source` | source address for source-specific multicast |
| `renew` | `igmp_renew_s` | seconds between IGMP joins |
| `socket_size` | `socket_buffer_kb` | Astra counts bytes, gammity KiB; the value is rounded up to whole KiB |
| `rtp` | `rtp` | `auto`, `1` or `0` |
| `interface` | `interface` | same as the `iface@` part of the address |
| `timeout`, `pnr` | `timeout_s`, `pnr` | as above |
