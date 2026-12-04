# SRT bonding: one stream over several network paths

An SRT connection normally runs over one network path: one local interface, one route, one remote address. When that
path fails, the connection breaks and the stream stops until it is back. **SRT bonding** (libsrt "socket groups")
runs one SRT connection over two or more paths at once, for example over two internet lines or two separate routers.
gammity supports it on `srt` inputs and outputs, as caller and as listener.

There are two modes:

| Mode | What it does | Costs |
|---|---|---|
| `broadcast` | Every packet goes over every path; the receiver keeps the first copy that arrives. A path can fail without a single lost packet. | Bandwidth times the number of paths: two paths for a 10 Mbit/s stream send 20 Mbit/s. |
| `backup` | One path carries the stream (the main path), the others are connected and stand by. When the main path becomes unstable, a standby path takes over; packets that were not confirmed yet are sent again over the new path. | Hardly any extra bandwidth (keepalives on the standby paths). A switch can show a short gap when the main path dies at once and the latency is short. |

Both ends must support bonding. gammity does on both sides. Other software needs libsrt 1.5 built with bonding
(`ENABLE_BONDING`); a listener must also allow groups (`groupconnect=1` in libsrt terms). A peer without bonding
refuses a bonded caller during the handshake: the input or output then fails with *handshake failed on every path
(does the peer support SRT bonding?)*. The `srt-live-transmit` of Debian and Ubuntu (libsrt 1.5.4) is built without
bonding, for example.

## Setting it up

In the dashboard, open the SRT input or output, then **More options**, **Bonding**. Choose the mode and add a row per
path: its host and port, optionally the network interface it uses, and for `backup` a weight (the path with the highest
weight is the main path). The single host and port above are then not used.

In the config, give the input or output `bonding` and `paths` instead of `host`, `port` and `interface`:

```json
{
  "type": "srt", "id": "contrib", "mode": "caller", "bonding": "broadcast",
  "latency_ms": 500, "passphrase": "${env:CONTRIB_SRT_PASS}",
  "paths": [
    { "host": "203.0.113.10", "port": 9000, "interface": "eth0" },
    { "host": "198.51.100.10", "port": 9000, "interface": "eth1" }
  ]
}
```

