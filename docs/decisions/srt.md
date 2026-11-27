# SRT: interop-proef srt-tokio tegen libsrt (AD-4, taak 1.6)

Status: **ontvangen (SRT-input) geslaagd**, **verzenden (SRT-output, taak 3.2) niet geslaagd**.
Datum: 2026-11-27.

## Waarom

AD-4 kiest `srt-tokio` (pure Rust, geen C-afhankelijkheid) achter een eigen transportlaag, op voorwaarde
dat een interop-proef tegen libsrt slaagt: met passphrase en 2% pakketverlies. Bij een mislukte proef
gaat de beslissing terug naar de architect (terugval: libsrt achter cargo-feature `srt-libsrt`).

## Opzet

- Versies: `srt-tokio` 0.4.4 / `srt-protocol` 0.4.4 (crates.io, Apache-2.0); libsrt 1.5.4
  (`srt-live-transmit` en ffmpeg 8.0.1 van Ubuntu 26.04); TSDuck 3.45 voor de CC-controle.
- Testmachine: de Linux-VM (4 cores).
- Netwerk: de libsrt-kant draait in een eigen netwerk-namespace, verbonden via een veth-paar.
  `tc netem` op beide veth-uiteinden: **2% verlies en 10 ms vertraging per richting** (RTT ~20 ms). Zo
  blijven loopback en andere tests op de VM ongemoeid. Alles wordt na afloop opgeruimd.
- Stream: 25 s H.264 + AAC, ~4 Mbit/s, 13,2 MB, gemaakt met ffmpeg (`testsrc2`). Verzonden in realtime
  (`tsp -P regulate` voor srt-live-transmit, `ffmpeg -re` voor ffmpeg). SRT-latency 200 ms aan beide kanten.
- Controle: `tsp -P continuity` op wat er binnenkomt (continuity-fouten = niet-herstelde verliezen of
  corruptie), plus aantal bytes.
- Reproduceren:
  ```sh
  cargo build --release -p gammity-srt --example srtprobe
  scripts/srt-interop-proof.sh target/release/examples/srtprobe 2 10   # als root, alleen Linux
  ```
  `srtprobe` gebruikt srt-tokio rechtstreeks (zonder de gammity-laag), zodat de proef de bibliotheek meet.

De tabellen hieronder komen uit de tweede run (met de MSS-correctie). Een derde run met het
ingecheckte `srtprobe`-voorbeeld gaf hetzelfde beeld: alle ontvangstscenario's 0 CC-fouten; caller-zender
120 en 106 CC-fouten; listener-zender 10 528 en 5 264 bytes.

## Gevonden en opgelost in de transportlaag

