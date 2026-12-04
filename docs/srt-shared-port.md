# Many SRT streams on one port

Every `srt` output in listener mode used to need a UDP port of its own: ten streams, ten ports, ten firewall rules.
The **shared SRT port** serves them all on one port, as Flussonic does. The caller names the stream it wants in its
SRT stream id, and gammity hands it to that stream's SRT output.

```
srt://tv.example.net:8891?streamid=#!::r=npo1
srt://tv.example.net:8891?streamid=npo2
```

## Setting it up

In the dashboard, a new SRT output listens on the shared port: its **Port** choice says **Shared (8891)** and the
output shows the address a caller opens, with a copy button. Choose **Own port** for a port of its own.

In the config, give the output `"shared": true` and no `port`:

```json
{
  "streams": [
    { "id": "npo1", "outputs": [{ "type": "srt", "id": "srt", "mode": "listener", "shared": true }] },
    { "id": "npo2", "outputs": [{ "type": "srt", "id": "srt", "mode": "listener", "shared": true,
                                  "passphrase": "${env:NPO2_SRT_PASS}", "latency_ms": 300 }] }
  ]
}
```

The port itself is set once, in **Settings, Network, SRT** (`srt` in the config):

| Setting | Default | Meaning |
|---|---|---|
| `srt.port` | `8891` | The UDP port. 8891 sits next to the link's automatic SRT port 8890, so gammity's SRT ports are together; it is not a port other software commonly takes. |
| `srt.interface` | all IPv4 addresses | A name (`eth0`) listens on every address of that interface that `srt.ip_version` asks for, an IP address on that one. |
| `srt.ip_version` | `v4` | With an interface name: `v4`, `v6` (global IPv6 addresses) or `both`. See "IPv6" in [outputs.md](outputs.md#srt-listener-addresses). |
| `srt.link_local` | `false` | With an interface name and IPv6: also bind its `fe80::` address, scoped to the interface. |
| `srt.default_stream` | none | The stream for a caller that names none (no stream id, or one with only `tracks`/`alang`). Without it such callers are refused. |

The listener runs while at least one enabled output is on the shared port. Open the UDP port in the firewall.

## How a caller names the stream

| Stream id | Stream |
|---|---|
| `#!::r=npo1` | `npo1` (the access-control syntax of SRT) |
| `#!::r=npo1,u=box12,a=live,tracks=v1a2` | `npo1`; `u` and `a` name the client as on an own port, `tracks`/`alang` select tracks ([track-selection.md](track-selection.md)) |
| `npo1` | `npo1` |
| `npo1?tracks=v1a2&alang=nld` | `npo1`, with a track selection |
| none, or `tracks=v1a2` | `srt.default_stream`, else refused |

The name is the stream id. Set `streamid` on the output to give it another name (callers then use that name only,
`#!::r=channel-1`). The output of a rendition of a stream transcoded inline answers to the rendition's address
(`npo1~sd`). A name must be unique on the port: validation refuses two outputs with the same one.

## What each output keeps

Everything of an own port applies per output on the shared port:

- **Passphrase**: set on the caller's connection during the handshake, before libsrt reads its key material. A caller
  with the wrong passphrase, or with one while the output has none, is refused by libsrt (bad secret or encryption
  mismatch). One output's passphrase never opens another.
- **Latency** and the bandwidth settings (`maxbw_kbps`, `inputbw_kbps`, `oheadbw`).
- **`max_clients`**: a full output refuses further callers in the handshake (reject code 1402).
- The **`play` policy** (and the stream's), with access backends, the **component filter**, the track selection of the
  stream id, the **sessions** (counted and shown per output) and the statistics.

Not possible on the shared port: `host`, `interface`, `ip_version`, `link_local` and `packetfilter` of the output (the address is the port's; a
packet filter needs a port of its own). Validation says so at the field.

## Refusals

| Reject code | Why |
|---|---|
| 1404 (not found) | The stream id names no output on the port, or names none and there is no `srt.default_stream`. |
| 1400 (bad request) | A malformed `tracks` or `alang` in the stream id. |
| 1402 (overload) | The output's `max_clients` is reached. |
| bad secret / encryption mismatch | The passphrase does not match the output's. |

Callers retry a refused connect many times a second, so refusals are logged as a warning at most once per 10 seconds
(the rest at debug level) and counted: `not_found` in `GET /api/v1/srt`, the output's `rejected` counters.

## Changing the config

The shared listener is bound once. Adding, changing or removing a stream or an SRT output never restarts it and never
touches the callers of other outputs: the table of names is updated while the listener runs. A changed output
restarts on its own (as any output does), so its own callers reconnect, also for a new passphrase or latency. Only a
change of `srt.port`, `srt.interface`, `srt.ip_version` or `srt.link_local` binds the listener again; the outputs stay registered, and callers that
are connected stay connected (new callers use the new port).

## Status

`GET /api/v1/srt` ([api.md](api.md)) shows whether the port runs, its bound addresses, why it is not bound (it retries
every 10 s, and the outputs on it show "shared SRT port not bound" meanwhile), the outputs on it by name with their
callers, and the callers refused for an unknown name.

## Validation

- `shared` needs `mode: "listener"`; `port`, `host`, `interface` and `packetfilter` are errors on a shared output.
- Two outputs with the same name on the port: error.
- The shared port may not be the port of another SRT listener output, of an `srt` input in listener mode or of the
  link (`link.srt_port`), while an output uses it.
- `srt.default_stream` that names no output: warning.
- Outputs with a `port` of their own, and configs without `shared`, are unchanged.

## The link

The shared port has nothing to do with the link's SRT listener (port 8890, signed stream ids, [link.md](link.md)); the
two stay separate. With `link.srt: outputs` a stream is offered over its own SRT output only when that output has a
port of its own: a subscriber could not know the stream id the shared port needs.
