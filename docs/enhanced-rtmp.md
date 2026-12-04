# Enhanced RTMP (H.265 and AV1 over RTMP)

Classic RTMP (FLV) only knows H.264 and AAC. Enhanced RTMP (the Veovera "E-RTMP" extension, used by OBS 30 and
newer, ffmpeg 6.1 and newer and YouTube) adds codecs that are named by a FourCC. gammity speaks it everywhere it
speaks RTMP: publishers sending to an RTMP listener input, a caller input pulling from a server, push outputs and the
RTMP play endpoint ([rtmp.md](rtmp.md)). Nothing needs to be configured: the codec is taken from the FourCC of the
media, and for a push output from the video of the stream.

## Codecs

| Codec | FourCC | Input (RTMP to TS) | Output (TS to RTMP) |
|---|---|---|---|
| H.264 | `avc1` (or classic codec id 7) | stream type 0x1B | classic FLV, as before |
| H.265 / HEVC | `hvc1` | stream type 0x24 | enhanced RTMP `hvc1` |
| AV1 | `av01` | stream type 0x06, AOM "AV1 in MPEG-2 TS" (below) | enhanced RTMP `av01` |
| VP9 | `vp09` | not supported: the video track is ignored and the reason is logged | not possible (not in a TS) |
| AAC | classic sound format 10, or `mp4a` | ADTS, stream type 0x0F | classic FLV, as before |
| Opus, AC-3, E-AC-3, FLAC, MP3 over enhanced RTMP | `Opus`, `ac-3`, `ec-3`, `fLaC`, `.mp3` | not supported: the audio track is ignored and the codec is logged | not sent |

Multitrack enhanced RTMP (several video or audio tracks in one connection) is not supported: the track is ignored and
logged. ModEx extensions (for example the nanosecond timestamp offset) are skipped; the millisecond timestamps are
used.

## AV1 in the transport stream

gammity carries AV1 in MPEG-TS as the AOM specification "Carriage of AV1 in MPEG-2 TS" defines it:

- `stream_type` 0x06 (private PES), `stream_id` 0xBD, a registration descriptor with `AV01` and the AV1 video descriptor
  (tag 0x80: profile, level, tier, bit depth and chroma format from the sequence header; "no HDR/WCG indication") in
  the PMT;
- one temporal unit per PES, in the start-code format: every OBU behind a start code `0x000001`, with emulation
  prevention bytes, and with its `obu_size` field (the specification recommends it). Temporal delimiters are left out
  (allowed);
- the sequence header OBU in front of every key frame (from the `av1C` record of the publisher when the key frame
  does not carry one itself);
- AV1 frames have no composition time over RTMP: PTS and DTS are the RTMP timestamp.

On the way out (push and play), the PES goes back to the low-overhead format (OBUs with size fields, a temporal
delimiter first, as ffmpeg and OBS send it), the sequence header gives the `av1C` record of the `SequenceStart`, and
`onMetaData` carries the size and `videocodecid` 1635135537 (`av01`). A stream whose PMT shows AV1 without the `AV01`
registration descriptor is not recognised as AV1.

