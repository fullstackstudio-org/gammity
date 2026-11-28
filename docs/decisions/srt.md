# SRT: interop-proef srt-tokio tegen libsrt (AD-4, taak 1.6)

Status: **ontvangen (SRT-input) geslaagd**, **verzenden (SRT-output, taak 3.2) niet geslaagd**.
Datum: 2026-11-27.

> **Superseded (2026-11-28):** gammity now uses libsrt for input and output. See the section
> "Revised: libsrt" at the end. The sections up to there describe the srt-tokio proof and
> are kept as history; the reproduction commands in them refer to the old probe.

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

## Revised: libsrt (2026-11-28)

Decision (AD-4, revised): libsrt for input **and** output, built statically from vendored
sources; srt-tokio and srt-protocol are removed from the workspace.

### Build

- `crates/gammity-srt-sys`: hand-written minimal FFI (no bindgen, no libclang) plus
  `build.rs`. Vendored: libsrt **1.5.7** (MPL-2.0, `vendor/srt`, ~2.5 MB) and the crypto
  part of mbedTLS **3.6.8 LTS** (Apache-2.0, `vendor/mbedtls`, ~1.8 MB: AES/AES-NI, SHA-1/2,
  HMAC, PBKDF2, CTR-DRBG, entropy; no TLS/X.509/PSA). Versions, checksums and what was left
  out: `crates/gammity-srt-sys/vendor/README.md`. The build never downloads.
- mbedTLS is compiled with the `cc` crate against a minimal configuration
  (`config/mbedtls/mbedtls_config.h`); libsrt with CMake (`srt_static` only,
  `USE_ENCLIB=mbedtls`, `ENABLE_APPS=OFF`, `ENABLE_SHARED=OFF`, always a Release build).
- glibc builds link the system libstdc++ dynamically (like glibc itself). The musl release
  build links `libstdc++.a` from a musl C++ cross toolchain
  (`x86_64-linux-musl-g++` / `x86_64-unknown-linux-musl-g++`; CI installs
  `cross-tools/musl-cross` 20261001, pinned by SHA-256), so the binary stays fully static:
  `ldd` says "not a dynamic executable". musl-tools alone is not enough (it has no C++).
- A unit test compares the Rust `SRT_TRACEBSTATS` layout and constants with the C headers.
- Feature `srt-system` (on `gammity-srt`/`gammity-srt-sys`) links the system libsrt through
  pkg-config instead (faster local builds).
- macOS: `cargo check` works without cmake (the vendored build is skipped with a warning);
  linking there needs cmake (or `srt-system`). Linux is the only target.

### Transport layer

`crates/gammity-srt` keeps its API (`SrtOptions`, `connect`, `SrtServer`, `SrtRequest`,
`SrtConnection`) with small changes: `SrtServer::bind` takes a `max_peers` limit,
`SrtConnection::send` is synchronous and never waits (`Sent::Queued` / `Sent::Dropped`),
`RejectKind::NoKeyLength` is gone, `SrtLinkStats` gained bandwidth and rates.

- One dedicated thread waits in `srt_epoll_uwait`; it wakes tokio tasks (edge-triggered
  `IN`, `ERR`), completes non-blocking connects and accepts callers. Data moves directly
  between tokio tasks and libsrt with non-blocking calls, so libsrt's own bounded buffers are
  the queues (no per-packet channel hop, one copy into a 64 KiB receive slab per message).
  `recv` is cancel-safe; when the peer closes, the rest of the latency buffer is still read
  out (up to 2 s).
- The listener refuses callers beyond `max_peers` in libsrt's listen callback with reject
  code 1402 (overload). Handshakes that fail after the callback (wrong passphrase,
  encryption mismatch) are reported to the driver as refused requests; the reason comes
  from libsrt's log line for the rejected socket (the socket itself is gone by then).
- Listeners never set `pbkeylen`: an encrypted libsrt caller **without** `pbkeylen`
  (ffmpeg and srt-live-transmit defaults) now connects. Encryption is enforced.
- Statistics from `srt_bstats`: RTT, loss, retransmissions, too-late drops, decrypt
  errors, bandwidth estimate, rates. The input now reports real RTT and loss.

### SRT output

