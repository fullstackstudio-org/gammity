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
| `media_slate.png`, `media_slate.jpg`, `media_clip.mp4` | A 64x36 picture as PNG and JPEG and a 2 second 160x90 H.264/AAC MP4, for the media library tests (`crates/gammity/tests/media_library_api.rs`): made with `ffmpeg -f lavfi -i testsrc` (`-frames:v 1` for the pictures). |
| `h264_aac_spts.ts` | SPTS with ffmpeg defaults: tsid 1, program 1, PMT PID `0x1000`, H.264 (`0x1B`) on `0x100`, AAC/ADTS (`0x0F`) on `0x101`. |
| `mpeg2_mp2_spts.ts` | SPTS with tsid `0x0042`, program `0x0102`, PMT PID `0x0200`, MPEG-2 video (`0x02`) on `0x210`, MP2 (`0x03`, language `nld`) on `0x211`. |
| `hevc_ac3_spts.ts` | DVB-style SPTS (`-mpegts_flags +system_b`): program `0x2001`, PMT PID `0x0FA0`, HEVC (`0x24`) on `0xFB0`, AC-3 as private stream `0x06` with AC-3 descriptor (`0x6A`) and language `eng` on `0xFB1`, E-AC-3 as `0x06` with E-AC-3 descriptor (`0x7A`) and language `deu` on `0xFB2`. Every stream also has a registration descriptor. |
| `h264_opus_spts.ts` | SPTS made with ffmpeg 8 (libx264, libopus): 2 s, 50 pictures at 25 Hz, program 1, PMT PID `0x1000`, H.264 on `0x100`, Opus (stereo, 20 ms packets, language `eng`) as private stream `0x06` with the `Opus` registration descriptor and the Opus audio extension descriptor on `0x101`. |
| `h264cb_opus_spts.ts` | SPTS made with ffmpeg 8 by `scripts/gen-fixtures.sh` (libx264, libopus): 2 s at 25 Hz, Constrained Baseline H.264 without B-frames and an IDR picture every second on `0x100`, Opus stereo on `0x101`: what WebRTC plays without transcoding (the WHEP tests). |
| `av1_opus_spts.ts` | SPTS made by `scripts/gen-fixtures.sh` (ffmpeg with libsvtav1 and libopus, remuxed by the ignored test `make_av1_opus_fixture`): 2 s at 25 Hz, 320x180 AV1 with a key frame every second as AOM describes it for MPEG-TS (stream type `0x06`, `AV01` registration and AV1 video descriptor, start-code format) on `0x100`, Opus stereo (`Opus` registration and extension descriptor) on `0x101`. The WHEP AV1 tests. |
| `mpts_3programs.ts` | MPTS with three programs, PMT PIDs from `0x0300`: program 101 (H.264 + AAC), 102 (MPEG-2 + MP2) and 103 (AAC only), ES PIDs from `0x0400`. |
| `si_tables.ts` | DVB SI only (no PAT/PMT, no audio/video), made with TSDuck from the XML in `si_tables/`: CAT (PID `0x01`), NIT actual + other (`0x10`, with network name, service list and LCN in EACEM and NorDig v1 form), SDT actual + other (`0x11`), EIT p/f actual, p/f other and schedule `0x50` (`0x12`, with short/extended event, content and parental rating) and TDT + TOT with local time offset (`0x14`). |
| `slice_headers/` | H.264 and HEVC elementary streams (12 pictures, 320x240) with the expected end of every slice header as ffmpeg's `trace_headers` reads it (`*.headers`): x264 with weighted prediction, B-pyramid (MMCO), list modification and three slices; x264 interlaced CAVLC with two slices; x265 with wavefront entry points, weighted prediction and two slices. Made by `scripts/gen-slice-header-fixtures.sh` (other encoder versions give other bytes; regenerate both together). |

## Subtitles: `subtitles_spts.ts`

`subtitles_spts.ts` (10 s, about 350 KB) is an ffmpeg clip remuxed by a gammity test helper that adds the subtitles:
CEA-608 CC1 in the H.264 SEI (two caption pairs per frame, in presentation order; the video has B-frames), a teletext
PID `0x102` (page 888, `nld`, with X/26 accents) and a DVB subtitle PID `0x103` (`nld`, a minimal PES every 2 s). PIDs:
PMT `0x1000`, H.264 `0x100` (PCR), AAC `0x101`. The schedule of the cues is in
`crates/gammity-segment/tests/subtitle_fixture.rs`; the unit test `fixture_cues_match_the_schedule` and the e2e test
`tests/e2e/tests/subtitles.rs` check against it.

