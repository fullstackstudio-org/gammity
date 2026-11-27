# Testfixtures

Kleine, synthetische MPEG-TS-bestanden (ongeveer 2 seconden, testsrc-beeld + sinustoon), gemaakt met
ffmpeg door `scripts/gen-fixtures.sh`. Er zit geen echt uitzendmateriaal in. Opnieuw maken:

```sh
./scripts/gen-fixtures.sh
```

Andere ffmpeg-versies kunnen andere bytes opleveren. De tests in `crates/gammity-ts/tests/fixtures.rs`
controleren structuur (PID's, programmanummers, codecs, talen) en byte-exacte roundtrips van de PSI, dus na
opnieuw genereren moeten ze nog steeds slagen. De end-to-end-tests (`tests/e2e`, zie `docs/testing.md`) lezen
programma's, PID's en streamtypes uit de fixtures zelf, dus ook zij blijven slagen zolang de structuur
(één of drie programma's, een PCR per programma, video + audio) gelijk blijft. De fixtures duren bewust maar
ongeveer 2 seconden en blijven onder 1 MB; de e2e-tests herhalen ze eindeloos (met doorlopende continuity
counters) als ze een langere stream nodig hebben, dus er is geen aparte lange variant.

| Bestand | Inhoud |
| --- | --- |
| `h264_aac_spts.ts` | SPTS met ffmpeg-standaarden: tsid 1, programma 1, PMT-PID `0x1000`, H.264 (`0x1B`) op `0x100`, AAC/ADTS (`0x0F`) op `0x101`. |
| `mpeg2_mp2_spts.ts` | SPTS met tsid `0x0042`, programma `0x0102`, PMT-PID `0x0200`, MPEG-2-video (`0x02`) op `0x210`, MP2 (`0x03`, taal `nld`) op `0x211`. |
| `hevc_ac3_spts.ts` | SPTS in DVB-stijl (`-mpegts_flags +system_b`): programma `0x2001`, PMT-PID `0x0FA0`, HEVC (`0x24`) op `0xFB0`, AC-3 als private stream `0x06` met AC-3-descriptor (`0x6A`) en taal `eng` op `0xFB1`, E-AC-3 als `0x06` met E-AC-3-descriptor (`0x7A`) en taal `deu` op `0xFB2`. Elke stream heeft ook een registration-descriptor. |
| `mpts_3programs.ts` | MPTS met drie programma's, PMT-PID's vanaf `0x0300`: programma 101 (H.264 + AAC), 102 (MPEG-2 + MP2) en 103 (alleen AAC), ES-PID's vanaf `0x0400`. |