`crates/gammity-output/src/srt.rs`: caller (reconnect with backoff) and listener (up to
`max_clients`; each caller is a session with its address and stream id as "user agent").
One chunk (<= 1316 bytes) per SRT message; a full send buffer drops the chunk for that peer
and counts it; 3 lag episodes in 10 s or a full buffer for 5 s disconnects the peer with
`slow_consumer`; a peer that stops answering is dropped by libsrt after the 5 s idle timeout
without slowing the others (tested). `SrtOutput` has no stream-id allow-list, so none is
implemented.

### Interop results (libsrt backend)

Same setup as above (network namespace, veth, netem **2% loss + 10 ms each way**, 25 s
H.264/AAC test stream of 13.2 MB, ffmpeg 8.0.1 and srt-live-transmit 1.5.4 on Ubuntu 26.04),
now in both directions. The probe (`srtprobe` example) uses the gammity transport layer.

```sh
cargo build --release -p gammity-srt --example srtprobe
scripts/srt-interop-proof.sh target/release/examples/srtprobe 2 10 200   # loss% delay_ms latency_ms
```

"RX" = gammity receives (SRT input), "TX" = gammity sends (SRT output). Continuity is
checked with `tsp -P continuity` on raw receivers; ffmpeg receivers re-mux (rewriting the
continuity counters), so for them the count is ffmpeg's own demuxer errors on its input.

| Dir | Scenario | Passphrase | Caller pbkeylen | 200 ms: received | 200 ms: CC (ffmpeg: input errors) ¹ | 200 ms: lost / retransmitted / dropped | 400 ms: CC (ffmpeg: input errors) | 400 ms: dropped |
|---|---|---|---|---|---|---|---|---|
| RX | srt-live-transmit caller -> gammity listener | none | default | 13 162 240 / 13 167 708 | 0 | 182 / 217 / 0 | 0 | 0 |
| RX | srt-live-transmit caller -> gammity listener | AES | 16 | 13 045 760 / 13 167 708 | 0 | 172 / 202 / 0 | 0 | 0 |
| RX | srt-live-transmit caller -> gammity listener | AES | 32 | 13 162 240 / 13 167 708 | 0 | 184 / 225 / 0 | 0 | 0 |
| RX | srt-live-transmit caller -> gammity listener | AES | default | 13 162 240 / 13 167 708 | 0 | 164 / 193 / 0 | 0 | 0 |
| RX | gammity caller -> srt-live-transmit listener | none | default | 12 655 552 / 13 167 708 | 0 | 165 / 190 / 1 | 0 | 0 |
| RX | gammity caller -> srt-live-transmit listener | AES | 16 | 12 642 448 / 13 167 708 | 0 | 165 / 188 / 0 | 0 | 0 |
| RX | gammity caller -> srt-live-transmit listener | AES | 24 | 12 642 448 / 13 167 708 | 0 | 197 / 225 / 0 | 0 | 0 |
| RX | ffmpeg caller -> gammity listener | none | default | 13 141 200 / 13 167 708 | 0 | 192 / 222 / 0 | 0 | 0 |
| RX | ffmpeg caller -> gammity listener | AES | 16 | 13 144 960 / 13 167 708 | **1** | 194 / 220 / 1 | 0 | 0 |
| RX | ffmpeg caller -> gammity listener | AES | default | 13 138 568 / 13 167 708 | 0 | 193 / 236 / 0 | 0 | 0 |
| RX | gammity caller -> ffmpeg listener | none | default | 13 147 592 / 13 167 708 | 0 | 200 / 259 / 0 | 0 | 0 |
| RX | gammity caller -> ffmpeg listener | AES | 16 | 13 124 092 / 13 167 708 | **1** | 224 / 272 / 1 | 0 | 0 |
| TX | gammity caller -> srt-live-transmit listener | none | default | 13 167 708 / 13 167 708 | 0 | 385 / 245 / 0 | 0 | 0 |
| TX | gammity caller -> srt-live-transmit listener | AES | 16 | 13 167 708 / 13 167 708 | 0 | 292 / 179 / 0 | 0 | 0 |
| TX | gammity listener -> srt-live-transmit caller | none | default | 13 167 708 / 13 167 708 | 0 | 394 / 237 / 0 | 0 | 0 |
| TX | gammity listener -> srt-live-transmit caller | AES | 16 | 13 166 392 / 13 167 708 | **1** | 425 / 255 / 0 | 0 | 0 |
| TX | gammity listener -> srt-live-transmit caller | AES | default | 13 167 708 / 13 167 708 | 0 | 383 / 226 / 0 | 0 | 0 |
| TX | gammity caller -> ffmpeg listener | none | default | 13 167 708 (remuxed) | 0 | 397 / 235 / 0 | 0 | 0 |
| TX | gammity caller -> ffmpeg listener | AES | 16 | 13 166 580 (remuxed) | **2** | 425 / 247 / 0 | 0 | 0 |
| TX | gammity listener -> ffmpeg caller | none | default | 13 166 392 (remuxed) | **2** | 328 / 193 / 0 | no data ² | 1634 |
| TX | gammity listener -> ffmpeg caller | AES | default | 13 167 708 (remuxed) | 0 | 385 / 237 / 0 | 0 | 0 |

