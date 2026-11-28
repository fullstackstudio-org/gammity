# Test fixtures

Small, synthetic MPEG-TS files (about 2 seconds, testsrc picture + sine tone), made with ffmpeg by
`scripts/gen-fixtures.sh`. They contain no real broadcast material. To regenerate:

```sh
./scripts/gen-fixtures.sh
```

Other ffmpeg versions may produce different bytes. The tests in `crates/gammity-ts/tests/fixtures.rs` check
structure (PIDs, program numbers, codecs, languages) and byte-exact PSI roundtrips, so they must still pass
after regenerating. The end-to-end tests (`tests/e2e`, see `docs/testing.md`) read programs, PIDs and stream
types from the fixtures themselves, so they keep passing as long as the structure (one or three programs, one
PCR per program, video + audio) stays the same. The fixtures are deliberately only about 2 seconds long and
stay below 1 MB; the e2e tests loop them endlessly (with continuous continuity counters) when they need a
longer stream, so there is no separate long variant.

| File | Contents |
| --- | --- |
| `h264_aac_spts.ts` | SPTS with ffmpeg defaults: tsid 1, program 1, PMT PID `0x1000`, H.264 (`0x1B`) on `0x100`, AAC/ADTS (`0x0F`) on `0x101`. |
| `mpeg2_mp2_spts.ts` | SPTS with tsid `0x0042`, program `0x0102`, PMT PID `0x0200`, MPEG-2 video (`0x02`) on `0x210`, MP2 (`0x03`, language `nld`) on `0x211`. |
| `hevc_ac3_spts.ts` | DVB-style SPTS (`-mpegts_flags +system_b`): program `0x2001`, PMT PID `0x0FA0`, HEVC (`0x24`) on `0xFB0`, AC-3 as private stream `0x06` with AC-3 descriptor (`0x6A`) and language `eng` on `0xFB1`, E-AC-3 as `0x06` with E-AC-3 descriptor (`0x7A`) and language `deu` on `0xFB2`. Every stream also has a registration descriptor. |
| `mpts_3programs.ts` | MPTS with three programs, PMT PIDs from `0x0300`: program 101 (H.264 + AAC), 102 (MPEG-2 + MP2) and 103 (AAC only), ES PIDs from `0x0400`. |
| `si_tables.ts` | DVB SI only (no PAT/PMT, no audio/video), made with TSDuck from the XML in `si_tables/`: CAT (PID `0x01`), NIT actual + other (`0x10`, with network name, service list and LCN in EACEM and NorDig v1 form), SDT actual + other (`0x11`), EIT p/f actual, p/f other and schedule `0x50` (`0x12`, with short/extended event, content and parental rating) and TDT + TOT with local time offset (`0x14`). |

## Regenerating `si_tables.ts`

`si_tables.ts` does not come from `scripts/gen-fixtures.sh` but from TSDuck (tested with 3.45). Each XML file
in `si_tables/` belongs to one PID. The character set differs per file so the tests see every DVB text form:
by default TSDuck picks a single-byte table per string (ISO 6937 or an ISO 8859 part with selector, e.g.
`0x0B` for 8859-15 and `0x09` for 8859-13), the EIT-other file uses UTF-8 (`0x15`) and the schedule file
ISO 8859-15.

```sh
cd tests/fixtures/si_tables
for f in nit sdt eit_pf_actual tdt_tot cat; do tstabcomp -o /tmp/$f.bin $f.xml; done
tstabcomp --default-charset UTF-8 -o /tmp/eit_pf_other_utf8.bin eit_pf_other_utf8.xml
tstabcomp --default-charset ISO-8859-15 -o /tmp/eit_schedule_latin9.bin eit_schedule_latin9.xml
cd /tmp
tsp -I null 300 \
  -P inject --pid 0x01 --inter-packet 15 cat.bin \
  -P inject --pid 0x10 --inter-packet 12 nit.bin \
  -P inject --pid 0x11 --inter-packet 12 sdt.bin \
  -P inject --pid 0x12 --inter-packet 5 eit_pf_actual.bin eit_pf_other_utf8.bin eit_schedule_latin9.bin \
  -P inject --pid 0x14 --inter-packet 12 tdt_tot.bin \
  -P filter --negate --pid 0x1FFF \
  -O file si_tables.ts
tstables --all-once si_tables.ts   # check
```

`crates/gammity-ts/tests/si.rs` parses every section in this file and checks that serializing it again
gives the same bytes, plus the decoded content (names, texts, LCNs, times).

The other direction was checked with TSDuck too: the ignored test `dump_generated_tables_for_tsduck` writes a
TS with SDT, NIT, EIT p/f + schedule, TDT and TOT built by gammity itself; `tstables --all-sections` reads it
without errors and shows the same texts (UTF-8, ISO 8859-15 and ISO 6937 with the euro sign at `0xA4`).

```sh
GAMMITY_SI_DUMP=/tmp/ours.ts cargo test -p gammity-ts --test si dump -- --ignored
tstables --all-sections /tmp/ours.ts
```

## Keyframes

`keyframes_match_ffprobe` in `crates/gammity-ts/tests/si.rs` compares keyframe detection with
`ffprobe -show_frames -select_streams v -show_entries frame=key_frame,pkt_pos` (ffmpeg 9.0.1) on the H.264,
HEVC and MPEG-2 fixtures. The expected values (number of frames and the `pkt_pos` of every keyframe) are in
the test, so CI does not need ffprobe. `pkt_pos` is the offset of the TS packet in which the frame's PES
starts; the scanner reports that packet, so the comparison is exact (no tolerance). After regenerating the
fixtures, determine these values again with ffprobe.

## XMLTV DTD

`xmltv/xmltv.dtd` is the XMLTV document type definition, used by the export tests
(`crates/gammity-epg/tests/export.rs` and the e2e scenario `scenario_epg_export`) to check with
`xmllint --noout --dtdvalid` that an exported guide is valid XMLTV. It is a verbatim copy of `xmltv.dtd` from the
XMLTV project (`https://github.com/XMLTV/xmltv`, last changed in commit `b424ef7`, 2023-04-20).

Licence: the XMLTV project is licensed GPL-2.0 (the DTD file has no notice of its own). The file is test data only:
it is not compiled into, linked with or shipped in the gammity binary. If a GPL-2.0 file in this repository is a
problem for the licence of the repository, remove it and fetch it in the tests instead.