```sh
ffmpeg -f lavfi -i testsrc=size=320x180:rate=25 -f lavfi -i sine=frequency=440:sample_rate=48000 -t 10 \
  -c:v libx264 -preset veryfast -profile:v main -g 50 -keyint_min 50 -sc_threshold 0 -bf 2 \
  -b:v 250k -maxrate 300k -bufsize 600k -pix_fmt yuv420p -c:a aac -b:a 48k -ac 1 \
  -f mpegts -mpegts_flags +system_b /tmp/source.ts
GAMMITY_SUBS_SOURCE=/tmp/source.ts GAMMITY_SUBS_OUT=$PWD/tests/fixtures/subtitles_spts.ts \
  cargo test -p gammity-segment --test subtitle_fixture -- --ignored
```

After regenerating, check that the first presented PTS the helper prints is still `133200` (the e2e test uses it).
The fixture was cross-checked with other decoders (ffmpeg 9 with libzvbi, TSDuck 3.45); all show the same text:

```sh
ffmpeg -txt_format text -txt_page 888 -i subtitles_spts.ts -map 0:s:0 -f srt -   # teletext (libzvbi)
ffmpeg -f lavfi -i "movie=subtitles_spts.ts[out0+subcc]" -map 0:1 -f srt -        # CC1 (cc_dec)
tsp -I file subtitles_spts.ts -P teletext --page 888 -o ttx.srt -O drop          # teletext (TSDuck)
```

## DVB bitmap subtitles: `dvbsub_spts.ts`

`dvbsub_spts.ts` (10 s, about 370 KB) is `subtitles_spts.ts` with real DVB bitmap subtitles on PID `0x103`
(composition page 1, `nld`): three cues drawn by gammity's own DVB renderer, with Dutch, French and German accents, a
yellow second line and a cyan line at the top. The schedule is `CUES` in `crates/gammity-segment/tests/dvbsub_fixture.rs`;
the minimal PES packets of the original PID are replaced and each cue travels at the place of the minimal PES before
it, with its own PTS. Regenerate (after `subtitles_spts.ts`, or when the renderer changes):

```sh
GAMMITY_DVBSUB_OUT=$PWD/tests/fixtures/dvbsub_spts.ts \
  cargo test -p gammity-segment --test dvbsub_fixture -- --ignored
```

ffmpeg's DVB subtitle decoder shows the cues (`ffmpeg -i dvbsub_spts.ts -filter_complex "[0:v][0:s:1]overlay" ...`).
The OCR tests read it back with `GAMMITY_OCR_MODELS` set to a directory with the OCR models (`gammity models fetch --dir`).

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

The export tests (`crates/gammity-epg/tests/export.rs` and the e2e scenario `scenario_epg_export`) validate
exported guides with `xmllint --noout --dtdvalid` against the XMLTV document type definition. The DTD belongs to
the XMLTV project (`https://github.com/XMLTV/xmltv`), which is GPL-2.0 licensed, so it is not stored in this
repository. Point `XMLTV_DTD` at a local copy to enable the DTD check; without it the tests only check that the
output is well-formed XML.

## SCTE-35: `scte35_spts.ts`

`scte35_spts.ts` (12 s, about 400 KB) is an ffmpeg clip (H.264 on `0x100` with PCR, keyframes every 2 s and no
B-frames, AAC on `0x101`, PMT `0x1000`) with SCTE-35 cues on PID 500 (`0x1F4`, stream type `0x86`, `CUEI`
registration descriptor in the program loop), injected by TSDuck. Each cue is sent twice before its splice time. The
first video PTS is 127920; the cues splice on keyframes:

| Splice PTS | Cue |
| --- | --- |
| 307920 | `splice_insert`, event 100, out, `break_duration` 4 s |
| 667920 | `splice_insert`, event 100, in |
| 847920 | `time_signal`, segmentation Provider Placement Opportunity Start (`0x34`), event 200, Ad-ID `ABCD01234567`, 2 s |
| 1027920 | `time_signal`, segmentation Provider Placement Opportunity End (`0x35`), event 200 |

`scripts/gen-scte35-fixture.sh` makes it (ffmpeg 8, TSDuck 3.45): the clip, then

```sh
tsp --add-input-stuffing 1/8 -I file source.ts \
  -P pmt --service 1 --add-pid 500/0x86 --add-registration 0x43554549 \
  -P spliceinject --service 1 --files 'cues/*.xml' --wait-first-batch \
     --start-delay 1500 --inject-count 2 --inject-interval 500 \
  -P filter --negate --pid 0x1FFF \
  -O file scte35_spts.ts
```

`spliceinject` replaces null packets, hence the stuffing that is removed again afterwards. The XML of the cues is in the
script. Check the result with:

```sh
tsp -I file scte35_spts.ts -P splicemonitor --display-commands -O drop
tstables --pid 500 scte35_spts.ts
```

The tests (`crates/gammity-core/tests/scte35.rs`, `crates/gammity-segment/src/scte35_tests.rs`,
`tests/e2e/tests/scte35.rs`) list the splice PTS values as constants; regenerating must keep them.
