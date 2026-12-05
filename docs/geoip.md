# Viewer countries (GeoIP)

gammity can tell the country of a viewer from the client address, and shows it on the Sessions page and counts viewers
per country in the statistics. That is all it is used for: **the country never takes part in an access decision**. There
are no country rules in the access policies (a config that still has `countries` in a policy is refused, see
[auth-backend.md](auth-backend.md)).

It is **off by default**, and nothing is downloaded until you turn it on (since 0.8.3; before, it was on). Set
`"settings": { "geoip": { "enabled": true } }` or use the switch under Settings, Storage & DVR, Viewer countries. Then
gammity downloads a free country database in the background, uses it from then on and renews it every month. If there is
no internet access, sessions simply have no country. Setting `path` or `url` without `enabled` does not turn it on; the
config check warns about it.

## What you see

- **Sessions, Live**: a Country column (flag and code, the name on hover), the country in the details of a session, and
  a list **Viewers by country** under the summary: the sessions of the last 24 hours and the ones open now, by country,
  biggest first, with the sessions that have no country counted apart.
- **Sessions, Statistics**: group the summary by Country, and a Country column in the list of sessions.
- **Settings, Storage & DVR, Viewer countries**: the state of the database (which one, when it was built and
  downloaded, the error of a failed download) and the switch. The address of a custom download and the path of your own
  file wait under More options.
- **API**: `country` on a session (`GET /api/v1/sessions`, the WebSocket `sessions.*` messages) and on a session record
  (`GET /api/v1/stats/sessions`, the CSV, the `session_end` webhook event), `group_by=country` on
  `GET /api/v1/stats/summary` and the state of the database in `GET /api/v1/geoip`. Details in
  [statistics.md](statistics.md) and [api.md](api.md).

A session has no country when its address is private, loopback, link-local, multicast or shared (carrier-grade NAT), when
the database does not list it, and when GeoIP is off (the default) or has no database yet. Behind a reverse proxy the address is the one
that `http.trusted_proxies` resolves (see [operations.md](operations.md)); behind a proxy that is not trusted every
viewer has the address of the proxy.

The country is looked up **once per session**, in memory, with the address as the server knows it. A record keeps the
country also when `settings.sessions.record_ip` is off and the address is stored only as its network. When the database
is replaced, the sessions that are open get their country looked up again.

## Settings

```json
{
  "settings": {
    "geoip": {
      "enabled": true,
      "path": "/var/lib/geoip/country.mmdb",
      "url": "https://example.net/country.mmdb.gz"
    }
  }
}
```

| Setting | Default | |
| --- | --- | --- |
| `settings.geoip.enabled` | `false` | Look up countries. When off (the default), nothing is downloaded and sessions have no country. `path` and `url` only apply when it is on. |
| `settings.geoip.path` | none | A MaxMind-format database (`.mmdb`) on this host, used instead of the download. A relative path is resolved against the directory of the config file. The file is read again when it changes (checked every hour and at every config change), so a cron job that replaces it is picked up without a restart. Not together with `url`. |
| `settings.geoip.url` | none | Download from this address instead of DB-IP: a `.mmdb`, a `.mmdb.gz`, or a `.tar.gz` that holds a `.mmdb` (what MaxMind serves for GeoLite2). `https://` only, or `http://` to localhost. The address may hold a licence key; it is never logged or shown (only the host name is). Not together with `path`. |

The settings apply live.

## The download

When enabled without `path` or `url`, gammity downloads the free **DB-IP "IP to Country Lite"** database
(`https://download.db-ip.com/free/dbip-country-lite-YYYY-MM.mmdb.gz`, about 4 MB). The file of a month appears a day or
so into the month, so gammity asks for this month's file first and falls back to last month's when it is not there yet
(HTTP 404); any other error is not retried against the other month.

- It runs in a background task: **at start** (when the stored file is missing, older than 29 days or from another
  source) and then again every month. It never delays the start and never touches the data path; every lookup is
  memory-only.
- The database is kept as `<data_dir>/geoip/country.mmdb` (next to the other state under `data_dir`, see
  `settings.data_dir`), with `country.source` beside it to tell a changed `url` from the old one. After a restart the
  stored file answers at once, without a download.
- A download is **verified before it replaces anything**: it must unpack, open as a MaxMind database and be a country or
  city database. Then it is written to a temporary file in the same directory, synced, and renamed over the old file
  (atomic). A failed download (network, a status other than 200, a file that is not a database) keeps the current database
  answering, shows the error in Settings and the log (`warn`) and is tried again after six hours; a changed `url` is
  tried at once.
- Sizes are capped: 128 MiB downloaded, 512 MiB unpacked.
- Success is logged at `info` (`GeoIP database downloaded`).

The download uses rustls like the other outgoing requests of gammity.

## Licence and credit

The default database is **IP to Country Lite by DB-IP.com**, licensed under
[Creative Commons Attribution 4.0](https://creativecommons.org/licenses/by/4.0/). The licence asks for a credit where the
data is shown, so the dashboard shows **IP geolocation by DB-IP** (linking to <https://db-ip.com>) wherever countries are
shown: under the list of viewers by country, under the sessions table and statistics when they hold countries, and in the
Settings. It is also in `attribution` of `GET /api/v1/geoip`. gammity shows the line for any database that names itself
`DBIP-…`, and not for one of another maker. If you display the countries elsewhere (a Grafana board, a report), put
the line there too.

gammity ships no database and downloads nothing else. The Lite database is accurate at country level; a viewer behind a
VPN or a mobile carrier's gateway is in the country of that address.

## Troubleshooting

| In Settings or the log | Meaning |
| --- | --- |
| `cannot reach download.db-ip.com: …` | The server has no route to the internet, or a firewall or proxy is in the way. Countries stay empty (or from the old file) until it works, or use `path` with a file you put there yourself. |
| `… answered 404` | The file of the month is not published (yet), and neither is last month's. |
| `the download is unusable: not a MaxMind database` | A custom `url` that serves something else, for example a login page. |
| `the database is a "GeoLite2-ASN" database; use a country or city database` | The file is the wrong kind: an ASN database holds no countries. |
| `Waiting for the country database` | The first download is running. |
