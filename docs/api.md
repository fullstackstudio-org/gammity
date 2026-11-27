# API v1 en dashboard

De API staat onder `/api/v1` (rol `api` van een listener), het dashboard op dezelfde listener (rol `ui`).
Zolang er geen gebruikers in de config staan, accepteren beide rollen alleen verbindingen vanaf localhost
(`/api/v1/health` is altijd open) en waarschuwt gammity in de log als zo'n listener aan een ander adres gebonden is.
Muterende verzoeken en de WebSocket-upgrade controleren `Origin` (zelfde host of een loopback-naam).

## Antwoorden

Succes: `{ "ok": true, "data": ..., "revision": "<revisie van de draaiende config>" }`.
Fout: `{ "ok": false, "error": { "code", "message", "details": [{ "path", "message" }] } }`.
`GET /api/v1/health` geeft alleen `{ "ok": true }`.

## REST

| Pad | Doel |
|---|---|
| `GET /config` | draaiende config (geheimen als `***`), status van het bestand, herstart-nodig, waarschuwingen |
| `GET /config/schema` | JSON Schema van de config |
| `POST /config/reload` | bestand opnieuw lezen; 422 `config_invalid` met de problemen als het ongeldig is |
| `GET /streams` | alle streams uit de config met status, actieve input, bitrate, fouten, sessies |
| `GET /streams/{id}/status` | inputs, outputs, analyzer-cijfers, PID-tabel, PAT/PMT-model, sessies |
| `POST /streams/{id}/restart` | stream herstarten (schrijft niets) |
| `GET /sessions`, `DELETE /sessions/{id}` | sessies tonen en sluiten |
| `GET /system` | versie, uptime, CPU, geheugen, threads, load, netwerk, ffmpeg aanwezig |
| `GET /logs?stream=&level=&limit=` | uit de ringbuffer (`logging.ring_size`) |

CPU, geheugen, threads, load en netwerk komen uit `/proc` en ontbreken buiten Linux.

## WebSocket `/api/v1/ws`

Client naar server: `{"type":"subscribe","topics":["streams","system","logs"]}`, `unsubscribe`, `ping`.
Server naar client: `hello`, `streams.snapshot`, `streams.update` (1 Hz, volledige rijen van gewijzigde streams plus
`removed`), `system.stats` (1 Hz), `log` (gebundeld, max 10 Hz, met `dropped`), `config.changed`, `config.invalid`,
`error`, `pong`.

Per verbinding is er een begrensde wachtrij. Cijfers zijn "laatste wint": als de wachtrij vol is vervalt een
`streams.update` en volgt later een volledige `streams.snapshot`. Logregels die niet passen worden geteld in
`dropped`. Een client die de wachtrij 10 s vol houdt (of waarvan de socket 15 s niets accepteert) wordt verbroken.

## Typen voor de UI

De API-typen staan in `crates/gammity-api/src/dto.rs` en derive `JsonSchema`. Na een wijziging:

```sh
scripts/gen-ui-types.sh   # schrijft schema/gammity-api.schema.json en ui/src/lib/api-types.ts
```

De test `checked_in_api_schema_is_up_to_date` faalt als het schema niet meer bij de code past.

## Demo

`cargo run -p gammity -- run -c examples/demo-20.json` draait 20 file-streams; open <http://127.0.0.1:8000>.
(De CC-fouten lopen daar op: de fixtures zijn 2 seconden en worden herhaald, wat een continuity-sprong geeft.)