| Path field | Caller | Listener |
|---|---|---|
| `host` | Remote host (name or address). Required. | Local address to listen on. Default: every IPv4 address. |
| `port` | Remote port. | Local port. Every path of a listener has its own port, or its own address on the same port. |
| `interface` | The interface (name or address) the path leaves from: its address becomes the source address. | Listen on every address of this interface that the input's or output's `ip_version` asks for (default IPv4, see [IPv6](outputs.md#ipv6)), or on this address. |
| `weight` | `backup` only: the priority of the path, 0 to 32767; the highest is the main path. Ties go by the order of the list. | Not used: the caller decides. |

A bonded input or output takes 2 to 8 paths. Every path carries the same settings: latency, passphrase and key length,
stream id, packet filter and bandwidth limits. A caller's stream id goes out on every path.

The interface of a path only chooses the source address. For the packets to leave through that interface the routing
must agree: on Linux use a routing rule per source address (`ip rule add from 192.0.2.10 table 10`) when both lines
share a default route.

### Caller and listener

- **Caller**: gammity connects every path. The connection is up as soon as one path is; the others follow. A path that
  fails or breaks is connected again every second, without touching the stream on the other paths. Only when every
  path is down does the connection end; the input or output then reconnects as usual.
- **Listener**: gammity listens on the port of every path. The paths of one caller may arrive on any of them and form
  one connection. An SRT input serves one sender (its paths together), an SRT output up to `max_clients` callers
  (each caller with all its paths counts once). A caller without bonding may connect to one path of a bonded
  listener; it then runs over that path only. A caller that asks for the other mode (`backup` on a `broadcast`
  listener) is refused with reject code 1400.

### Not on the shared SRT port

Bonding needs a port of its own: an output on the [shared SRT port](srt-shared-port.md) (8891) cannot be bonded, and
the shared port refuses bonded callers. Validation says so: *is not possible on the shared SRT port: give the output a
port of its own*.

## Status and statistics

The stream page shows a **Bonding** block for a bonded input or output: a row per path with its state, round-trip time,
rate, loss and retransmissions.

| State | Meaning |
|---|---|
| active | The path carries the stream. With `broadcast` every working path is active. |
| standby | The path is connected and waits (`backup`). |
| connecting | The path is connecting. |
| broken | The path just broke; it is removed and, on a caller, connected again. |
| down | No link on this path. |

A listener output with several bonded callers shows the paths of its first caller.

The API has the same in the stream detail: `inputs[].bonding` and `outputs[].bonding` with `mode` and `paths[]`
(`address`, `interface`, `state`, `peer`, `rtt_us`, `rate_kbps`, `packets`, `lost`, `retransmitted`, `dropped`,
`bytes`). The counters of a path are those of its current link; they start again when the link reconnects.

Prometheus metrics, with the labels `stream`, `input` or `output` and `path` (1, 2, ... in config order):

| Metric | Meaning |
|---|---|
| `gammity_input_srt_path_state`, `gammity_output_srt_path_state` | 1 for the current state of the path (one series per state, label `state`). |
| `gammity_input_srt_path_rtt_seconds`, `gammity_output_srt_path_rtt_seconds` | Round-trip time. |
| `gammity_input_srt_path_rate_bps`, `gammity_output_srt_path_rate_bps` | Current rate of the path. |
| `..._srt_path_packets_total`, `..._lost_packets_total`, `..._retransmitted_packets_total`, `..._dropped_packets_total`, `..._bytes_total` | Counters of the path's link. |

An alert on `gammity_input_srt_path_state{state="active"} == 0` for a few minutes finds a path that stays down while
the stream itself still runs.

## Choosing the mode and the latency

- `broadcast` when no packet may go missing and the bandwidth is there twice (contribution feeds over two lines).
- `backup` when bandwidth is scarce or paid per byte (a 4G/5G line as backup of a fixed line).
- With `backup`, give the latency some room: the switch happens within the latency when the main path dies at once.
  500 ms or more is a good start over the internet.
- The listener input's `timeout_s` (default 5 s) should be longer than a path switch takes; with `backup` 10 s is safe.

## Trying it with other software

`srt-test-live` from the upstream libsrt sources is the tool for both roles. Build libsrt with
`-DENABLE_BONDING=ON -DENABLE_TESTING=ON` (the Debian and Ubuntu packages have no bonding). Tested against libsrt 1.5.4
and 1.5.7, in every mode and both directions.

`srt-live-transmit` does not work as a bonded (group) listener: it crashes, in both 1.5.4 and 1.5.7. Use `srt-test-live`
to receive from a gammity caller:

```
srt-test-live "srt://:9000?groupconnect=1&latency=500" udp://127.0.0.1:6000
```

The callers' paths then both go to port 9000 (over two different routes or source addresses). If both paths go to one
host over one route, bind the listener per address or put the paths on separate interfaces.

As a bonded caller, `srt-test-live` (documentation addresses):

```
srt-test-live udp://127.0.0.1:5000 -g "srt://*?type=broadcast&latency=500" "192.0.2.10:9000?adapter=192.0.2.1" "198.51.100.10:9000?adapter=198.51.100.1"
```

For backup, use `type=backup` and add `&weight=N` to every member; the highest weight is the main path. The long form
is `srt:////group?type=broadcast&nodes=192.0.2.10:9000,198.51.100.10:9000&latency=500`. As a group caller
`srt-test-live` works with libsrt 1.5.4; libsrt 1.5.7 refuses it ("option is socket- or link-specific").
`srt-live-transmit` cannot be a bonded caller.

A plain `srt-live-transmit` caller (any build) can send to one path of a bonded gammity listener; it runs over that path
only.