Out of 13.2 MB per run (the test file differs slightly per run). "lost" is what libsrt
detected as lost (receiver) or what the peer reported lost (sender; it counts repeated
reports); "dropped" are packets libsrt gave up on (receiver: too late; sender: too late to
send). Received sizes below the total: srt-live-transmit as listener drops its input until a
caller connects (the start is missing, not the middle), and closing peers cut the tail.

¹ The residual errors at 200 ms are single **too-late drops by the receiving libsrt**
(`RCV-DROPPED 1 packet(s)` in the srt-live-transmit/ffmpeg log for TX; `rx_dropped=1` in our
stats for RX): a packet whose retransmissions were also lost did not make it within the
latency. The sender never dropped (`tx_dropped=0`). With 400 ms latency (20 x RTT) every
scenario that connected has 0 errors. This is libsrt's behaviour on both sides, not ours:
at 2% loss each way, use a latency of at least ~300-400 ms for loss-free delivery.

² One TX run at 400 ms did not connect: the libsrt caller (ffmpeg) lost the listener's
handshake response, kept re-requesting the handshake ("received DATA while HANDSHAKE
expected") while the listener already sent data, and gave up; our listener dropped the
half-open peer after the idle timeout. It is a handshake race inside libsrt under loss, seen
once in 63 connections; the same scenario connected in the 200 ms run.

Loss-free baseline (veth, 0% loss, 0 ms, 200 ms latency): all 21 scenarios connected and arrived with 0 continuity errors (17 raw receivers) and 0 ffmpeg input errors (4 ffmpeg receivers).

Wrong passphrase (both runs): a srt-live-transmit caller with a wrong passphrase is refused
by our listener with reason "wrong passphrase" (reported per attempt; it retries), and our
caller to a srt-live-transmit listener fails within ~55 ms with "SRT connection rejected:
wrong passphrase".

Loopback interop in the automated tests (Linux VM): `crates/gammity-input/tests/srt.rs`
(ffmpeg and srt-live-transmit as caller and listener, encrypted, ffmpeg caller without
`pbkeylen`, wrong passphrase, 2% loss relay), `crates/gammity-output/tests/srt.rs` (several
callers as sessions, max_clients refusal, stalled caller dropped without slowing the other,
caller reconnect, `ffprobe srt://` in both modes with passphrase) and the e2e scenarios
`tests/e2e/tests/external_peers.rs` (ffmpeg/srt-live-transmit into the SRT input, UDP ->
SRT output listener -> ffmpeg caller, file -> SRT output caller -> ffmpeg listener).

### Conclusion

- libsrt fixes everything that failed with srt-tokio: sending works as caller and as
  listener, an encrypted caller without `pbkeylen` connects, and the statistics include RTT
  and loss. No panics from the protocol stack (libsrt reports errors).
- Under 2% loss + 10 ms each way, all scenarios recover the losses; the only residual
  errors are single too-late drops at 200 ms latency by the *receiving* libsrt, which
  disappear at 400 ms. The SRT input and output are ready for task 3.2.
- Cost: C/C++ sources in the tree (~4.3 MB) and a C++ toolchain in the build (cmake, g++;
  a musl C++ cross compiler for the static release binary).
