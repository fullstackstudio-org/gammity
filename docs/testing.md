# Testen

gammity heeft drie lagen tests. Alles draait lokaal op loopback; er gaat geen verkeer naar buiten en er
zitten geen echte streams in de repo.

| Laag | Waar | Wat |
| --- | --- | --- |
| Unit | `crates/*/src` (`#[cfg(test)]`) | Pure logica: parsers, config-validatie, diff, processor-stages. |
| Integratie | `crates/*/tests` | Eén crate (of een paar) met echte sockets en bestanden: input-bronnen, UDP-uitvoer, play-router, hot reload. |
| End-to-end | `tests/e2e` (crate `gammity-e2e`) | De echte `gammity`-binary met een tijdelijke config, gevoed en uitgelezen via loopback, gecontroleerd met de eigen parser, `ffprobe` en TSDuck. |

## Draaien

```sh
cargo test --workspace            # alles, ook de e2e-tests
cargo test -p gammity-e2e         # alleen end-to-end
cargo test -p gammity-e2e --test spts udp_to_udp   # één scenario (filter op naam)
```

In CI draaien de e2e-tests als eigen job (met ffmpeg geinstalleerd); de gewone Rust-job slaat ze over
(`--exclude gammity-e2e`). De e2e-tests bouwen zelf `gammity` (`cargo build -p gammity`, met hetzelfde profiel als de test) en starten
het resultaat per test als eigen proces met een tijdelijke map voor config en log. Elke test kiest eigen
vrije poorten en ruimt zijn proces op, ook bij een panic, dus de tests kunnen parallel draaien. Faalt een
test, dan staat het gammity-log in de uitvoer.

### Op de Linux-VM

Doelplatform is Linux; UDP/multicast, signalen en de musl-build horen daar getest te worden. Gebruik een
eigen map op de VM zodat parallelle sessies elkaar niet overschrijven (`<vm-host>` en `<poort>` staan in je
eigen notities, niet in de repo):

```sh
rsync -az --delete --exclude target --exclude ui/node_modules -e "ssh -p <poort>" ./ root@<vm-host>:/opt/gammity-<naam>/
ssh -p <poort> root@<vm-host> 'cd /opt/gammity-<naam> && E2E_REQUIRE=all ~/.cargo/bin/cargo test --workspace'
```

`E2E_REQUIRE=all` zorgt dat een ontbrekend hulpprogramma de test laat falen in plaats van overslaan.
Op de VM hoort dan niets overgeslagen te worden.

## Benodigde hulpprogramma's (e2e)

Alleen `cargo` is verplicht. De rest valideert extra en wordt overgeslagen met een zichtbare melding
(`SKIPPED: <tool> is not available on this machine`, zichtbaar met `-- --nocapture`) als het ontbreekt.

| Tool | Gebruikt voor | Overslaan als het ontbreekt |
| --- | --- | --- |
| `ffprobe` (ffmpeg) | Programma's en streams van elke capture vergelijken met die van de fixture | ja |
| `ffmpeg` met libsrt | SRT-interop: ffmpeg als SRT-zender en -ontvanger | ja |
| `srt-live-transmit` (libsrt) | SRT-interop met een tweede libsrt-peer | ja |
| `tsp` (TSDuck) | `-P continuity` over elke capture; geen enkele melding toegestaan | ja |

Omgevingsvariabele `E2E_REQUIRE`: komma-gescheiden lijst van toolnamen (`ffmpeg`, `ffprobe`, `ffmpeg-srt`,
`tsp`, `srt-live-transmit`) of `all`. Een genoemde tool die ontbreekt laat de test falen. CI vereist
`ffmpeg,ffprobe`; de VM vereist `all`.

Installeren:

- Ubuntu/Debian: `sudo apt-get install ffmpeg srt-tools` (ffmpeg uit Debian/Ubuntu heeft libsrt). TSDuck: `.deb`
  van <https://tsduck.io/>.
