# Onderzoek: Cesbo Astra (november 2026)

Bronnen: [astra.cesbo.com](https://astra.cesbo.com/en/), [llms-full.txt](https://astra.cesbo.com/llms-full.txt),
[streams](https://astra.cesbo.com/en/streams/), [changelog](https://astra.cesbo.com/en/changelog/),
[SRT input](https://astra.cesbo.com/en/receiving/srt/), [remap](https://astra.cesbo.com/en/streams/processing/remap/),
[CC-errors](https://astra.cesbo.com/en/troubleshooting/stream/cc-error/).

Astra is een Linux-applicatie (één binary, Lua intern, gesloten bron, licentie met online check) die op
**MPEG-TS-niveau** werkt: geen transcoding, wel demux/remux, PID-bewerking, descrambling en monitoring.

## Inputs
Adresformaat: `scheme://...#optie1&optie2=waarde`.

| Type | Adres | Belangrijke opties |
|---|---|---|
| UDP/RTP (multicast/unicast) | `udp://[iface@]addr[:port]` (standaard 1234) | `src` (IGMPv3 SSM), `sync`, `renew`, `socket_size`, `pnr` |
| HTTP(S) MPEG-TS | `http://…` | user-agent, timeouts, `referrer` |
| HLS | `http://….m3u8` | bandwidth-keuze (variant), segmenttimeouts |
| SRT caller | `srt://addr:port` | `latency` (120 ms), `passphrase`, `pbkeylen`, `streamid`, `timeout` (5 s), `packetfilter` (FEC), `oheadbw` |
| SRT listener | `srt://[iface]@:port` | idem (geen streamid) |
| RTSP | `rtsp://…` | interleaved TCP, user-agent |
| File | `file://…` | looping |
| DVB-S/S2/T/T2/C, ATSC, ISDB-T | `dvb://<adapter-id>` | tuning, LNB/DiSEqC, BISS, CI/CAM, T2-MI, SAT>IP |

## Redundantie (per stream, meerdere inputs)
- **Active backup** (standaard): wissel bij uitval, blijf primaire input analyseren, keer terug na `return_delay`.
  Alles uit → blijf laatste input streamen (variant: stop dan met streamen).
- **Passive**: wissel en stop vorige; na de laatste weer naar de eerste.
- **Disabled**: alleen handmatig via UI/API.
- Vertragingen: initial delay (UDP/SRT 5 s, HTTP/HLS/RTSP 10 s, DVB 120 s), start delay 5 s, return delay.
- PID-remap op alle inputs gelijk maken zodat de wissel naadloos is.

## Verwerking
SPTS (één programma) of MPTS (meerdere). Demux op `pnr`, PID-filter, PID-remap (32–8190), service-naam/provider
(SDT), PMT/SDT-versies bijhouden, MPTS bouwen met NIT/SDT/LCN/EPG, EPG-export, CBR met null-packets,
descrambling (BISS, newcamd-softcam, DVB-CI), Simulcrypt-encryptie (ECMG/EMMG). **Geen transcoding, geen DVR.**

## Outputs
- UDP/RTP multicast: `ttl` (32), `cbr`, `sap`, `join`, `reload=HHMM`, `ts_size=204`, localaddr.
- HTTP MPEG-TS en HLS (segment 3 s, playlist 4 segmenten, naam op PCR-hash of volgnummer) via "HTTP Play"
  met M3U-playlist, categorieën, logo's.
- SRT caller/listener (`streamid`, `statsout`).
- DVB-modulators (HiDes, RESI, TBS).
- Mosaic/screenshots in het dashboard. **Geen DASH** gevonden.

## Toegang
Gebruikers (rollen: control / observer / alleen streamen), IP allow/deny (CIDR), securetoken, externe
auth-backend (HTTP), middleware (Ministra, Smarty, IPTVPortal), sessielijst met sluiten, rate-limit op login,
`trusted_proxies` voor X-Forwarded-For.

## Monitoring
Per stream: onair, bitrate, packets, CC-, PES-, scrambled- en PCR-fouten. PSI-analyzer (PAT/PMT/CAT/NIT/SDT/EIT
met descriptors). Adapterstatus (signal/SNR/BER/UNC). Logs (ringbuffer 2000, bestand, syslog). Export naar
InfluxDB/Grafana/Zabbix. Geen Prometheus of webhooks gevonden.

## Config en API
- Eén JSON-bestand (`-c`): `settings`, `users`, `auth`, `log`, `dvb_tune` (adapters), `make_stream` (streams),
  `softcam`, `cas`, `categories`, `servers`.
- Wijzigingen via UI/API worden ~1 s later naar het bestand geschreven; per stream herstart alleen die stream.
- API: `POST /control/ {"cmd": …}` en `GET /api/<cmd>/<id>`; WebSocket voor live events.
  Commando's o.a. `set-stream`, `toggle-stream`, `restart-stream`, `set-stream-input`, `stream-status`,
  `sessions`, `close-session`, `set-auth`, `restart`.

## Wat wij anders/extra willen (gammity)
- Rust, open eigen codebase, config **volledig** declaratief in JSON (bestand is bron van waarheid, hot reload).
- Outputs die Astra niet heeft: **DASH**, **JPEG-preview** als eigen output.
- **EPG uit XMLTV** (lokaal bestand of URL) per stream injecteren als EIT.
- DVB later: input-trait moet daar ruimte voor laten.