Within gammity an AV1 stream is a private-data PID with the `AV01` registration. Outputs that pass the transport
stream on (HTTP-TS, UDP, SRT) and the RTMP outputs carry it; HLS (fMP4 and TS) and DASH package it, cut at its key
frames ([AV1 encoding](av1.md#outputs)). Previews and quality checks do not know AV1. AV1 from a transcoder is
rewritten into this format first (ffmpeg 8 writes plain private data). Many players and analysers (ffmpeg up to 9.0
included) do not read AV1 in MPEG-TS yet; over RTMP and in fMP4 they do.

## Why VP9 is not supported

There is no standard mapping of VP9 into MPEG-TS (no stream type, no registration descriptor that decoders know), and
gammity's streams are transport streams from input to output. A VP9 publisher therefore cannot be turned into a
stream that other tools or gammity's own outputs could read. Publishing VP9 logs "video codec VP9 (vp09), which has no
standard MPEG-TS mapping, is not supported; the video track is ignored"; the audio still goes through. Send H.264,
H.265 or AV1 instead.

## Codec negotiation (`connect`)

Enhanced RTMP clients name the codecs they want in the `connect` command (`fourCcList`, `videoFourCcInfoMap`), and
servers may name what they accept in their reply.

- **gammity as a server** (listener inputs, the play endpoint): when a client announces enhanced RTMP, the reply names
  `av01`, `hvc1` and `avc1` (`fourCcList`, and `videoFourCcInfoMap` with CanForward) and `capsEx` with ModEx.
- **Caller input**: `connect` asks for `av01`, `hvc1` and `avc1`.
- **Push output**: for H.265 or AV1 the `connect` announces that one codec (`fourCcList` and `videoFourCcInfoMap` with
  CanEncode); H.264 sends the classic `connect` unchanged. Then:
  - the server names its codecs and this one is among them (or `*`): the publish goes on;
  - the server names its codecs without this one: nothing is published; the output status is `failed` with
    "the RTMP server does not accept AV1 (av01) video: its connect reply lists hvc1, avc1" (H.265 likewise), and the
    output tries again after `reconnect_s` as for every failure;
  - the server names no codecs (many servers do not): the publish is tried anyway; a server that then refuses shows
    its refusal with "(the stream is AV1 over enhanced RTMP, which the server may not accept)";
  - the stream changes to another enhanced codec while connected (an input switch from H.264 to AV1, for example):
    the output connects again, so the new codec is announced.

There is no setting to turn enhanced RTMP off for old receivers: an H.264 stream is always sent in the classic layout,
and a server that cannot take H.265 or AV1 cannot use those streams in any layout.

## Interoperability notes

- **OBS 30 and newer** (Settings, Stream, Service "Custom", Server `rtmp://<host>/live`, stream key
  `<name>?key=<key>`; Settings, Output, encoder AV1 or HEVC, for example SVT-AV1, NVENC AV1/HEVC, Apple VT HEVC):
  OBS publishes enhanced RTMP with `fourCcList` in `connect`, the format gammity's input parses. Keep the keyframe
  interval at 1 to 2 s.
- **ffmpeg 6.1 and newer**: `-c:v libx265` or `-c:v libsvtav1` (or a hardware encoder) with `-f flv` publishes
  enhanced RTMP; add `-rtmp_enhanced_codecs av01` (or `hvc1`) to announce the codec in `connect` like OBS does.
  `ffplay`/`ffprobe rtmp://<host>/live/<name>` play H.265 and AV1 from gammity's play endpoint.
- **YouTube** accepts H.265 and AV1 over enhanced RTMP(S) on its ingest (`rtmps://a.rtmps.youtube.com/live2`); use a
  push output with `key`. A YouTube ingest that does not take the codec of the stream shows up as the `failed`
  status above.
- Ingests that accept H.264 only need a stream transcoded to H.264 ([transcoding](transcoding.md)).

## What is verified how

- With ffmpeg 9.0 on macOS, in the automated loopback test (`crates/gammity/tests/rtmp_enhanced_loopback.rs`): H.265
  (with B-frames) published by gammity's RTMP client and AV1 published by ffmpeg itself (`-rtmp_enhanced_codecs`) go
  through an RTMP listener input, an RTMP push output and a second listener input; the result has the right stream
  types and descriptors, the H.265 TS decodes with ffprobe and ffprobe decodes both codecs when it plays the second
  stream from gammity's RTMP play endpoint. The test is skipped when ffmpeg lacks libx265 or libsvtav1.
- Byte layouts of ffmpeg 9.0 (`av1C`, CodedFrames without composition time, the metadata packet) are fixtures of the
  unit tests.
- Not verified against OBS, YouTube or a hardware decoder that reads AOM AV1-in-TS; the notes above follow their
  published behaviour.