1. **MSS in de handshake.** srt-tokio zet zijn payloadgrootte (1316) in het MSS-veld van de handshake,
   waar libsrt de segmentgrootte (1500) verwacht. Een libsrt-zender rekent dan met maximaal 1272 bytes
   payload en weigert elk bericht van 1316/1456 bytes ("Message length can't fit into a single data
   packet"): **een libsrt-listener stuurde niets naar een srt-tokio-caller** (0 bytes in de eerste run).
   Oplossing in `gammity-srt`: altijd MSS 1500 adverteren (`sender.max_payload_size = 1500`). Wij sturen
   zelf nooit meer dan 1316 bytes per bericht, dus dat raakt onze eigen pakketten niet.
2. **Paniek bij een versleutelingsverschil.** De listener-handshake van srt-protocol 0.4 roept
   `unimplemented!()` aan als de sleutellengte verschilt of als een versleutelde caller bij een
   onversleutelde listener komt. `SrtRequest::accept` controleert dat vooraf, weigert de caller met een
   echte SRT-rejectcode en neemt (zoals libsrt) de sleutellengte van de caller over.
3. **Geaccepteerde verbindingen leven zo lang als de listener.** Gedocumenteerd op `SrtServer`; de input
   houdt de listener vast zolang er een zender is.

## Resultaten (2% verlies + 10 ms per richting)

Ontvangen door srt-tokio (de richting van de SRT-input):

| Scenario | Passphrase | Ontvangen | CC-fouten | Hertransmissies ontvangen |
|---|---|---|---|---|
| srt-live-transmit caller → srt-tokio listener | geen | 13 106 912 B | 0 | 166 |
| srt-live-transmit caller → srt-tokio listener | AES-128 | 13 134 576 B | 0 | 163 |
| srt-live-transmit caller → srt-tokio listener | AES-256 | 13 162 240 B | 0 | 187 |
| srt-tokio caller → srt-live-transmit listener | geen | 12 662 832 B ¹ | 0 | 172 |
| srt-tokio caller → srt-live-transmit listener | AES-128 | 12 662 832 B ¹ | 0 | 174 |
| srt-tokio caller → srt-live-transmit listener | AES-192 | 12 662 832 B ¹ | 0 | 186 |
| ffmpeg caller → srt-tokio listener | geen | 13 182 560 B | 0 | 214 |
| ffmpeg caller → srt-tokio listener | AES-128 | 13 146 276 B | 0 | 223 |
| srt-tokio caller → ffmpeg listener | geen | 13 156 804 B | 0 | 228 |
| srt-tokio caller → ffmpeg listener | AES-128 | 13 148 908 B | 0 | 221 |

Van 13 187 448 bytes. ¹ srt-live-transmit als listener gooit invoer weg tot de caller verbonden is
(~1 s); het verschil zit aan het begin, niet in het midden (0 CC-fouten). De overige kleine verschillen
zitten aan het eind: bij het sluiten vallen de laatste pakketten weg (geen gaten midden in de stream).

Fout wachtwoord:

- libsrt-caller → srt-tokio-listener: libsrt meldt `ERROR:BADSECRET` / "Incorrect passphrase"; in gammity
  wordt de caller geweigerd met status `Failed { reason: "rejected caller …: wrong passphrase" }`, de
  listener blijft draaien.
- srt-tokio-caller → libsrt-listener: binnen ~50 ms "Remote rejected connection: wrong password";
  gammity-status `Failed { reason: "SRT connection rejected: wrong passphrase" }`, opnieuw proberen met backoff.

Verzonden door srt-tokio (de richting van de SRT-output, taak 3.2):

| Scenario | Passphrase | Ontvangen door libsrt | CC-fouten |
|---|---|---|---|
| srt-tokio caller → srt-live-transmit listener | geen | 12 974 444 B | **98** |
| srt-tokio caller → srt-live-transmit listener | AES-128 | 12 973 128 B | **100** |
| srt-tokio listener → srt-live-transmit caller | geen | **5 264 B** | – |
| srt-tokio listener → srt-live-transmit caller | AES-128 | **5 264 B** | – |

- Als caller-zender herstelt srt-tokio niet alle verliezen bij 2% verlies: ~1% van de pakketten komt niet
  (op tijd) aan. Zonder verlies (loopback) is de stream foutloos.
- Als listener-zender stuurt srt-tokio naar een libsrt-caller vrijwel niets: na 4–5 pakketten worden alle
  pakketten als "te laat" weggegooid (`tx_dropped`), **ook zonder verlies** op loopback. Oorzaak niet
  verder onderzocht (buiten taak 1.6).

## Bekende beperkingen voor de input

- **Versleutelde libsrt-caller zonder `pbkeylen`** (de standaard van ffmpeg en srt-live-transmit) kan niet
  verbinden met een versleutelde gammity-listener: de handshake meldt dan geen sleutellengte en
  srt-protocol 0.4 kan die niet uit het keying-materiaal halen. De caller wordt geweigerd met de status
  "caller announced no key length (unencrypted, or pbkeylen not set on the caller)". Werkt wel zodra de
  caller `pbkeylen=16|24|32` zet. Andersom (gammity-caller → libsrt-listener zonder `pbkeylen`) werkt.
  Te verhelpen met een kleine patch in srt-protocol (sleutellengte afleiden uit de KMREQ), of met libsrt.
- **Statistiek:** srt-tokio 0.4 publiceert geen RTT en telt verloren pakketten niet (`rx_loss_data` blijft 0).
  De input telt daarom NAK-rapporten (`loss_reports`), herstelde pakketten (`retransmitted`) en niet-herstelde
  (`dropped`); `rtt_us` blijft 0 zolang de stack geen RTT levert.
- srt-tokio zet bij een externe paniek in zijn eigen taken (`todo!()` op `PeerError`/`CongestionWarning`-
  controlepakketten, `unimplemented!()` op onbekende SRT-controlepakketten) alleen die verbinding of
  listener stil; de input ziet dat als verbroken verbinding of gestopte listener en herstart.
- srt-tokio zet de tokio-feature `test-util` aan voor de hele build (onschadelijk, wel onnodig).
- Geen FEC-packetfilter en geen bonding (stond al in AD-4).

## Conclusie

- **SRT-input (taak 1.6): srt-tokio voldoet**, met de twee correcties in `gammity-srt`. Alle tien
  ontvangstscenario's met libsrt (ffmpeg en srt-live-transmit, caller en listener, zonder versleuteling en
  met AES-128/192/256) komen bij 2% verlies zonder continuity-fouten door; fout wachtwoord geeft een
  duidelijke status; herverbinden werkt (geautomatiseerd getest in `crates/gammity-input/tests/srt.rs`).
- **SRT-output (taak 3.2): srt-tokio voldoet niet** zoals het nu is: niet-herstelde verliezen als caller bij
  2% verlies en een onbruikbare listener-zender. Volgens AD-4 is dat een beslissing voor de architect
  vóór taak 3.2: srt-tokio patchen/forken, of de libsrt-terugval (feature `srt-libsrt`) voor de output.
  De `SrtTransport`-laag (`crates/gammity-srt`) is daarop voorbereid: de input en output kennen alleen
  `SrtOptions`, `connect`, `SrtServer`, `SrtRequest` en `SrtConnection`.

## Waar de laag staat

`crates/gammity-srt` (nieuwe crate) in plaats van `gammity-core/src/srt_transport.rs`: de kern doet geen
I/O en is `forbid(unsafe_code)` zonder netwerkafhankelijkheden. De richting wordt
`config <- srt <- input/output`, zodat input (1.6) en output (3.2) dezelfde laag gebruiken.
