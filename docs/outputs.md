# Outputs

Every stream sends its processed transport stream to its `outputs`. The output types and their fields are in the
schema (`schema/gammity.schema.json`) and in the dashboard; this page covers what applies to all of them.

## Component filters

Per output you decide which components of the stream travel on, **by type**: the EPG, ad markers, teletext, an audio
language, the clock tables. A filter follows the PMT, so when the provider moves a component to another PID the filter
still applies. (`processing.drop_pids` and `processing.keep_pids` act on the stream itself, for every output alike, and
also take PID numbers.)

```json
{ "type": "udp", "id": "headend", "address": "239.255.10.1", "port": 1234,
  "filter": { "drop": ["eit_schedule", "scte35", "audio:eng"] } }
```

```json
{ "type": "http_ts", "id": "lean", "filter": { "keep": ["video", "audio:nld", "sdt", "eit_pf"] } }
```

- `drop` removes the listed components; `keep` removes everything that is not listed. Use one of the two. The PAT, the
  PMT and the PCR always pass. With `keep` this includes the tables: list `sdt`, `eit_pf`, `tdt`, ... to keep them.
- A filter only removes, it never adds. It is applied after the stream's processing, so it cannot bring back what the
  processing removed.
- `filter` exists on every output that carries a transport stream: `udp` (and RTP), `srt`, `http_ts`, `hls`,
  `dash`, `rtmp`, `icecast` (before the audio is taken out), `http_push`, `modulator` and `link`. On a `preview` it is
  an error.

### The components

| Component | What it is |
|---|---|
| `video`, `audio`, `subtitle`, `teletext` | Every stream of that kind. |
| `audio:<lang>`, `subtitle:<lang>` | Streams of that kind in a language (ISO 639-2, lowercase: `audio:nld`). |
| `audio#<n>` | The n-th audio stream of the PMT the output sees, counted from 0. |
| `scte35` | SCTE-35 ad markers (stream type `0x86`). |
| `data` | Every other private data stream. |
| `codec:<name>` | Streams of one codec (`codec:ac3`, `codec:hevc`, ...). |
| `eit` | Both EIT kinds: `eit_pf` (present/following, tables 0x4E/0x4F) and `eit_schedule` (0x50..0x6F). |
| `sdt` | The SDT (actual and other). A BAT on the same PID stays. |
| `nit` | The NIT, and the network entry of the PAT. |
| `tdt`, `tot` | The time and date table and the time offset table. |
| `ca` | Conditional access: the CAT, the ECM and EMM PIDs and every CA descriptor in the PMT (`cat` is another name). |

PID numbers, `pmt` and `pcr` are refused: a filter selects by type.

### What the filter keeps consistent

- The PMT loses the removed streams. When the last SCTE-35 stream goes, the program's `CUEI` registration descriptor
  goes with it. With `ca` removed the PMT carries no CA descriptor.
- When a removed stream carries the PCR (for example the video), the PCR keeps flowing on its PID as adaptation-only
  packets, so the program keeps its clock. Removing the video is allowed but warned about.
- The SDT keeps its services but clears `EIT_present_following_flag` or `EIT_schedule_flag` when that EIT kind is
  removed, so a receiver does not wait for it.
- EIT p/f and schedule, TDT and TOT are removed section by section; the other tables on their PIDs stay.
- A rewritten table gets a new version (its input version plus a fixed step that depends on the filter) and a new CRC;
  its repetitions are identical. A table the filter does not change passes byte for byte, and a chunk that holds
  nothing the filter touches is passed on without a copy.
- A filter that removes streams waits for the PMT before it lets a stream through (at most 2 s): a removed component
  never leaks at the start of a connection.

Changing an output's filter restarts that output only. On the link the filter of the `link` output and of every peer
apply too, see [link.md](link.md#component-filters); for the cluster see [cluster.md](cluster.md#component-filters).

### Validation

- `keep` and `drop` together: error.
- An unknown component (or a PID number): the config does not load, with the list of valid names.
- A filter on a `preview` output: error.
- A filter that removes the video of a transport stream (or keeps no video): warning.
- A component listed twice: warning.

### The dashboard

On a stream's **Outputs** tab the panel **Forward downstream** has one row per component kind (EPG present/following,
EPG schedule, ad markers, teletext, subtitles, audio and subtitle languages, CA, time, NIT) and one column per
output, the cluster and every link peer. A checkbox per output and for the cluster edits that filter (only `drop`
filters are edited there; a `keep` filter shows as such and is edited in the output's form). The link columns show
what each peer gets: the stream's processing, the `link` output's filter and the peer's own filter together. As
always, nothing is written before the review dialog.
