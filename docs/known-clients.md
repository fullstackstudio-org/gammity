# Known clients

Name the machines that pull streams from gammity, by IP address or network and/or by the user agent they send, so
the sessions show **who fetches what** ("transcoder80", "DVR server") instead of a bare address. Nothing changes on
the consumer side: the name is looked up from the address and user agent of the client. Where many callers arrive from one address (a NAT), clients can also
give themselves a [claimed name](#let-a-consumer-name-itself).

Known clients are labels only. They never admit or refuse a client and take no part in the access policy
(see [auth-backend.md](auth-backend.md) for access).

## Configuring

In the dashboard: Settings, Access, **Known clients**. Each entry has a name, the addresses or networks and/or
user agents, and an optional description. When both lists are filled, a **Match** choice (Any of these, All of
these) appears. A mistake (an address that is not one, a name used twice) is named while you type. In the
config file it is `settings.known_clients`:

```json
{
  "settings": {
    "known_clients": [
      { "name": "transcoder80", "match": ["172.30.8.20"] },
      { "name": "DVR server", "match": ["192.168.30.0/28", "2001:db8::/48"], "description": "records the evening news" },
      { "name": "Flussonic", "user_agents": ["Flussonic"] },
      { "name": "Branch STB", "match": ["192.0.2.0/24"], "user_agents": ["ExoPlayer"], "combine": "all" }
    ]
  }
}
```

| Field | Meaning |
|---|---|
| `name` | Display name, 1 to 64 characters on one line, unique in the list. |
| `match` | IPv4 or IPv6 addresses and networks in CIDR notation (`172.30.8.20`, `192.168.30.0/28`, `2001:db8::/48`). A bare address is a single host. At most 64. |
| `user_agents` | Texts to look for in the `User-Agent` the client sends (`Flussonic`, `VLC/`). A client matches when its user agent **contains** one of them, ignoring case (a plain substring, no wildcards; the same rule as [known players](#known-players)). Each 1 to 128 characters on one line, at most 32. |
| `combine` | `any` (default) or `all`, only meaningful when both `match` and `user_agents` are listed. See [Addresses and user agents](#addresses-and-user-agents). |
| `description` | Free text for the operators (at most 256 characters), only shown in the settings. |

Each entry needs at least one address or one user agent text. At most 256 clients can be listed.

- **First match wins.** Ranges may overlap: the entry that comes first in the list names the client, so a single
  host can sit above the network it belongs to.
- **Which address and user agent.** The address of the session, as everywhere else in gammity: the TCP peer, or, when the peer is in
  `http.trusted_proxies`, the client from `X-Forwarded-For`. An IPv4-mapped IPv6 address (`::ffff:192.0.2.7`) is
  matched as the IPv4 address it carries.
- **Every protocol has an address.** HTTP-TS, HLS, DASH, Icecast, SRT, RTMP, RTSP and the gammity link. Only
  HTTP-TS, HLS, DASH, Icecast and RTSP carry a `User-Agent`; SRT, RTMP, UDP and the gammity link do not (see below
  for what that means for user agent matching).
- **Live.** The list is read whenever a session is shown. Changing it relabels the sessions that are already open at
  once and restarts nothing (it is metadata: no stream, output or listener is touched).

### Addresses and user agents

An entry can match on its addresses, on its user agents, or on both:

| Entry | A session matches when |
|---|---|
| `match` only | its address is in the list (as before). |
| `user_agents` only | its user agent contains one of the texts, from any address. |
| both, `"combine": "any"` (default) | its address is in the list **or** its user agent contains one of the texts. |
| both, `"combine": "all"` | its address is in the list **and** its user agent contains one of the texts. |

```json
{ "name": "Flussonic", "user_agents": ["Flussonic"] },
{ "name": "Branch STB", "match": ["192.0.2.0/24", "2001:db8::/32"], "user_agents": ["ExoPlayer"], "combine": "all" }
```

The first entry that matches names the client, in the order of the list, so a narrow `all` entry belongs above a wide
network. Protocols without a `User-Agent` (SRT, RTMP, UDP and the gammity link) can only match on addresses: a
user agent text never matches them, so an entry with `"combine": "all"` and user agents never names an SRT or RTMP
caller, and a `user_agents`-only entry never does either. The user agent is read once, when the request is made; the
matching is cheap and is repeated whenever the sessions are shown, so changing the list relabels open sessions.

## Where the name shows

| Where | What |
|---|---|
| Sessions, Live (dashboard) | Sessions are grouped by client by default (the group title is the known client, else the user or token name, else the [claimed name](#let-a-consumer-name-itself) with "(claimed)", else the address; next to it the application and the address). The summary bar has a chip per named client (streams and rate) that filters on a click, and a Client filter and the search box find clients by name. The Sessions tab of a stream has the same. |
| Sessions, Statistics (dashboard) | A Client filter, grouping by client, and per group the number of channels watched and the average rate next to sessions, data and peak. |
| `GET /api/v1/sessions` | `client` (the known client), `client_claimed` and `client_app` on every session; `?client=a,b` lists the sessions of those names (a known client or a claimed name). The same fields are in `sessions.snapshot` and `sessions.update` (a relabel arrives as an update) and in the sessions of a stream's status. |
| Session records, `GET /api/v1/stats/sessions`, `GET /api/v1/stats/export.csv` | `client`, `client_claimed` and `client_app`, as they were when the session ended. The CSV has them as the last three columns (`client`, `client_claimed`, `client_app`), so readers that go by position keep working. `?client=` filters them. |
| `GET /api/v1/stats/summary` | `group_by=client` (the known client, else the claimed name, empty when neither); each row and the totals also have `streams` (different streams watched) and `avg_bitrate_bps` (bytes over watch time) next to `bytes`. |
| Webhooks | `session_start` and `session_end` carry `client`, `client_claimed` and `client_app` in `session` when known. |

There are no Prometheus or InfluxDB labels for clients: a name per session would multiply the series.

## Let a consumer name itself

When every caller arrives from the same address (a NAT or a firewall in front of gammity), addresses cannot tell
the machines apart. A consumer can then say who it is, and the sessions show that name, marked as **claimed**.

| Protocol | Where the name comes from |
|---|---|
| SRT | The `u` field of the stream id in the access control syntax: `#!::u=transcoder99` (more fields may follow: `#!::r=news,u=transcoder99,m=request`). |
| HTTP-TS, HLS, DASH, Icecast, RTSP, RTMP | A `client` query parameter: `/play/news?client=transcoder99`. |

A caller that also sends an `a` field in its SRT stream id (application and version) gets it shown as its
**application**, as sent in the API (`client_app`). The dashboard shows `v26.11-0-release`, the form Flussonic
sends, as "Flussonic 26.11" and any other value as it was sent; the raw value is in the details of the session.

### Flussonic

Verified with Flussonic 26.11 as an SRT caller. Give the input a URL such as `srt://gammity.example.net:3691`
and add the extra source parameter **`streamid`** with the value `#!::u=transcoder99`. The key must be `streamid`;
Flussonic refuses `u` on its own. Flussonic then sends `#!::a=v26.11-0-release,u=transcoder99`: it adds `a=`
(application and version) itself. The session in gammity shows `transcoder99 (claimed)`, and
`client_claimed` is `transcoder99` and `client_app` is `v26.11-0-release` in the API (gammity shows the `a` value as it
is sent; it does not guess the product from it).

### Other callers

| Tool | How |
|---|---|
| Astra | Set the SRT stream id option of the input (see Astra's documentation for its name), value `#!::u=transcoder99`. |
| ffmpeg | `srt://gammity.example.net:3691?streamid=%23!::u=dvr` (the `#` is URL-encoded as `%23`). |
| srt-live-transmit | `srt://gammity.example.net:3691?streamid=#!::u=dvr` (quote the URL in a shell). |
| HTTP players and scripts | `http://gammity.example.net:8000/play/news?client=dvr` (HLS and DASH keep the parameter on the playlist and segment URLs). |

### Before you change a running consumer

- gammity reads `u`, `a`, `tracks` and `alang` from an SRT stream id and **never refuses a caller because of them**.
  A plain SRT listener ignores the stream id altogether, so adding one is harmless there.
- A server that **routes by stream id** (`r=` resource or `m=` mode, several streams on one SRT port) or that only
  accepts certain stream ids can behave differently once the stream id changes: it may deliver another stream or
  refuse the caller. If the consumer already has a stream id, keep all its fields and only add `u=`.
- Change one channel first, and check picture and audio before you change the rest.

## Claimed names

The display name of a session is chosen in this order: known client, admitted user or token name, claimed name,
address.

**A claimed name is not checked.** Anybody can claim any name, including the name of a known client or a user, so it
is shown as "(claimed)" and never trusted. It plays no part in access: it is read after the access decision, it
cannot admit or refuse a client, and it never selects a known client. Use the access policy for that. The name
is cleaned before it is stored (control characters removed, at most 64 characters) and left out when it is the
admitted user's own name. An SRT stream id without the `#!::` prefix has no fields and gives no name; the `client`
query parameter is read for the other protocols.

## Known players

Sessions can also show which player plays a stream: an app, a set-top box or a DVR. There are two
ways, and both are for information only (they never take part in access):

- **On the play URL.** Add `player=<name>` to the URL, for example
  `http://tv.example.net:8000/hls/npo1/index.m3u8?player=Living%20room`. For SRT, put a `player`
  field in the stream id: `#!::r=npo1,player=Living room`.
- **By user agent and/or address.** List players in `settings.known_players`. A session whose `User-Agent`
  contains one of an entry's texts (case does not matter, a plain substring) and/or whose address is in the
  entry's `addresses` gets that name. The first matching entry wins, and a `player` on the URL wins over the list.

```json
"settings": {
  "known_players": [
    { "name": "VLC", "user_agent": ["VLC/", "LibVLC"] },
    { "name": "Android app", "user_agent": ["ExoPlayer"] },
    { "name": "Branch set-top box", "user_agent": ["ExoPlayer"], "addresses": ["192.0.2.0/24"], "combine": "all" },
    { "name": "Lab", "addresses": ["198.51.100.0/24", "2001:db8::/32"] }
  ]
}
```

| Field | Meaning |
|---|---|
| `name` | Display name, unique in the list. |
| `user_agent` | Texts to look for in the `User-Agent`, ignoring case; 1 to 128 characters each, at most 32. |
| `addresses` | IPv4 or IPv6 addresses and networks in CIDR notation, at most 64. |
| `combine` | `any` (default) or `all`, only meaningful when both lists are filled; the same rule as for known clients. SRT, RTMP and UDP callers have no user agent, so with `all` they never match. |

Each entry needs at least one user agent text or one address.

The dashboard shows the player in the sessions list (the full user agent is in the session
details), and the API returns it as `player` on every session. In the dashboard the list is under
Settings › Access › Known players.