- macOS: `brew install ffmpeg`. `srt-live-transmit` en TSDuck zijn daar niet standaard aanwezig; die
  scenario's worden overgeslagen.

## Wat de e2e-scenario's doen

Elk scenario start gammity met één stream, voert een fixture in (gepaced op de eigen bitrate, eindeloos
herhaald met doorlopende continuity counters) en leest de uitvoer tot er genoeg bytes zijn. De controles
leiden hun verwachting af uit de fixture en de ingestelde verwerking; er staan geen vaste PID's per fixture
in de tests.

Paden:

- UDP -> UDP, UDP -> HTTP-TS, HTTP-TS -> UDP (lokale testserver), file -> HTTP-TS, file -> UDP.
- SRT -> UDP met gammity als listener en als caller, met de eigen `gammity-srt` als peer.
- SRT-interop met ffmpeg en `srt-live-transmit` in beide modi (`tests/external_peers.rs`).
- MPTS met drie programma's: `pnr` 101, 102, 103 (alleen audio), en het gedrag zonder `pnr` (eerste
  programma).

Elk pad draait zonder verwerking, met `drop_pids` (audio weg) en met `pid_map` (video naar `0x200`, of
`0x250` als de fixture die PID zelf als PMT-PID gebruikt), en een paar paden met beide tegelijk.

Controles op elke capture:

1. Structuur (`gammity-ts`): 188-byte uitlijning, sync-bytes, geen TEI, geen continuity-fouten, geen
   PSI-CRC-fouten, PCR loopt nooit terug, PAT en PMT komen herhaald voorbij.
2. PAT/PMT: de verwachte programma's, streams, stream types en PCR-PID (na drop/remap).
3. Pakketten: weggelaten PID's komen niet voor, hernummerde PID's wel, geen onverklaarde PID's, en de
   payload van elk ES-pakket is byte-identiek aan een pakket van de bron (alleen PID en CC mogen verschillen).
4. `ffprobe`: dezelfde programma's en streams (PID, codec) als de fixture, na dezelfde drop/remap.
5. TSDuck: `tsp -P continuity` meldt niets.

`pcrverify` van TSDuck wordt bewust niet gebruikt op de capture-bestanden: het vergelijkt PCR's met de
leestijd van het bestand en meldt jitter voor elke VBR-stream. PCR-volgorde wordt in de eigen analyse
gecontroleerd. Een jittermeting tegen de echte aankomsttijd (`tsp -I udp -P pcrverify`) hoort bij de
CBR-pacing van fase 6.

`tests/harness.rs` test het harnas zelf: de analyse moet verloren pakketten, kapotte sync-bytes en
onverklaarde PID's ook echt zien, anders zegt een geslaagd scenario niets.

### File-input met `loop`

Bij het omlopen van het bestand krijgt het eerste PCR-pakket van elke PCR-PID een `discontinuity_indicator`
(ook de andere programma's van een MPTS) en tellen de continuity counters van elke PID gewoon door: de
bron herschrijft ze na de eerste doorgang. De meeste file-scenario's nemen voor de zekerheid minder dan
één doorgang (80 %) op; `file_loop_is_signalled_on_the_pcr_and_continuous` en
`file_loop_of_program_102_is_continuous` lopen 2,5 keer rond en eisen 0 CC-fouten.

## Fixtures

De fixtures in `tests/fixtures` zijn klein en synthetisch (zie `tests/fixtures/README.md`). Opnieuw maken
met ffmpeg:

```sh
./scripts/gen-fixtures.sh
```

Andere ffmpeg-versies geven andere bytes. Na het opnieuw genereren moeten `cargo test -p gammity-ts` en
`cargo test -p gammity-e2e` nog slagen; de e2e-tests lezen programma's en PID's uit de fixtures zelf.

## Handmatige rooktests per release

Spelers vragen een mens: speel `/play/<id>` af in VLC, en (zodra beschikbaar) de HLS- en DASH-uitvoer in
hls.js, dash.js en Shaka. Controleer beeld, geluid en dat omschakelen tussen streams geen foutmeldingen geeft.
