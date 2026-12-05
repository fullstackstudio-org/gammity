# Changelog

All notable changes to gammity are documented in this file. The format is based on
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/), and gammity follows
[Semantic Versioning](https://semver.org/spec/v2.0.0.html). The release procedure is described in
[docs/releasing.md](docs/releasing.md).

## [Unreleased]

### Fixed

- **A `dvb` input without `pnr` carried only the first program, not the whole transponder** ([docs](docs/dvb.md#a-whole-transponder-as-one-stream)). The docs promised the whole multiplex, but the rebuilt PSI described one program; only `processing.psi.mode: "passthrough"` gave everything. `psi.mode` has a new default, `auto`: a stream whose enabled inputs are all `dvb` inputs without `pnr` (and without their own `descramble`) and that needs no rebuilt tables (no `epg`, `transcode`, `scramble`, and `processing` holds nothing but `drop_pids`) now passes the PSI through. Mixed input kinds keep the rebuilt tables, as does an explicit `"regenerate"`. The config check warns about a `dvb` input without `pnr` on a stream that rebuilds its PSI. This changes what such a stream sends (listed under changed defaults for `streams[].processing.psi.mode`; write `"regenerate"` to keep the first program only).
- **An input that came back after an outage showed CC errors and a PCR jump** (a lost DVB lock on a stream without a backup). With no second input there was no switch, so nothing re-synchronised the output: its continuity counters broke and the PCR jumped (15 s in the field) without a `discontinuity_indicator`, which TR 101 290 1.4 and 2.3.b report. When the input on air delivers data again after its `no_data` window, the pipeline now treats it like a switch to the same input: the counters of every PID continue, the time base continues (`timestamps: continuous`) or, with `timestamps: passthrough`, the PCR PID gets an adaptation-only packet with the `discontinuity_indicator` and the first PCR packet after it carries the indicator itself. The same flag on the first PCR packet now follows every input switch and restart with passthrough timestamps.
- **An imported config can be saved as an import** ([docs](docs/import.md#api)). `PUT /config?origin=import` saves the config that `POST /import/{platform}` converted with the cause `import`: the config history (**Import**), `config.validate` and `config.changed` say `import` instead of `api`. The `import` origin of a `config_changed` endpoint was accepted but never sent before. Another `origin` value is `400 bad_origin`.
- **`POST /hooks/test` of a `source_discover` endpoint screens host names like a real run** ([docs](docs/hooks-source-discover.md#status)). A host name that `allowed_hosts` does not list exactly is looked up, and a channel whose name resolves to a local, link-local or multicast address, or does not resolve, counts as skipped, as in the run itself. The new detail **Hosts skipped** names those hosts and why. Nothing is stored.
- **`scte35.decide` works on a stream transcoded inline** ([docs](docs/hooks-scte35-decide.md#which-breaks-are-asked-about)). The cues of such a stream arrive on its internal part `<id>~source`, which the binding lookup did not know, so the hook was never asked. They now belong to the stream: the hook is asked with the stream's own id, a `slate` or `replace` switches the inputs in front of the transcoder, and cues on the renditions are not asked about twice.
- **`POST /hooks/test` of a `source_discover` endpoint screens host names like a real run** ([docs](docs/hooks-source-discover.md#status)). A host name that `allowed_hosts` does not list exactly is looked up, and a channel whose name resolves to a local, link-local or multicast address, or does not resolve, counts as skipped, as in the run itself. The new detail **Hosts skipped** names those hosts and why. Nothing is stored.
- `GET /hooks` shows the queue of every notify endpoint (`session_events`, `record_done`, `config_changed`) from the moment gammity starts. On a busy machine the queue was missing for a moment after the start, until the sweep of old spools had finished; events of that moment were dropped as well.
- **`scte35.decide` works on a stream transcoded inline** ([docs](docs/hooks-scte35-decide.md#which-breaks-are-asked-about)). The cues of such a stream arrive on its internal part `<id>~source`, which the binding lookup did not know, so the hook was never asked. They now belong to the stream: the hook is asked with the stream's own id, a `slate` or `replace` switches the inputs in front of the transcoder, and cues on the renditions are not asked about twice.
- **`POST /hooks/test` of a `source_discover` endpoint screens host names like a real run** ([docs](docs/hooks-source-discover.md#status)). A host name that `allowed_hosts` does not list exactly is looked up, and a channel whose name resolves to a local, link-local or multicast address, or does not resolve, counts as skipped, as in the run itself. The new detail **Hosts skipped** names those hosts and why. Nothing is stored.

## [0.8.3] - 2026-12-05

Cluster alignment: the same channel at the same moment on every server (also radio, scrambled channels, input
switches and the hot-standby pair), hooks round 3 (input choice, ad breaks, viewer redirects, stream metadata, alert
enrichment, recording and config notifications), programme files in the DVR, and fixes from a DVB field test.

### Upgrade notes

- **Viewer countries (GeoIP) are now off by default.** If you use the country of sessions, add
  `"geoip": {"enabled": true}` under `settings`; gammity logs a changed-default warning at start when this applies.
- **The shipped systemd unit sets `MIMALLOC_ARENA_EAGER_COMMIT=0`.** An installed unit is not replaced by itself:
  run `gammity service install --force` (it keeps a backup) or add the line with `systemctl edit gammity`.
- **Config files with `align` or `settings.align` do not load in an older gammity.** Remove them before you downgrade,
  and update every server of an aligned channel.

### Added

- **`alert.enrich` on the Teams, PagerDuty and Opsgenie exporters** ([docs](docs/hooks-alert-enrich.md#where-the-fields-end-up)). The three exporters that arrived after hooks round 3 accept `enrich` like the webhook, Slack, Telegram and e-mail exporters (`hook`, `may_suppress`, checked by the config check against the `alert_enrich` endpoints). The fields the hook adds show up natively: extra facts on the Teams card (escaped as Markdown, 512 characters per value), `custom_details` of a PagerDuty incident and `details` of an Opsgenie alert (512 characters per value), never over a key the alert already has (`extra_<key>` then), and `{{extra.<key>}}` works in their templates. `suppress` drops the alert only with `may_suppress`; the status, the `/metrics` counters (`enriched`, `enrich_suppressed`, `enrich_failed`), the test button and the dashboard form (**Add details from a hook**) are the same as for the other exporters.
- **Cluster alignment: the same channel at the same moment on every server** ([docs](docs/alignment.md)). A channel that runs on several servers arrives at each of them at a different moment (a DVB server 12 s behind another, a CDN input 30 s behind both), so a viewer or balancer that changes server, or a failover between servers, sees a jump or a repeat. `streams[].align` (defaults in `settings.align`) makes the servers you choose send the same picture at the same moment:
  - **A minimum and a maximum instead of a fixed delay** (`min_s` 2, `max_s` 30): the server that receives the content last buffers its minimum, every other server buffers as much more as it is ahead, up to its maximum, and never more. The group's target is sticky (a server that fails, leaves or returns moves nothing), rises by itself only when a server stays behind (`retarget: auto`, guarded: after `raise_after_s`, at most once per ten minutes, never above the smallest maximum of the servers that fit) and falls only on request (**Tighten**). A change of the target is carried out by all servers at the same picture and the same moment. `with` names the servers and groups to align with (like `from` of a `gammity` input), `key` joins channels with different ids.
  - **A playout buffer at the end of the stream task**, in front of every output, the DVR and the pulls of other servers, so it works for every input type (also a DVB adapter that streams share). Pictures are placed on a schedule by content: a server that deviates (an outage, an input switch, a late start) is put back by a wait or a skip at a keyframe, without touching the others; timestamps and counters stay continuous across every step. A stable input keeps its buffer in front of the failover and its delay counts as the server's smallest delay, so no second is held twice.
  - **Every server says where it stands**: `aligned`, `converging`, `behind` (`too_far_behind`, with the seconds it lacks), `ahead` (`max_reached`, `byte_cap`), `alone`, `no_plan`, `different_source`, `unsupported`, `fed_by_member`, `no_memory` or `off`.
  - **A decider on the controller** exchanges plans and facts with every member once a second over one new signed route, `POST /cluster/v1/align/exchange`, and keeps a clock offset per member from the exchange with the smallest round trip, so alignment needs no NTP and shows a bound for the error of every clock. Plans are fenced by the controller's term; a member keeps its plan when it hears no decider, a new controller moves nothing, and plans and last lags persist in `<data_dir>/align/plans.json`. A node without the route is left out (`unsupported`) and joins when it is upgraded.
  - **API, events and metrics**: an `align` block in `GET /streams/{id}/status`, `GET /streams/{id}/align`, `GET /cluster/align`, `POST /streams/{id}/align/retarget` and `POST /cluster/align/retarget` (operators and above, audited), the WebSocket topic `align`, the alert events `align_lost`, `align_restored` and `align_retarget`, and the metric families `gammity_stream_align_*` and `gammity_cluster_align_clock_bound_seconds`. See [api.md](docs/api.md#cluster-alignment).
  - **Dashboard**: the section **Align across servers** on the stream's Cluster tab (the live line, the table of the servers and **Tighten**), the bulk recipe **Align across servers**, the tab **Alignment** under Nodes (every aligned channel with its aligned count, target, spread and worst error, the clock bound of every server, bulk **Tighten**) and the group **Alignment defaults** under Settings, Link & cluster.
  - **Radio and scrambled channels align too** ([docs](docs/alignment.md#radio-and-scrambled-channels)): a channel without clear video is identified by a grid of its PCR (the first PCR packet at or after every half second, with a digest of that packet) instead of keyframes, and steps at those points. Only a stream without any PCR is `unsupported` (new reason `no_pcr`). The samples travel in a new field of the exchange (`pcr_samples`) that a controller of stage 1 ignores, so in a mixed cluster those channels stay `no_plan` until the controller is upgraded. Stable mode cuts such channels on the same grid.
  - **Switches between inputs of the same content join the content** ([docs](docs/alignment.md#switching-inputs-without-a-jump)): on an aligned stream the input on air stops right before a keyframe (radio and scrambled channels: a packet of the PCR grid) and the new input starts at exactly that point, its overlap and its audio trimmed with it, so a manual switch, a return or a failover while the old input still delivers neither repeats nor skips content, with continuous and with passthrough timestamps. The new option `cover_backups` (in `settings.align` and `streams[].align`) lets the buffer learn the lag of every input while it is on air and hold that much more, so a switch to a lagging input does not pause either; the status reports it as `cover_ms` (part of `floor_ms`). A failover after the input on air stopped still cuts as before.
  - **The hot-standby pair aligns too** ([docs](docs/alignment.md#the-hot-standby-pair)): the active node is the decider and the passive node takes plans only from its active peer (`409 not_decider` otherwise); a pair never asks a controller, so one stream never has two deciders. A switch hands the decider over without moving the target: the new active node adopts the plan the members apply. Measured in the integration test (two processes on one machine, nodes 3 s apart in their input): after a manual switch and one back the output continued within 2.5 ms of the old node's content position, with about 0.4 s without packets. The validation warning that alignment had no effect on a pair is gone.
  - **A memory budget per server**: all playout buffers of a server share `settings.align.memory_mb` (default 1024, 64 to 65536 MB). A stream whose buffer would need more than is left plays with its minimum delay and reports `no_memory` (raising `align_lost` once and `align_restored` when room is free) instead of growing without bound.
  - **The balancer sends viewers of an aligned channel to aligned servers first**: a server whose stream is behind or ahead of its plan is ranked after the others (reason `unaligned`), never excluded, and the balancer view shows per server how many aligned streams are not aligned.
  - **The same encode with other timestamps aligns too** ([docs](docs/alignment.md#the-same-encode-with-other-timestamps)): a server that receives the channel through a hop that restamps it (a provider's remux, a relay that rebases timestamps, a gammity relay with `continuous` timestamps after it failed over) is matched on the digests of a run of eight keyframes alone, with one PTS difference taken around the 33-bit wrap, and its plan carries a PTS shift (`pts_shift` of the exchange) so its buffer places content by the plan's timestamps. A restart of the hop with another offset is a new generation that keeps the target and every delay. A difference closer than five minutes to zero or to the old one (which content that repeats within the history, a loop, would also give) is taken only with evidence: the other server recorded those moments and has other pictures there. So a relay that moves its timestamps by frames to seconds when it fails over is followed through every failover. Contradicting matches are resolved by the ones most servers confirm; a server off the plan's timestamps for a minute forgets its old shift. A picture that does not change (same digest at every keyframe) and radio or scrambled channels (matched on their PCR) are not matched this way and stay `different_source`, as is another encode. Servers report that they apply shifts (`applies_pts_shift`); an older server is never given a shift, so a mixed cluster never misplaces content. A member that held its delay without a decider now keeps a shifted plan's timestamps correctly. Measured in the integration test: the server behind the hop aligned 6 s after the last source started and sent every keyframe within 6.5 ms of the others after its timestamps wrapped (three runs); when the hop moved its timestamps by 1.3 s it was aligned again 10 s later with the same target and delays.
  - **Alignment needs channels from the same encode**; other encodings of the same programme come later. Measured on the Linux test VM: three servers fed the same live encode through relays that delay it by 0, 5 and 11 s send every keyframe within 12 ms of each other over ten minutes with `tolerance_ms` 50 (also within 12 ms with the default 100, over four runs of 100 s; within 98 ms with 250), and a restarted server holds its output back until it has its plan (at most 8 s) and then sends its first keyframe within 6 ms of the others ([docs/alignment.md](docs/alignment.md#measured)). The example [examples/align.json](examples/align.json) writes the servers as `nodes[]`.
- **Cluster-wide stream list** ([docs/cluster-streams.md](docs/cluster-streams.md)). In a cluster the Streams page
  shows every stream with its state, bit rate, viewers and role on every node, with a node filter (All nodes, one
  node, or this server's own list) and Open, Restart and Turn on/off for a stream on any node from the one list.
  Actions on another node go over the signed cluster link and are recorded in the audit logs of both nodes; they need
  the operator role. A standalone server looks as before. API: `GET /api/v1/cluster/streams` and
  `POST /api/v1/cluster/nodes/{id}/streams/{stream}/{start|stop|restart}`.

- **Hooks round 3 in the status API, the test route and the metrics.** `GET /hooks` knows the seven new endpoint types and their bindings (`select:<stream>`, `scte35:<stream>`, `balancer`, `exporter:<id>`; a `record_done` or `config_changed` endpoint shows its queue like `session_events`), and an `input_select` endpoint lists, per stream that asks it, what it advised, until when, how many questions it was asked and how many gave no usable answer. `POST /hooks/test` sends one sample request for each of them and summarises the answer without a value: the input an advice prefers, what a sample ad break would do, the node or the host of the base URL a redirect would use, how many streams a metadata answer names, the names of the fields an enrich answer sets (and whether a `suppress` would count), and one marked batch for `record_done` and `config_changed` (not spooled, not counted). The failover state of a stream (`backup`) gains `external`: the preference of an `input_select` hook or the ad break of a `scte35_decide` hook, with the hook, the input, the end and whether it is on air. The balancer view has a `redirect` block with the counters of the `play_redirect` hook by outcome (`hook`, `cached`, `default`), its decisions and counters can have the reason `hook`, and the exporter status in `GET /monitoring` shows `enriched`, `enrich_suppressed` and `enrich_failed`. New metric families: `gammity_cluster_balancer_hook_decisions_total{outcome}`, `gammity_hook_select_questions_total` and `gammity_hook_select_failed_total{hook,stream}` and `gammity_alert_enrich_total{exporter,hook,result}`. The stream events `ad_break_start` and `ad_break_end` are named in the API schema.
- **Docs for hooks round 3**: a page per hook ([input.select](docs/hooks-input-select.md), [scte35.decide](docs/hooks-scte35-decide.md), [play.redirect](docs/hooks-play-redirect.md), [stream.metadata](docs/hooks-stream-metadata.md), [alert.enrich](docs/hooks-alert-enrich.md), [record.done](docs/hooks-record-done.md) and [config.changed](docs/hooks-config-changed.md)), each with its configuration, request and answer, failure behaviour, status, metrics, test button and an example in PHP and Python, and the pages that touch them ([hooks.md](docs/hooks.md), [failover.md](docs/failover.md), [cluster.md](docs/cluster.md), [scte35.md](docs/scte35.md), [alerts.md](docs/alerts.md), [dvr.md](docs/dvr.md), [api.md](docs/api.md)). The session hook documents the `viewer` field of a session record. The config option `include` of a `config_changed` endpoint is documented as reserved: both values send the same event today, with the origin, the actor and the revision and no config content.

- **DVR programmes: export a programme and write a file per programme** ([docs](docs/dvr-programmes.md)). A stream with a DVR archive and a guide channel splits its recording into the programmes of the guide:
  - **Export one programme as TS or MP4.** The programmes list (`GET /streams/{id}/dvr/programmes`) adds `mp4_url` next to `url` and `clip_url`, and `gaps` (the parts of a partly recorded programme that are missing); `programme-{unix}.mp4` redirects to the MP4 download of the programme on air at that moment, like `.m3u8` and `.ts`.
  - **Padding before and after.** `streams[].dvr.epg_padding_after_s` sets the padding after a programme apart from `epg_padding_s` (default: the same).
  - **A file per finished programme** (`streams[].dvr.programme_files`, off by default): TS or MP4, in `<data_dir>/programmes/<stream>/<day>/<time>-<title>.<ext>` (or `dir`), kept `retention_h` hours (default a week). A programme is written a minute after its padded end, from what the archive holds; a restart neither repeats nor loses programmes.
  - **`record.done` with unit `programme`** for every file written, with the title, the guide times, the EPG source and channel, the checksum and whether the programme was fully recorded. An endpoint without `units` gets programmes for the streams that write them and extents for the others.
  - **Dashboard**: the DVR tab lists the recorded programmes of the shown part of the timeline with **Play**, **TS** and **MP4**, and has a section **Programme files** (format visible, retention and directory under More options).

- **Hooks round 3 in the dashboard.** Settings, Hooks offers the seven new kinds (which input to prefer, what to do with an ad break, where to send a viewer, names and logos of streams, more detail for an alert, a recording is sealed, every config change), each asking for the address only, and the hook status shows what each one steers (the streams that ask it, the balancer, the exporters), what an `input_select` hook told each stream, the queue of the two notify kinds, and a **Test** button per hook with a stream to pick for the two that work on a stream. The bindings sit under More options of the place they steer: the stream's Inputs (**Let a hook choose the input**, with two or more inputs; the input list shows "Preferred by hook x" with the time left), Processing (**Ad breaks: ask a hook** with the input to show during a break), Settings, Cluster (**Ask a hook where to send viewers**) and an alert exporter (**Add details from a hook**, the suppress switch off). The Balancer page shows how often the hook chose, an earlier answer was used or the balancer chose itself, and the reason "Chosen by a hook"; the exporter status counts alerts with details, held back by the hook and sent as they were because it failed; the stream events know `ad_break_start` and `ad_break_end`. Provisioning gets a second kind of source, **Names and logos from a CMS**, which asks for the address only.

### Fixed

- **"Servers without alignment" no longer lists capable servers that run no aligned channel.** Each node now says in its cluster status whether it supports alignment (`align`); the cluster alignment page lists only nodes that report no support (older versions send no flag) or members reported `unsupported`, and nothing for a node whose status is not known yet.
- **A node with `storage_sync: false` no longer answers a direct DVR mirror or repair request.** The cluster never chose such a node as a source, but `GET /link/v1/streams/{id}/dvr/extents` still served its raw archive to a verified peer with the `dvr_mirror` share, although the setting is documented to work in both directions. The node now answers `403 storage_sync_off`; the mirror and repair side treats it like a missing share (no hot retry: the usual 30 s pause), and their status (`not_shared`) now names both possible reasons, also when the cluster left the node out of the sources because of its `storage_sync: false`.
- **Input switches on H.264 streams without IDR pictures waited 10 seconds and cut at an arbitrary packet.** Some cable feeds start every GOP with a non-IDR I picture carrying SPS and PPS, `random_access_indicator` and an SEI whose recovery point is the second message (after a buffering period). The keyframe scanner looked only at the first SEI message, so it found no entry point: every failover, return and manual switch waited for the full keyframe timeout (an outage of about 15.6 s instead of about 5.6 s) and then joined at a packet, with a PCR jump of about one second without a discontinuity flag. The scanner now walks every message of an SEI NAL unit (H.264 and HEVC; payload sizes of any length, emulation prevention bytes, split over TS packets), and also accepts an H.264 I picture that follows both an SPS and a PPS when the muxer set `random_access_indicator`. HEVC was not affected otherwise: its CRA and BLA pictures are NAL unit types.
- **The open files limit is raised at start.** `gammity run` raises the soft `RLIMIT_NOFILE` to the hard limit (capped at `fs.nr_open` on Linux and `OPEN_MAX` on macOS) and logs the old and new value, so a manual run from a shell with a soft limit of 1024 no longer hits `EMFILE` with many SRT callers. A failed raise is logged as a warning.
- **A cluster node that starts before its witnesses have answered is no longer "Isolated".** Its standby reason is now `waiting_for_witness` ("Waiting for the witness"); `isolated` is kept for a node whose witnesses were probed and did not answer. The role stays passive.
- **A custom TDT or TOT with an `interval_ms` under one second repeated about once a second** ([docs](docs/custom-tables.md#time-tables)). The clock in these tables has a resolution of a second, so a rewrite within the same second left the carousel content unchanged and the table only went out at the carousel's fallback interval (twice the interval). Every rewrite now goes out at once, so the table repeats at its interval. Found with the new end-to-end test that checks the custom tables of a stream and of a multiplex with TSDuck (`tests/e2e/tests/custom_tables.rs`).
- Cluster alignment: the first target of a channel no longer leaves out the slowest server. When the servers started with their inputs already running (or the slowest one was briefly slow to answer the controller), the first plan could be made from the two faster servers alone, and the slowest stayed `behind` until a later move of the target. The first plan now waits until every server it has heard from is matched (at most `max_s` plus 10 seconds), so all of them are in it.
- **A new config could be visible before its version was in the history.** After a change from the API, a provisioning apply, a rollback, a cluster sync or a reload, `GET /config`, hooks such as `config_changed`, the audit and the cluster sync could already see the new revision while `GET /config/history` did not list it yet. The version is now saved before the new config takes effect. When the version cannot be saved (for example a full disk), the change still applies, as before, and the error is logged.
- A DVR sliding window served as DASH or HLS-fMP4 (`timeshift_rel`) kept renaming its first period while it moved, after the decoder configuration had changed during the recording (for example another resolution after an ad break): the period id (`p<ms>`) and the HLS init segment (`init-<ms>.mp4`) followed the first segment of the window, so players reloaded or stopped at every new segment. The first period is now named after the segment where that configuration started, also once that segment has left the window.
- A cue that repeats in the stream is logged once. With `scte35.decide`, every repeat of the same SCTE-35 cue wrote the ad-break lines at INFO again (about 160 times an hour on a stream that repeats its cue); now the first sighting of a cue is logged at INFO and its repeats at DEBUG (bounded memory of 512 cues).
- Disabling or deleting a stream no longer says "briefly interrupted" (the plan summary) or asks "Restart X?" (the confirmation and its button): it says the stream is stopped ("Only stream `a` is stopped"; "Save and stop"). "Briefly interrupted" and "restart" stay for edits that restart a running stream.
- **`subtitles.insert` on an `http_ts` output did nothing**: the viewers (and the shared reader that feeds them) read
  the stream without the inserted subtitle PIDs, and so did a packet capture of the output. The output now runs the
  inserter once and serves every viewer from its result, starting with a PMT that lists the inserted PIDs; a viewer's
  `?tracks=` selection counts over that stream. HTTP-TS outputs without inserts are unchanged.
- **Packet captures of HTTP-TS, HLS, DASH, Icecast and preview outputs recorded nothing** ([docs](docs/packet-capture.md#which-outputs-can-be-captured)). Only outputs that read the stream through the generic output path fed the capture; these outputs read it on their own, so their captures ended empty, also while a viewer received the stream. HLS and DASH now record the TS they segment, Icecast and preview the TS they take. An HTTP-TS output is captured once for the output (not per viewer), through its own `filter`, and records with or without viewers; without a capture it still reads nothing extra. The docs list what a capture of each kind of output holds.
- **TR 101 290 no longer reports errors that are not in the stream** ([docs](docs/tr101290.md)). A field test against a professional headend (DVB-T/C adapters and HTTP and SRT pulls from another restreamer) showed three kinds of false positives:
  - **`PID_error` expected PIDs nobody sends.** On a DVB input with a hardware PID filter it reported the 31 PIDs of the other services of the multiplex, and on an outgoing stream an SCTE-35 PID that only carries a cue now and then. It now expects only the PCR, video and audio PIDs of the program an input selects (`pnr`; every program of the PAT without one, and of the outgoing stream). SCTE-35, section data, private data, subtitles and teletext are never expected. `PMT_error_2` and `PTS_error` follow the selected program as well.
  - **`EIT_PF_error` counted about 30 per minute** on every source whose EIT present/following sections come every 2.0 to 2.1 s. The indicator name is right (TR 101 290 3.6.c), but it applied the 2 s limit of `EIT_actual_error` to the completeness of the sub-table. It now counts a section that stays away for two repetition periods (4 s) while the other section still comes. All interval limits also allow a margin of 5 % (2.05 s against 2 s is no error).
  - **Bursty inputs inflated the interval indicators.** Over HTTP the data arrives in bursts (PCR jitter 180 to 400 ms against 15 ms over SRT), which counted up to 1907 `SDT_actual_error` plus `PAT_error_2`, `PMT_error_2` and `SI_repetition_error` on a correct stream. The interval rules now run on the PCR (the time the multiplexer sent each packet at), with the arrival time only for a TS without PCR; the report says which in the new field `time_base` (`pcr` or `arrival`), and the dashboard shows it below the tables.

### Changed

- **Viewer countries (GeoIP) are off until you turn them on** ([docs](docs/geoip.md)). A fresh install no longer downloads the DB-IP country database on the first start: `settings.geoip.enabled` now defaults to `false`, and sessions have no country until you switch it on (Settings, Storage & DVR, Viewer countries). A config that already relies on the old default keeps working only if you write `"geoip": { "enabled": true }` under `settings`; the start log and **Settings** list the change as a changed default. Setting `path` or `url` alone no longer turns it on: the config check warns (`geoip.path is set but geoip.enabled is false`).
- The shipped systemd unit sets `MIMALLOC_ARENA_EAGER_COMMIT=0`: gammity holds about a third less memory after streams stop and has a lower peak, at no measurable CPU cost (measured with 20 streams on the Linux test VM, [docs/memory.md](docs/memory.md)). Units installed earlier keep their old settings; `gammity service install --force` replaces it (with a backup).
- **Config files with `align` or `settings.align` do not load in an older gammity** (unknown keys are refused, as for any new key); remove them before you downgrade. On a stream with `align`, an unwritten `stable.delay_s` follows `align.min_s` (at least 10 s) and an unwritten `stable.max_delay_s` stays below `align.max_s`; streams without `align` are untouched.

### Security

- **Cluster alignment retarget requests name the verified sender and a bounded actor.** A member forwards an operator's retarget request to the decider with an actor name, and the decider wrote that name to its log and to the `align_retarget` event as given, so a peer could put any unbounded string (control characters included) there. The actor is now cut at 64 characters with control characters removed, and a forwarded request is recorded as `<actor> via <node>`, with the node taken from the signed cluster link and not from the body.
- **A viewer token bound to one session (`bind: "session"`) could be shared** by adding base64 padding: `h.c.s=`,
  `h.c.s==`, `h=.c.s` or a `%3D` in the query still verified, but each spelling counted as a new token, so every copy
  bound to a new client. Signed tokens with an `=` are now refused (`invalid token`) on every protocol, SRT stream ids
  included, and sessions, HLS/DASH continuation and bindings key on the token's signed part instead of its text.
- The viewer tokens docs now state that without `bind` (or `close_at_expiry`), an open HLS or DASH session lets an
  expired copy of its token keep working for other clients that continue it.
- **Provisioned inputs check every address when they connect.** The answer of a `source.discover` hook was checked
  once, so a provider could still reach an internal address through a redirect from an allowed host (for example to
  `169.254.169.254` or gammity's own API on `127.0.0.1`), through the segment or variant URLs of an HLS playlist, or
  by pointing a name elsewhere after the check. Every input an answer writes now carries a `guard` with the
  endpoint's `allowed_hosts`: its DNS answers, redirects, HLS playlists and segments, and `rtsp`, `rtmp` and `srt`
  caller addresses refuse loopback, link-local, unspecified and multicast addresses unless the host is listed. The
  provider cannot set or weaken it. See [docs/hooks-source-discover.md](docs/hooks-source-discover.md#the-address-guard).
- **An answer can no longer set sensitive input fields on its own**: `tls_verify: false`, `descramble`, `interface`
  and (on `udp`) `source` are refused unless an input of the template sets them too, and an `srt` input from an answer
  cannot be bonded. The channel is skipped with a reason that names the field, not its value.
- **A `*.suffix` entry in `allowed_hosts` no longer lets a name reach local addresses.** A pattern such as
  `*.cdn.example.net` matched host names, but a name under it was then also allowed to resolve to loopback,
  link-local or multicast addresses, so a hook (or whoever controls DNS for that domain) could point an input at
  `127.0.0.1` or a cloud metadata service at `169.254.169.254`. For `input.resolve` answers, `source.discover` answers
  and the `guard` of provisioned inputs, a pattern now matches names only: what such a name resolves to is checked like
  any unlisted host. A name or an address listed exactly keeps working as before. If you relied on a pattern to reach a
  local address, list that name or address exactly. A provisioned name matched by a pattern is now resolved when the
  answer is checked, so a name under it that does not resolve skips its channel, as an unlisted name always did.
- **Show secret no longer reveals the value of an environment variable.** For a viewer token key kept as
  `${env:NAME}`, `POST /access/signed/{id}/keys/{kid}/secret` returned the resolved value, so an admin could read any
  variable of the server's environment by pointing a key at it. It now returns the reference itself, without a PEM,
  and the dashboard says where the key lives. Signing and checking tokens still use the value.

## [0.8.2] - 2026-12-04

A large release: one Nodes page for the whole cluster with a wizard and join codes, hooks round 2 (push output
addresses, session events, channel provisioning), viewer tokens, RIST, native SRT bonding, WebRTC (WHEP), AV1,
alert rules with Teams, PagerDuty and Opsgenie, TR 101 290, packet captures and pcap input, custom PSI/SI tables,
and DVR preview stills at Flussonic-compatible addresses.

### Upgrade notes

- **Update every member of a cluster before you use per-node sharing or policies** (a node's `sync`, `own`, `dvr` and
  `transcoding`; they need cluster protocol 1.2). The controller refuses to introduce or change them while a member may
  be older, but it does not keep a node from joining: **a 0.8.0 node that joins after `own` is set shows as out of
  sync** until it is updated.
- **A node policy that names a transcoding profile a member lacks makes that member's config invalid**, the same as a
  shared stream that names a missing profile: that member shows as out of sync until the profile is shared or added
  there. Share the profile first.
- **The DVR fallback default is now `proxy`** instead of `redirect`: a node answers catch-up of a recording it does
  not hold by fetching it through the cluster link, no `play_url` needed. A cluster that leaves `dvr_fallback` out
  changes behaviour; set `cluster.dvr_fallback: "redirect"` to keep the old behaviour (see Changed).
- **The Cluster, Link and All servers pages are gone**: everything they held is on **Nodes**, and their old addresses
  open it. Configs written the old way keep working unchanged.

### Added

- **Dashboard: the output and session hooks.** Settings, Hooks offers "Address or key of a push output" and "Session events (billing, audience)", each asking only for the address (name and signing secret are made for you). A push output (RTMP push, SRT caller, HTTP push, HLS and DASH push) can take its address and key from such a hook under More options; its row shows "From hook" with the state and reason, and a session hook shows the events waiting, the age of the oldest, delivered and dropped.
- **Hooks: your own code at fixed points, without forking**, with a page per hook ([docs/hooks.md](docs/hooks.md)). A hook is an HTTP endpoint that gammity calls with a signed, versioned JSON request (`X-Gammity-Hook`, `X-Gammity-Hook-Version`, `X-Gammity-Delivery` and, with a `secret`, `X-Gammity-Signature`: HMAC-SHA256 over `<t>.<body>`), with a time-out, a limit on parallel calls and a circuit breaker per endpoint. Never on the packet path. Endpoints live in `hooks.endpoints` and apply live. Hooks come in three classes: decision (asked at a decision point, with a fallback), data (a list fetched on a schedule) and notify (events that are queued and retried). Six hook points:
  - **`input.resolve`** ([docs](docs/hooks-input-resolve.md)): `inputs[].resolve` on `http`, `hls` and `rtsp` inputs and on `rtmp` and `srt` inputs in caller mode asks the hook for the address and credentials (a signed CDN URL, an SRT passphrase from a vault) on every connect and when the address was refused, and an HLS input refreshes it before it expires. Answers are cached by `ttl_s` or `cache_s`, an old answer is used while the hook fails (`max_stale_s`), then `on_error` (`fail` or the configured address) decides. The answer is checked (scheme per type, `allowed_hosts`, no loopback or link-local addresses unless listed, DNS answers included); `GET /streams/{id}/status` shows `resolve` per input.
  - **`config.validate`** ([docs](docs/hooks-config-validate.md)): validators are asked about every change through the API or the dashboard (and dry runs) after the built-in checks, and may refuse it with problems that show up in the usual `422`; `on_error` is `allow` or `deny`. The config file, startup, reload and shared cluster config never ask validators.
  - **`epg.fetch`** ([docs](docs/hooks-epg.md)): an EPG source of type `hook` takes a guide that is not XMLTV from a hook, as documented JSON (the gammity EPG JSON, version 1), on its `refresh_s`; a failure keeps the data in use.
  - **`output.resolve`** ([docs](docs/hooks-output-resolve.md)): the `resolve` of a push output (an `rtmp` push, an `srt` caller, an `http_push`, and `push.resolve` of an `hls` or `dash` output) asks the hook for its destination and credentials on every connect: an RTMP key from a vault, an SRT passphrase, temporary S3 credentials (`auth` of type `sigv4` with a session token), an upload token. A refused credential asks again at once (`rejected`), and HLS, DASH and `http_push` refresh before the credentials expire (`expiring`) without cutting the stream. The configured address and credentials stay required as the fallback. Stricter than `input.resolve`: an answer may not move the output to another host unless `allowed_hosts` lists it, and a host that only matches a `*.suffix` pattern may not resolve to a loopback, link-local or multicast address. `resolve` on a multiplex output is refused, and an answer that drops TLS on the configured host (`https` to `http`, `rtmps` to `rtmp`) counts as another host. `GET /streams/{id}/status` shows `resolve` per output.
  - **`session.events`** ([docs](docs/hooks-sessions.md)): every viewer session, as `session.start`, optionally `session.update` (every `update_s`, for sessions that run for long) and `session.end`, delivered to a `session_events` endpoint in batches. Events are spooled on disk (`spool_mb`, `max_age_s`), survive a restart and are sent again until any `2xx` acknowledges them, at least once and in `seq` order (every batch has an `epoch`, the id of its spool: receivers de-duplicate by `epoch` and `seq`); a `4xx` other than `408` and `429` drops the batch. For billing and audience systems; works with `settings.sessions.enabled` off and follows `record_ip`. The alert event `hook_queue_dropping` reports drops.
  - **`source.discover`** ([docs](docs/hooks-source-discover.md)): a provisioning source (`provisioning.sources`, type `discover`) asks a `source_discover` endpoint for a provider's channel list and proposes which streams to add, update, enable, disable or remove; each stream is a copy of a disabled template stream with the provider's name, category, logo, guide id and inputs on top, tied to its channel by a `provisioned` marker. The proposal waits for review (`apply: "review"`) or is applied by gammity itself (`apply: "auto"`), with a guard (`max_missing_pct`, items that do not validate, an empty answer without `confirm_empty`) that holds it for review instead. `on_missing` is `disable`, `remove` or `keep`, `ignore` leaves channels alone, a channel that fails a check is skipped without touching its stream, a channel with a `${...}` reference or options after `#` is skipped, the host names of provisioned inputs are resolved once when the answer is checked (a name that points at a loopback, link-local, unspecified or multicast address, or does not resolve, is skipped unless `allowed_hosts` lists it), an automatic apply that left items stays stopped until the proposal changes or someone applies it, and the last good answer is kept on disk.
- **Flussonic's picture addresses**: the archive answers stills at Flussonic's dated form `/{stream}/YYYY/MM/DD/HH/MM/SS-preview.jpg` and `.mp4` (UTC, strict digits, impossible dates refused), below `/dvr/{stream}/` as well; the redirect of the MP4 keeps the form the client used. `/{stream}/preview.jpg` is the live picture of the stream, answered exactly like `/preview/{id}.jpg` through the same access gate, also for a stream without a recording (with `settings.dvr.flussonic_urls`). See [docs/dvr.md](docs/dvr.md#thumbnails).
- **Dashboard: a picture on the archive timeline.** Hovering the timeline (or moving its cursor with the keyboard) over a recorded moment shows a small picture of it. It waits until the pointer rests, drops requests the pointer has left, and draws nothing when the archive cannot make the picture. *Catch-up addresses* also lists the MP4, the dated and the live picture addresses (`dvr/urls` gets `thumbnail_dated` and `live_preview`).
- **Nodes: one way to add another gammity server**, with its own docs page ([docs/nodes.md](docs/nodes.md)). A node is
  a server and what it is to this one: `upstream` (this server pulls from it), `downstream` (it pulls from this
  server), `neighbor` (a member of this server's cluster) or `managed` (only opened from this dashboard). In the config
  it is one list, `nodes[]`, with a `relation` per entry; the entries are the same fields as `link.upstreams`,
  `link.peers`, `cluster.nodes` and `ui.servers`, resolved into those lists when the config loads, so the link, the
  election, the scheduler, the balancer, maintenance and join codes work as before. An upstream can carry `take` (the
  channels it takes by itself, with failover upstreams: one mirror rule `_node_<id>`, so ids that start with an
  underscore are reserved for mirror rules) and a `mirror` ceiling; any upstream, downstream or neighbor can carry
  `manage { url, token, name }` to be opened from this dashboard too. The dashboard has one rail item, **Nodes**: a list
  with relation, state in words, address and live facts, a four-step **Add node** wizard (what is it, connect with a
  code or address, what is shared, check), and a page per node with Connection, Dashboard access, Sharing, Recording,
  Transcoding and what flows now. New API: `GET /api/v1/nodes`, `GET /api/v1/nodes/{id}`, `POST /api/v1/nodes/codes`,
  `join`, `cluster`, `test`, `rotate` and `convert`, and the WebSocket topic `nodes`; every older route keeps its shape.
- **The older spelling stays and converts in one reviewed step**: `link.peers`, `link.upstreams`, `link.mirrors`,
  `cluster.nodes` and `ui.servers` are accepted as before and nothing is rewritten on load. The Nodes page offers
  **Convert** while entries are written that way (a diff, one config version, Undo), and
  `gammity config convert-nodes [-c CONFIG] [--write]` does the same from the command line (the diff first; `--write`
  keeps a `.bak`). Before it writes, gammity checks that the converted config resolves to the same peers, upstreams,
  mirror rules, cluster nodes and dashboard servers. After conversion the file has a `nodes` key and does not load in an
  older gammity: restore the version before the conversion to go back.
- **What a node takes of the cluster, per component**: the cluster-wide `sync`, a group's `sync` and now the `sync` of
  a node (a neighbor) decide, in that order, what a server takes: its channels and multiplexes (all, a selection by id,
  category or tag, or none), its transcoders, parts it keeps local (`local`), and fields of the shared channels it keeps
  for itself (`own`: `inputs`, `outputs`, `dvr`, `transcode`, `epg`, also as a default in `cluster.sync` and
  `groups[].sync`). A node can only take less than is shared. A channel a node no longer takes is removed from that node
  when its copy is the shared one (the fields the node keeps for itself aside); its own inputs go with it, and one config
  version (or Undo) brings both back. Only the controller changes it. The node page lists every component with its value,
  where it comes from and **Overridden, Reset**; a new neighbor starts with guide sources and transcoding profiles
  shared and with channels and recording at **None, choose**. Needs cluster protocol 1.2 on every member. See
  [docs/nodes.md](docs/nodes.md#sharing-and-inheritance).
- **Provisioning in the API and the dashboard**: `GET /provisioning`, `GET /provisioning/{id}` (the proposal and its change plan), `POST /provisioning/{id}/run` and `POST /provisioning/{id}/apply` (all or selected channels; one config change with the new origin `provision` in the config versions and the audit log), and the WebSocket topic `provisioning`. In a cluster `provisioning` is a shareable section and its schedule runs on the controller.
- **Local hook scripts, insecure and off by default** ([docs](docs/hooks-scripts.md)): with `settings.hook_scripts.enabled` in the config file an endpoint can name an executable (`exec`) from a fixed directory instead of a URL. The request is the same JSON on stdin, the answer is stdout and the exit status (`10` is a refusal). No shell, a cleared environment, a time-out that kills the process group, and optionally `uid` and `gid` when gammity runs as root. Needs a restart to switch and can only be set in the file.
- **`GET /hooks` and `POST /hooks/test`**: the state, counters, bindings and last error of every endpoint and a one-call test of a candidate definition, plus the metric families `gammity_hook_calls_total`, `gammity_hook_call_duration_seconds`, `gammity_hook_cache_total`, `gammity_hook_breaker_open` and `gammity_hook_in_flight`.
- **Packet captures of a stream**: record what one input receives or one output sends, for 1 to 600 seconds (default 30)
  and up to 1 GiB, as a **pcap** file (the real UDP or RTP datagrams with their times for a UDP input or output; the TS as
  gammity sees it in synthetic UDP/IP for SRT, HTTP, HLS, DVB and the rest, readable by Wireshark and TSDuck) or as a plain
  `.ts` file. A bounded, non-blocking tap: when the disk cannot keep up the capture drops data (counted), never the stream.
  Files live in `<data_dir>/captures`; per server three captures at a time and 4 GiB in all, finished ones are removed after
  24 hours. API `POST /captures`, `GET /captures`, `GET /captures/{id}`, `GET /captures/{id}/download`, `POST
  /captures/{id}/stop`, `DELETE /captures/{id}` (operators; start, stop, delete and download are audited); command
  `gammity capture start|list|download|stop|delete`; **Capture...** on the Inputs and Outputs tabs with a list of captures
  and their download. See [docs/packet-capture.md](docs/packet-capture.md).
- **TS file tools**: `gammity ts fix IN OUT` repairs continuity counters and drops broken and duplicate packets,
  `gammity ts resync IN OUT` cuts a file into 188-byte packets again (also from 192-byte `.m2ts` and 204-byte input, and
  past damaged stretches) and `gammity ts retime IN OUT --offset T|--start T` shifts PCR, PTS and DTS. They never change
  the input file. See [docs/ts-tools.md](docs/ts-tools.md).
- **pcap input**: a `pcap` input replays a pcap or pcapng recording as a live source: the TS of one UDP or RTP flow (the
  first flow that carries TS, or `flow: "239.1.1.1:5000"`), RTP stripped, paced on the capture timestamps, optionally
  looping with continuous counters. A small pure-Rust parser (`gammity_ts::pcap`) reads Ethernet, VLAN, Linux cooked,
  raw IP and loopback frames with IPv4 or IPv6. In the dashboard: Add input, "Capture file (pcap)". See
  [docs/pcap.md](docs/pcap.md).
- **Alert rules and more alert integrations**: `monitoring.rules[]` raises an alert when a measured value stays on the wrong
  side of a limit for `for_s` seconds (`rule_firing`) and another when it has been good again for `clear_s`
  (`rule_resolved`), with a severity, a scope of streams, tags or adapters, optional exporters of its own, reminders
  (`repeat_s`) and a rule engine that is tested without a clock. Metrics: input and output bit rate, continuity errors per
  minute, viewers, transcoder speed, outputs not running, stream on a backup input, scrambled output, free disk space of
  the data directory and of the DVR archives, DVB adapter without lock and its signal margin. New exporters: **Microsoft
  Teams** (Adaptive Card), **PagerDuty** (Events API v2, trigger and resolve per problem) and **Opsgenie** (alert API,
  create and close by alias); Slack posts a coloured attachment with the facts and a link (`style: "plain"` keeps the old
  line). Every alert exporter takes `min_severity`, `quiet_hours` (a window in an IANA time zone in which only critical
  alerts go out), `max_per_minute` (shaping, nothing is dropped) and, for chat and e-mail, `group_s` (one message for a
  burst). The templates have `{{rule}}` and `{{severity}}`; `GET /monitoring` lists the rules with what fires now. In the
  dashboard, Settings, Alerts starts with the rules (a wizard with templates). See [docs/alert-rules.md](docs/alert-rules.md)
  and [docs/alerts.md](docs/alerts.md).
- **AV1 encoding** (`"codec": "av1"`) on the CPU and on GPUs: libsvtav1, with libaom-av1 as the fallback when the
  build has no working libsvtav1; `av1_nvenc` (Ada and newer), `av1_qsv`, `av1_vaapi` and `av1_amf`, placed by the GPU
  manager like H.264 and HEVC. A GPU without AV1 encoding (a GTX 1080, an RTX 30) encodes the AV1 renditions on the CPU
  in the same transcoder, with a note that says which hardware AV1 needs. Rate control (crf, capped crf, vbr, cbr),
  presets, levels, 10 bit and the keyframe grid are mapped per encoder. AV1 renditions are rewritten into the AOM
  AV1-in-MPEG-TS format (ffmpeg 8 writes plain private data) and reach TS outputs, HLS (fMP4, and TS with a warning),
  DASH with `av01` codecs strings and ABR ladders, and enhanced RTMP. Validation refuses AV1 with `drm` and on RTSP
  outputs and warns for HLS TS segments, RTMP push and previews. The dashboard offers AV1 where the node can encode it,
  with a line on browser support; a ladder made with AV1 gets fMP4 HLS outputs. See [docs/av1.md](docs/av1.md).
  The GPU command lines are built from the ffmpeg 8.0 option tables and have not run on an AV1-capable GPU.
- **Custom PSI/SI tables**: streams (`processing.psi.custom_tables[]`) and multiplexes (`custom_tables[]`) send tables of
  your own next to the generated ones, or instead of one with `mode: "replace"`: PAT, PMT, CAT, NIT, BAT, SDT, EIT, TDT,
  TOT, AIT and any long or short section, as JSON that follows the table syntax (typed descriptors plus `generic` tag and
  hex), or as binary sections in hex or base64. gammity computes the CRCs, moves the version on when a table changes,
  checks PIDs, section sizes and clashes with the generated tables, and fills a TDT/TOT without a time with the clock.
  TSDuck XML table files import as they are (`POST /api/v1/custom-tables/import/tsduck`); the encoder matches sections
  compiled by TSDuck byte for byte. The dashboard has a Custom tables editor with a live decoded preview under *Program
  tables* on a stream's Processing tab and on a multiplex's Delivery tab. See [docs/custom-tables.md](docs/custom-tables.md).
- **Compatibility page** ([docs/compatibility.md](docs/compatibility.md), data in `docs/compatibility.json`): ffmpeg versions, operating systems, kernel features, GPUs, DVB hardware, protocol peers, dashboard browsers and import formats, each with how it was verified (test, machine, date) or "not tested". `scripts/ffmpeg-compat.sh` runs the ffmpeg-dependent tests against the distribution ffmpeg of other Ubuntu and Debian releases in chroots, and `GAMMITY_E2E_BROWSER=firefox|webkit` runs the dashboard e2e in another engine.
- WebRTC (WHEP) output: H.265 (RFC 7798) and AV1 video pass through to browsers that offer the codec; a browser
  without it gets `422` and the embeddable player falls back to HLS. Every IRAP picture or key frame carries its
  parameter sets or sequence header.
- WebRTC: ICE over TCP (RFC 6544, passive candidates, RFC 4571 framing) on `webrtc.tcp_listen`, for viewers on
  networks that block UDP.
- WebRTC: `webrtc.ice_servers` hands STUN and TURN servers to the viewers as WHEP `Link` headers (RFC 9725), with
  fixed credentials or short-lived TURN REST credentials from a shared secret (coturn `use-auth-secret`,
  eturnal). An `OPTIONS` request on the WHEP endpoint returns them to admitted viewers; the embeddable player uses
  them. See [docs/webrtc.md](docs/webrtc.md).
- MPEG-TS: an `EsCodec::Opus` for the ES muxer, with the Opus registration and extension descriptors and control
  headers.
- **Status and tests for the new hook types**: `GET /hooks` shows the queue of a `session_events` endpoint (`queued`, `spooled_bytes`, `oldest_s`, `delivered`, `dropped` by reason, `last_seq`) and lists outputs (`<stream>/<output>`) and provisioning sources (`provisioning:<id>`) as bindings; `POST /hooks/test` tests `output_resolve` (host, fields set and lifetime, never a value), `session_events` (one sample batch marked `test: true`, with `seq` 0 and `epoch` `test` so a receiver that dedupes never skips a real event for it; not spooled) and `source_discover` (the answer is parsed and summarised, nothing is stored); an output with `resolve` shows `resolve` in the stream status and over the WebSocket; the WebSocket topic `provisioning` announces changed sources; new metrics `gammity_hook_queue_events`, `gammity_hook_queue_bytes`, `gammity_hook_dropped_total`, `gammity_provisioning_pending` and `gammity_provisioning_last_success_timestamp_seconds`.
- **Alert events `hook_failing` and `hook_recovered`** (on by default, once per episode), **`hook_queue_dropping`** (on by default, once per episode: a `session_events` endpoint drops events because its spool is full, they grew too old, the hand-off queue is full or the disk failed), **`provisioning_pending`** (on by default: an automatic apply was held back for review) and **`config_changed`** (opt-in; the new revision, the origin and the actor, no config content; edits of the file itself are not announced).
- **Signing for the webhook exporter and the HTTP access backend**: an optional `secret` adds `X-Gammity-Signature` to every request; both now also send `X-Gammity-Hook`, `X-Gammity-Hook-Version` and a delivery id that stays the same on every retry. See [docs/hooks.md](docs/hooks.md#signing-requests) for verification code in PHP and Python.
- **Dashboard: a Provisioning page under Streams** to connect a channel list, see what would change and apply it. Adding a source asks the hook address (the `source_discover` endpoint is created in the same save), the template stream (a disabled stream, or one made from an existing stream on the spot) and review or automatic; the rest is under More options. Each source shows a calm status line (last run, next run, error) and its proposal as New, Changed, Gone and Cannot apply, with checkboxes, Apply (the change plan first), Ignore and Run now, and refreshes by itself over the `provisioning` WebSocket topic. Streams a source made carry a small "from <source>" badge in the Streams list and in the stream header.
- **Signed, expiring viewer tokens**: a new access backend `type: "signed"`. Middleware or a CMS signs a short JWT
  (`HS256` with a shared secret, or `EdDSA`/Ed25519) without calling gammity; gammity checks it offline on every play
  protocol (HTTP-TS, HLS and DASH including segments, Icecast, RTMP, RTSP, SRT via the stream id's `s` field, the embed
  page, XMLTV). Claims: `exp`, `nbf`, `sub` (the viewer id), `jti` (revocation through `revoked`), `streams` (ids, `*`
  or prefixes like `sport-*`), `ip` (address, network or range), `max_streams` and `bind`. The key comes from the token's `kid`
  and fixes the algorithm. `exp` limits when a session may start (HLS/DASH clients continue their session);
  `close_at_expiry` ends sessions at `exp`. Keys are generated in the background (dashboard: Settings, Access, Viewer
  tokens, **Create signing key**, one click), rotated with an overlap window so issued tokens keep working, and
  exported (secret or Ed25519 private key with PEM; public keys as JWKS). New API under `/api/v1/access/signed`
  (list, create, rotate, remove key, show secret, JWKS, sign, revoke) and CLI `gammity token sign`, `gammity token
  keygen` and `gammity token rotate`. See [docs/viewer-tokens.md](docs/viewer-tokens.md), with PHP and Python signing
  examples.
- **Per-viewer concurrent stream limit**: a token with a viewer (`sub`) and `max_streams` (or the backend's
  `limits.max_streams`) counts the viewer's live sessions over all streams and protocols of the server. Over the
  limit, `limits.on_limit` decides: `kill_oldest` (default, "last one wins": the oldest sessions end with the new end
  reason `replaced_by_newer_session`; an HLS/DASH client gets `403` on its next request), `refuse` (`429` for the new
  one; a race ends the newest with `viewer_limit`) or `notice`. Decided under one lock, so concurrent plays converge.
  The viewer is shown in the sessions list, the session records, the CSV export (new last column `viewer`) and the
  `session_end` webhook; `gammity_viewer_sessions_ended_total{reason}` counts the ended viewer sessions without a
  viewer label.
- **`on_limit: "notice"` on every play protocol**: the oldest session goes on with `notice_stream` for `notice_s`
  seconds instead of being cut off. HTTP-TS and SRT callers get it on the same connection with continuous continuity
  counters, table versions and timestamps; RTMP players get the notice's metadata and sequence headers at its first
  keyframe, with timestamps continuing; RTSP players stay in the same RTP session (same SSRCs, sequence numbers and
  timestamps continue; audio tracks whose codec does not match the SDP stay silent). HLS clients keep their URLs:
  their media playlists continue with the notice stream's segments after `#EXT-X-DISCONTINUITY`; DASH manifests go on
  with a new period. Where a notice cannot be spliced (notice stream off air, codecs RTMP or the session's SDP cannot
  carry, ABR ladders and low-latency HLS, a notice stream without a matching HLS/DASH output) the session ends as
  with `kill_oldest`; see [docs/viewer-tokens.md](docs/viewer-tokens.md#the-notice-per-protocol).
- **Tokens bound to one session**: the claim `bind: "session"` (dashboard: *Bind to one session*, CLI `gammity token
  sign --bind-session`, API `bind_session`) gives a token to the first session that plays it. That session's client
  (its address; for HLS and DASH also its User-Agent) keeps the token until it expires: other clients get `403 token
  bound to another session`, and a new session of the same client (a reconnect) replaces the old one. A race ends the
  other client's session with the new end reason `token_bound`.
- **RIST inputs and outputs** (`type: "rist"`, librist 0.2.20 built into the binary): caller or listener, the simple,
  main (default) and advanced profile, PSK encryption (`secret`, AES-128 or AES-256), a recovery buffer (`buffer_ms`),
  a bandwidth ceiling and further paths in `peers` for bonding (by `weight`) or redundancy (the receiver merges the
  paths). RIST outputs also work in multiplexes. The input and output status show the link (`transport`: peers, RTT,
  bitrate, packets missing, recovered and lost, retransmissions, quality) and `/metrics` has `gammity_input_link_*` and
  `gammity_output_link_*`. Dashboard: a **RIST** card when adding an input or output, the key settings on the form, the
  rest under *More options*. Tested against ristsender/ristreceiver and TSDuck.
  See [docs/rist.md](docs/rist.md). Build: librist is vendored and compiled with the `cc` crate (an amendment of AD-4,
  [docs/decisions/rist.md](docs/decisions/rist.md)); the vendored mbedTLS moved into a crate of its own,
  `gammity-mbedtls-sys`, shared by libsrt and librist.
- **RIST authentication.** RIST inputs and outputs (main and advanced profile) can authenticate with SRP: a caller sets
  `username` and `password`, a listener `users` (or one `username`/`password`). Passwords are redacted like `secret`.
  `srp_compat` interoperates with librist before 0.2.16 (the 0.2.11 tools of Debian and Ubuntu). See
  [docs/rist.md](docs/rist.md#authentication-srp).
- **RIST publish access.** A RIST input takes a `publish` policy (`allow`, `deny`, `backend`; else `auth.publish`) that
  decides which senders may deliver, by address and, with SRP, by user name. The backend protocol is `rist_publish`. See
  [docs/rist.md](docs/rist.md#publish-access) and [docs/auth-backend.md](docs/auth-backend.md).
- **Play a library video in the dashboard**: the page of a video in the media library has a player (mpegts.js, the player
  of the live view, loaded when you press play) and the chosen file of a fallback or input control has a **Preview**
  button. The bytes come from the new `GET /api/v1/media/{id}/play` (the same login or token as every other route, `Content-Disposition:
  inline`, byte ranges so the player reads ahead without loading the whole file); `GET /media/{id}/file` takes ranges too.
  A browser that cannot decode the codecs (MPEG-2 video, AC-3 or MP2 audio) is told so by name instead of showing a black
  picture, and **Make a browser preview** makes an H.264 + AAC variant with the existing variant queue (only the sound is
  encoded when the video is playable); once it is ready it plays instead of the original. A video now reports its
  `video_codec` and `audio_codec` (read with ffmpeg at upload, and on the first read of a file stored before). Pictures keep
  their image preview.
- **Replace file** on the page of a library file: `PUT /api/v1/media/{id}/file` (operator, audited as `media.replace`) puts a
  new upload under the same id, name and path, so streams that use the file keep using it. It must be the same kind and
  format (PNG for PNG, JPEG for JPEG, TS or MP4 for a video) and is refused while the file has variants
  (`409 media_has_variants`: delete them first, they were made from the old content); a variant cannot be replaced
  (`409 media_is_variant`). A thumbnail address now carries `?v=` (the modified time of the file), so a replaced
  picture shows at once.
- **Cluster: a ladder on the CPU moves to a GPU once one has room**: a transcode ladder the scheduler had to place on
  the CPU (a GPU node that joined late after a cold start, or full GPUs) moves once, make-before-break, to a node where
  the whole ladder fits on GPUs after that node has had the room for `cluster.scheduler.gpu_upgrade_after_s` (default
  120 s). At most once per ladder in 10 minutes; ladders moved by hand, exclusive ones and those with
  `placement.gpu_upgrade: false` stay; `cluster.scheduler.gpu_upgrade: false` switches it off. The jobs view shows where
  a GPU ladder encodes and "Moved to GPU on n2", the event says the same (cause `gpu_upgrade`). Job reports carry
  `software`. See [docs/gpu-upgrade.md](docs/gpu-upgrade.md).
- **ETSI TR 101 290 report** per input and outgoing stream: the priority 1, 2 and 3 indicators with their official names
  and timing rules (`TS_sync_loss`, `PAT_error_2`, `Continuity_count_error`, `PMT_error_2`, `PID_error`,
  `Transport_error`, `CRC_error`, `PCR_repetition_error`, `PCR_discontinuity_indicator_error`, `PCR_accuracy_error`,
  `PTS_error`, `CAT_error`, the NIT, SDT, EIT, RST and TDT errors, `SI_repetition_error`, `Unreferenced_PID`), each
  with a count, first and last error, the errors of the last minute, 15 minutes and hour and its current state. Measured
  by the analyzer that already runs on every input and stream, at a few comparisons per packet. Optional DVB SI only
  counts once its table was seen, PCR accuracy only on a constant bit rate TS, and the T-STD buffer indicators are not
  measured. New API: `GET /streams/{id}/tr101290` (also as CSV or JSON file) and `POST /streams/{id}/tr101290/reset`,
  the WebSocket message `stream.tr101290`, the Prometheus families `gammity_stream_tr101290_*` and
  `gammity_input_tr101290_*` (a counter only for indicators that counted errors), and the alert events
  `tr101290_p1`, `tr101290_p2` and `tr101290_p3` with thresholds per priority in `monitoring.tr101290` (P1 from 1 error a
  minute, P2 from 10, P3 off). The stream's Analysis tab shows a TR 101 290 section with a table per priority, Export
  CSV or JSON and Reset counters. Exporters that send all events now also send `tr101290_p1` and `tr101290_p2`. See
  [docs/tr101290.md](docs/tr101290.md).
- **SRT listeners on IPv6.** An `srt` input or output (and the shared SRT port, `srt`) that listens on an interface
  name can now also bind the IPv6 addresses of that interface: `ip_version` (`v4` default, `v6`, `both`) and
  `link_local` (also the `fe80::` address, with the interface as its scope). The default is unchanged, so existing
  listeners keep binding IPv4 only. The status shows the bound addresses, IPv6 ones as `[addr]:port`. Bonded paths follow
  the same settings. See [docs/outputs.md](docs/outputs.md#srt-listener-addresses).
- **SRT bonding**: an `srt` input or output can run one connection over 2 to 8 network paths (libsrt socket groups),
  as caller or listener: `"bonding": "broadcast"` sends every packet over every path (a path can fail without a lost
  packet, at twice the bandwidth), `"backup"` keeps standby paths that take over when the main path fails. Each path in
  `paths` has its `host`, `port`, optional `interface` and (backup) `weight`; passphrase, latency and stream id apply to
  every path. A caller connects lost paths again by itself. The stream page, the API (`inputs[].bonding`,
  `outputs[].bonding`) and Prometheus (`gammity_input_srt_path_*`, `gammity_output_srt_path_*`) show every path with
  its state, round-trip time, rate, loss and retransmissions; the dashboard's SRT form has a *Bonding* section under
  More options. Not on the shared SRT port. libsrt is now built with bonding (`ENABLE_BONDING`). See
  [docs/srt-bonding.md](docs/srt-bonding.md).
- **DVR policy per node**: `cluster.nodes[].dvr` (the `dvr` of a neighbor node) with `record` (`"all"`, `"none"` or a
  selection by id, category or tag), `retention_h` (a ceiling over the streams' own retention), `storage_sync` (`false`:
  no archive data is copied to or from the node) and `fallback` (its own catch-up fallback). Every node applies its
  own policy to its effective config without rewriting the streams (only the recorder restarts); the scheduler never
  places a DVR replica on a node whose policy does not record the stream and says why in the pending reason; a node
  without storage sync gets no repair sync and is never a replication source. Distributed by the controller like a
  node's `sync`; needs cluster protocol 1.2 on every node. Validation warns about streams no node records, replicas
  that outnumber the recording members, and fallbacks that cannot work. See
  [docs/cluster.md](docs/cluster.md#dvr-policy-per-node).

- **Transcoding per node**: `cluster.nodes[].transcoding` (the `transcoding` of a neighbor node) runs shared
  transcode profiles with lighter settings on that node: `profiles[] { id, hw, on_full, rendition_overrides }`, the
  same rendition ids, merged profile, then node, then user with the existing profile merge. The scheduler computes the
  demand of a ladder per candidate node, so a ladder too heavy for a weak node at the profile's settings is placed
  there with its override. Each node applies its own policy (only the transcoders whose settings change restart);
  the effective-settings routes show what the answering node runs. Overrides of a profile or rendition that does not
  exist, the same profile twice and a switch between copying and encoding are validation errors at the node.
  Distributed by the controller like a node's `sync`; needs cluster protocol 1.2 on every node. The node page of a
  neighbor gets a Transcoding section with its GPUs, the ladders it runs and its lighter profiles. See
  [docs/cluster.md](docs/cluster.md#transcoding-per-node).

- **Recording on this server, in the dashboard**: the node page of a neighbor has a Recording section for its DVR
  policy in plain words: which channels it records (all, a selection or none, with a live count), how many days it
  keeps them (typed in days, stored as `retention_h`), whether it exchanges recordings with the other servers, and
  what it does when a recording is not here, with what the node holds now (channels, oldest recording, archive
  space). The review of a save names the channels that stop or start recording. The Add node wizard has a Recording
  row for a new neighbor, which starts at none. The cluster-wide fallback is on the Settings tab of Nodes, Proxy
  first.
- **Uptime on the Nodes list**: a neighbor and a managed server show how long they have been up (`uptime_s` on the
  rows of `GET /nodes` and the `nodes` topic).

### Changed

- **Config files with `hooks`, `resolve`, `provisioning`, `provisioned` or `secret` do not load in an older gammity** (unknown keys are refused, as for any new key); remove them before you downgrade. Request and body formats of the webhook exporter and the access backend are unchanged apart from the added headers.
- **In a cluster, upgrade every node before you share `provisioning` or the endpoint types `output_resolve`, `session_events` and `source_discover`**: a node that does not know them refuses the shared config (`cluster_config_out_of_sync`) and keeps its last good one.
- **The Cluster, Link and All servers pages of the dashboard are replaced by Nodes.** `#/cluster`, `#/cluster/link`,
  `#/cluster/nodes` and `#/servers` open the Nodes list and `#/cluster/<tab>` the same tab under `#/nodes/<tab>`; the
  Link & cluster block of Settings keeps the link id, the advertised address, SRT and the cluster form and links to
  Nodes for the servers. No API route, config key, CLI command, metric or event was renamed or removed.
- **Catch-up of a recording on another node is now fetched through the node the viewer asked (`proxy`) instead of
  redirecting.** Set `cluster.dvr_fallback: "redirect"` to keep the old behaviour. While the setting is left out, an
  archive with `dvr.encryption` is still redirected (the relay is clear). `GET /api/v1/config/changed-defaults`
  (System, Defaults) lists the setting for a cluster config that leaves it out.

### Security

- Hook answers are untrusted: `input.resolve` refuses answers that point at loopback, link-local, unspecified or multicast addresses (also through DNS) unless the host is in `allowed_hosts`, sends the headers and credentials of an input only to its own host or to `allowed_hosts`, and the API, the logs and the status never show a resolved address. Requests to hooks carry the config and addresses in redacted form only, so a hook cannot read what the API hides.
- Provisioning answers are untrusted too: a channel whose answer contains a `${...}` reference anywhere (secret fields such as `headers`, `password`, `passphrase` and `key` included) or an address with options after `#` is skipped, so a channel list can not make gammity send its own environment to a provider's host; the host names of provisioned inputs are resolved when the answer is checked (short timeout) and a name that points at a loopback, link-local, unspecified or multicast address, or does not resolve, skips its channel unless `allowed_hosts` lists it; skip reasons never quote the refused value.
- `output.resolve` keeps the configured credentials on the configured transport: an answer for the configured host that drops TLS (`https` to `http`, `rtmps` to `rtmp`) is refused unless `allowed_hosts` lists the host, and then gets no configured credentials. `resolve` on a multiplex output is a validation error (a multiplex has no binding, so the hook would never be asked).
- `settings.hook_scripts` cannot be changed through the dashboard, the API, an import, a restore or the cluster: a stolen token can not switch on code execution.
- A `source.discover` answer can only choose which streams exist, how they are called and where they read from: outputs, access policy and processing come from the template, input addresses follow the host policy of `input.resolve` with the endpoint's `allowed_hosts`, an answer is capped at 8 MiB and `max_channels`, and an automatic apply is held back when it would switch off more than `max_missing_pct` of a source's streams.
- A `session.events` spool is private to gammity's user (mode `0600`); sessions follow `settings.sessions.record_ip` and are sent only to the endpoint you configured.

### Fixed

- Dashboard: the archive (catch-up) player plays again when streams are delivered on a listener of their own
  (`play` role on another port than the dashboard). The dashboard's Content Security Policy now allows the `play`
  listeners on the host the dashboard was opened on, so the browser no longer refuses the playlist ("The player could
  not read this playlist."); timeline pictures from that listener load as well.
- Dashboard: the dialog for a new EPG source no longer clears what you typed when the list of streams updates.
- A config save from the dashboard or API no longer loses an edit made in place to the config file (for example by an
  editor that writes into the file) in the moment between the check and the rename: the save is refused as a conflict
  and the edited file is kept.
- SRT: a caller with a wrong passphrase is reported as such again on a listener that also refuses many other callers
  (the reason no longer drops out of a shared list of reasons).

### Performance

- **HLS and DASH outputs: the caption search of the subtitle pass is about 2.5 times faster.** With `subtitles: "auto"`
  (the default) every output scans each video frame for CEA-608 captions; the start code search now looks at eight
  bytes at a time. The subtitle pass drops from about 26 to 11 ns per TS packet (-58 %), about 3 % of the CPU of an
  HLS relay. Same captions as before. Measurements of this round (relay with HLS, idle streams, dashboard, DVR) and
  what was measured but not changed: [docs/perf.md](docs/perf.md#profiling-round-2026-12-03-relay-with-hls-idle-streams-dashboard-dvr).
- **Fewer lock round trips in the datapath loops.** The UDP input, the stream task, the HTTP-TS fan-out, the HLS and
  DASH outputs and stream inputs keep one cancellation future per loop instead of creating one per chunk, and the UDP
  read window and the HTTP-TS window re-arm one timer instead of creating one per window. Behaviour is unchanged.
  The gain is small: in a 100-stream HTTP-TS + HLS relay the registration atomics on aarch64 halve (4.6 to 2.3 % of
  the samples) and the waiter and timer removal mostly disappear on x86, but whole-process CPU moves within the
  run-to-run spread (x86 mean -0.9 %). See [docs/perf.md](docs/perf.md#cancellation-futures-and-window-timers-2026-12-04).

## [0.8.1] - 2026-12-04

A fix release: servers on 0.7.0 can update with `gammity update` again.

### Fixed

- **`gammity update` from 0.7.0 refused 0.8.0** ("the new binary failed its smoke test"): 0.8.0 prints the commit,
  build date and target under the version, and the updater of 0.7.0 compares the whole output. `gammity version`
  now prints the single line `gammity X.Y.Z` when its output is not a terminal (`--verbose` adds the build details),
  the updater reads only the first line, and the release workflow checks the line. A 0.7.0 server updates straight
  to this release; to install 0.8.0 itself on 0.7.0, use the install script or replace the binary by hand.

## [0.8.0] - 2026-12-03

A large release: the dashboard is redesigned page by page, and Let's Encrypt, the shared SRT port, global
transcoding profiles, media variants, cluster maintenance, viewer countries and saved DVB scans are new.

### Upgrade notes

- **Cluster key rotation starts by itself.** An existing cluster rotates its key for the first time about one day
  after the upgrade, then every 30 days, unless the secret comes from `${env:NAME}`. Nodes that are offline for longer
  than the 7-day grace need a re-join code. See [docs/cluster.md](docs/cluster.md#rotating-the-cluster-key).
- **The link opens an SRT port by default.** A server with peers or a cluster now listens for link SRT on UDP 8890 (or a
  free port when 8890 is taken). Open it in the firewall, set a fixed `link.srt_port`, or use `"link": {"srt": "off"}`.
- **The shared SRT port** (UDP 8891) only listens while an output uses it.
- **GeoIP is on by default** for session statistics: the server downloads the free DB-IP country database once a month
  (`settings.geoip.enabled: false` turns it off). It never decides who may watch.
- **Configs are written more carefully**: a config file changed on disk while a change is being saved from the
  dashboard or API is no longer overwritten; the save is refused as a conflict and the file is loaded.


### Added

- **WebRTC playback (WHEP)**: a new output type `webrtc` plays a stream in browsers with sub-second latency over
  standard WHEP signalling: `POST {path}/whep` (default `/webrtc/{stream}/whep`, or the short `/whep/{stream}`) with
  an SDP offer answers `201` with the SDP answer, a session URL to `DELETE` and an `ETag`; `OPTIONS` answers the CORS
  preflight; `PATCH` (trickle ICE) is `405`. Media flow over one shared UDP port (`webrtc.listen`, default
  `0.0.0.0:8189`, open it in the firewall) with ICE-lite, DTLS-SRTP and RTP: H.264 is sent as it is (RFC 6184, the
  stream's own profile is offered first), Opus audio as it is; no transcoding. A stream without Opus audio plays
  without sound (note `audio_unavailable`; add an Opus track with inline transcoding), video other than H.264 gives
  `unsupported_codec` with a pointer to an H.264 rendition, B-frames are noted. Viewers start at a keyframe (the
  cached one when it is at most 500 ms old, else the next), keyframe requests (PLI/FIR) pause that viewer's video
  until the next IDR picture, NACKs are answered from the send buffer. Access goes through the gate with protocol
  `webrtc` (tokens, policies, backends, `max_duration`, re-checks), each viewer is a session (bytes, frames, user
  agent, close by admin), `max_clients` per output and `webrtc.max_sessions` / `max_sessions_per_ip` over the server.
  Host candidates come from `webrtc.public_ips` or the route to the viewer; `webrtc.stun_server` adds a
  server-reflexive candidate behind NAT. The embeddable player plays it with `?mode=realtime` (and by default when
  WebRTC is the stream's only live output); the dashboard offers the output as *WebRTC (WHEP)*, lists the WHEP and
  realtime player addresses and has a *WebRTC server* settings group; the balancer redirects `/lb/whep/{stream}`
  too. The WebRTC stack is pure Rust (str0m with the dimpl DTLS stack and RustCrypto; certificates through rcgen on
  ring): no OpenSSL, no aws-lc. See [docs/webrtc.md](docs/webrtc.md).
- **Saved DVB scans on the server**: every scan that ends with services is written to `<data_dir>/scans/<adapter>-<UTC time>.json`
  (atomically, readable by the server's user only) with its metadata (adapter, device, delivery system, frequency range,
  times, transponder and service counts) and the whole result; the newest 50 are kept. New API: `GET /scans` (newest first,
  `?adapter=` filter), `GET /scans/{id}` and `DELETE /scans/{id}` (admin or operator, audited), and `POST
  /adapters/{id}/scan/streams` takes `"scan": "<id>"` to make streams from a saved scan. The dashboard's *DVB, Saved scans*
  list reads from the server (all browsers see the same list), opens a result with its services and the stream wizard,
  exports it as CSV and removes it; the browser-local list is gone. See [docs/dvb.md](docs/dvb.md#scanning-for-services).
- **A calmer CLI**: `gammity update` shows a header with the versions and release notes, a checklist of steps, waits until the restarted service is healthy and ends with a success box or the last log lines and the rollback command; new `gammity status`, `gammity restart` and `gammity reload`; colours only on a terminal without `NO_COLOR`; `gammity import --help` lists the platforms; help pages link to the docs.
- **The rest of the CLI in the same style**: `gammity check` shows "valid · 24 streams · 3 warnings" with every finding by its path and a docs link per section; `gammity doctor net` and `doctor tls` are checklists with a docs link per finding; `gammity import` ends with a report of what was not converted and what to do next; `gammity token create` and `gammity user ...` say what happened; `gammity version` also prints the commit, build date and target; `gammity models` (also `gammity ocr`) explains in plain words what it is for, finds the config itself (the systemd unit, else `/etc/gammity/gammity.json`) and says which directory it uses, `status` is a per-model checklist that says whether any stream uses OCR subtitles, and `fetch` shows each model with its checksum and the next step; `gammity --help` groups the commands (Run, Configure, Operate, Diagnose, Install and update) and every command has examples; a wrong value lists the allowed values with an example; a failed update links to the rollback docs. Machine-readable output (`schema`, `--json`) and exit codes are unchanged. See [docs/cli.md](docs/cli.md).
- **Session statistics count days in the server's time zone**: `GET /api/v1/stats/summary` groups `day` by calendar day of the
  server's zone (`TZ`, else `/etc/localtime`) instead of UTC, a date in `from` and `to` means a day of that zone (23 or 25 hours
  on a daylight-saving change) and the answer says which zone in `time_zone`. `?tz=Europe/Amsterdam` picks another zone. The
  CSV export names its file after the same days; the timestamps in the records and the CSV stay UTC. The dashboard shows
  "Days in Europe/Amsterdam (server time)" and its chart and tables use that zone.
- **Variants that convert between pictures and videos**: a picture can be made into a looping video
  (`picture_to_video`: 1 to 3600 s, H.264 or H.265, size, frame rate, silent AAC audio or none, a keyframe every 2 s)
  and a video into a still frame (`video_to_picture`: position, PNG or JPEG, size). The result is a library file of
  the other kind with the original as `parent`, so a picture can serve as a video fallback or `file` input; it goes
  through the usual queue, progress, de-duplication and delete rules. In the dashboard, New variant starts with
  "Make: Picture / Video", the suggestions include "Video loop 10 s (H.264 1080p)" and "Still frame (JPEG)", every
  one-click suggestion now asks for a confirmation first, and video pickers also list the videos made of pictures.
  See [docs/media-library.md](docs/media-library.md#variants).
- **Many SRT streams on one port**, with its own docs page [docs/srt-shared-port.md](docs/srt-shared-port.md): an
  `srt` output in listener mode can serve its callers on the shared SRT port of the server (default UDP 8891, next to
  the link's 8890) instead of a port of its own, as Flussonic does. The caller picks the stream with its SRT stream id
  (`#!::r=npo1` or just `npo1`; `u`, `a`, `tracks` and `alang` work as before). Every output keeps its own passphrase
  (set on the caller's connection during the handshake), latency, `max_clients`, `play` policy, filter and sessions;
  an unknown stream is refused with reject code 1404 and a rate-limited log line, and `srt.default_stream` serves
  callers without a stream id. The listener is bound once: adding, changing or removing outputs updates its table of
  names live and never touches the callers of other outputs. New SRT outputs made in the dashboard use the shared
  port (Port: Shared / Own port, with the caller address to copy); Settings, Network has an SRT group for the port.
  In the config: `srt` (`port`, `interface`, `default_stream`) and `shared` on `srt` outputs; validation refuses the
  shared port on another SRT listener, an `srt` input in listener mode or the link's port. Existing configs with a
  `port` are unchanged. New API: `GET /api/v1/srt`.
- **Let's Encrypt without certbot**: a built-in ACME client, with its own docs page
  [docs/letsencrypt.md](docs/letsencrypt.md). Settings, HTTPS & certificates, Let's Encrypt: enter the domains and an
  e-mail address and choose **Get certificate**; the dashboard follows the order (checking DNS, validating, issued) and
  then shows the certificate (valid until, auto-renew on, next renewal, Renew now). gammity answers the HTTP-01
  challenge from memory on port 80 (adding a listener there that serves only the challenge, one checkbox, on by
  default), checks the issued pair like an upload and writes it atomically over the listener's files, which the
  listener loads without a restart (open connections keep the old certificate). It renews from 30 days before expiry
  (a look twice a day with jitter), backs off after failures (10 minutes doubling up to a day, at least 3 hours after a
  rate limit) and raises `listener_failed` when an attempt fails. Domains whose DNS does not point here are refused,
  with an override for a NAT or proxy; wildcards are refused (HTTP-01). The account and certificates live in
  `<data_dir>/acme/` (keys 0600); every cluster node looks after its own listeners. In the config:
  `http.listeners[].tls.acme` (`domains`, `email`, `staging`, `directory`, `skip_dns_check`); existing configs are
  unchanged. New API: `GET /api/v1/tls/acme`, `POST /api/v1/tls/acme` (set up and order) and `POST
  /api/v1/tls/acme/renew`, admin only, audited as `tls.acme`. certbot stays available under More options, *Use
  certbot instead*, and `gammity tls letsencrypt`.
- **Transcoding profiles work everywhere**, with their own docs page
  [docs/transcoding-profiles.md](docs/transcoding-profiles.md). Profiles are edited in Settings, Transcoding profiles,
  which is always there (also with the Transcoded streams feature hidden), and in the Profiles view of Transcoded
  streams; both use the same editor. A stream's Transcoding tab and a transcoded stream's page have a Profile choice
  (None, a profile, or New profile, which can start from the settings the stream has now). With a profile, every
  setting left empty follows it ("From profile: 4 s") and a setting changed here is an override, marked "Overridden ·
  Reset"; a line says "Uses profile hd · 2 overrides" and links to the profile. The renditions of the profile can be
  changed one by one with the new `rendition_overrides` (matched by rendition id: video bit rate, size, audio and any
  other field), so a later change of the profile still reaches every field a stream did not override. Validation
  reports a problem of the profile on the profile and one an override causes at the override, naming it. A profile in
  use cannot be deleted; the list shows its users. New read-only API: `GET /api/v1/transcoding/profiles` (profiles
  with their users) and `GET /api/v1/streams/{id}/transcode/effective` / `GET /api/v1/transcoders/{id}/effective` (the
  settings in force and the overrides). Only workers whose effective settings change restart.
- Known clients and known players can match on **user agent as well as address**, in any combination. A known client
  gets `user_agents` next to `match`, a known player gets `addresses` next to `user_agent`, and `combine` (`any` by
  default, or `all`) says whether one list or both must match when both are filled. User agent texts are the same
  case-insensitive substrings known players always used. SRT, RTMP and UDP callers have no user agent, so only
  addresses can match them (an `all` entry with user agents never does). Settings, Access, Known clients and Known
  players have Addresses and User agents lists and a Match choice (Any of these, All of these) that shows when both are
  filled. Existing configs are unchanged. See [docs/known-clients.md](docs/known-clients.md).
- Maintenance of a cluster node, with its own docs page [docs/maintenance.md](docs/maintenance.md): the Nodes tab of
  the Cluster page has a **Maintenance** action per node (the drain flag, one concept) whose confirmation says how many
  streams on other nodes take their input from it, how many will switch to their next input and how many cannot. Its
  jobs move away as before, and every other node now moves its streams whose input pulls from the node to their next
  input make-before-break: the next input starts, the switch waits until it has been healthy for 2 s and is cut at its
  keyframe, then the old input stops (switch cause `maintenance`). At most 2 streams per node move at a time; a stream
  without another input stays and is listed with why (`no_other_input`, `no_healthy_input`, `manual`). While the node
  is in maintenance it is not chosen as a source again (failover, return and the pulls of `gammity` inputs put it
  last), and after **End maintenance** streams return gradually (2 per second, then the usual `return_after`).
  The node row shows a Maintenance badge, the progress ("Moved 8 of 12 streams") and the streams that cannot move;
  `GET /api/v1/cluster/nodes` has `maintenance` per node, the status documents `pulls_from`, and a stream's failover
  state `avoided` and `maintenance_target`.
- Bandwidth per cluster node is detected by default ([docs/cluster.md](docs/cluster.md#bandwidth-per-node)): the link
  speed of the network interface the node serves on (Linux sysfs; bonds, VLANs and bridges followed, virtual
  interfaces ignored, unknown is no limit) is reported as `detected` and is the node's `capacity.mbps_in` /
  `mbps_out` unless declared. The scheduler counts job demand against it, the balancer weighs nodes by their free
  bandwidth below `max_load`, and a `gammity` input with several nodes now prefers the node with the most free
  outgoing bandwidth. The Nodes tab shows `Out 3.2 / 10 Gbit/s` with a bar, and the capacity fields in the cluster
  settings show the detected value as placeholder ("Detected: 10 Gbit/s"); a value is stored only to override it.

- Media library variants ([docs/media-library.md](docs/media-library.md#variants)): a picture or video in the library
  can get variants made inside gammity with ffmpeg, such as a picture resized or converted to JPEG, or a video transcoded
  to H.264 / H.265 + AAC at another size, frame rate or bit rate (always a transport stream), so it fits a stream or
  the transcoder. A variant is a library file of its own (`parent`, `source`, `recipe`, `status`, `progress`, `error`),
  picked like any other file. `POST /api/v1/media/{id}/variants` (operator, `202`; the same recipe again returns the
  existing variant or retries a failed one); `GET /api/v1/media/{id}` embeds the variants of an original, and
  `GET /api/v1/media?originals=true` lists originals only. Jobs run in the background (one picture and one video at a
  time), are stopped at shutdown and show `interrupted` afterwards. Deleting an original deletes its variants and is
  refused while any of them is in use.

- Viewer countries (GeoIP), for statistics only, with their own docs page [docs/geoip.md](docs/geoip.md). A session now
  has a `country` (ISO 3166-1 alpha-2) looked up once from the client address, shown in the Sessions list (a Country
  column and the session details), counted in a **Viewers by country** list on the Sessions overview and available as
  `group_by=country` in `GET /api/v1/stats/summary` and the Statistics page, as a `country` field of the session
  records (also in the CSV, as the last column) and of the `GET /api/v1/sessions` objects. The country never takes part
  in access: country rules stay removed and a config that uses them is still refused.
  - On by default, nothing to fill in: gammity downloads the free DB-IP "IP to Country Lite" database (CC BY 4.0) in
    the background at start and every month, into `<data_dir>/geoip/`. The new file is verified (it must open as a
    country or city database) and replaces the old one atomically; a failed download keeps the old database and is
    shown in Settings and logged. It never blocks the start or the data path. This month's file is tried first, last
    month's when it is not out yet.
  - `settings.geoip`: `enabled`, `path` (a `.mmdb` of your own instead of the download, read again when it changes) and
    `url` (download from another address: `.mmdb`, `.mmdb.gz` or the `.tar.gz` MaxMind serves; a key in the address is
    never logged). Settings, Storage & DVR, Viewer countries shows the state of the database (type, built, downloaded,
    the last error) and carries the credit "IP geolocation by DB-IP" that the licence asks for, shown wherever countries
    are. `GET /api/v1/geoip` reports the state. The old `settings.geoip.database` is refused with the new key to use
    (`path`).

- Settings, Features (`#/settings/features`, [docs/features.md](docs/features.md)): optional dashboard features that
  are hidden until switched on, backed by the new `ui.features` config object. The first one is
  `ui.features.transcoders`: the Transcoders tab under Streams is now hidden by default. It stays visible when the
  config already has a shared transcoder (`transcoders`), and `#/transcoders` keeps working when visited directly.
  Transcoding inside a stream is not affected. A second switch, `ui.features.multiplexes` (default on, stored only when
  off), hides the Multiplexes tab the same way: it stays visible while the config has a multiplex. Both are
  dashboard-only settings; changing them restarts nothing.
- Compound PID selectors, with their own docs page [docs/pid-selectors.md](docs/pid-selectors.md): a kind (`video`,
  `audio`, `subtitle`, `teletext`, `data`, `scte35`) followed by an optional codec, language and position, like
  `audio:aac:nld`, `audio:mp2:deu`, `video:h264:eng`, `video#0` or `audio:nld#1`. In `drop_pids` and `keep_pids` a
  selector matches every stream that has all its parts; in `pid_map[].from` it maps the first match (PMT order), is
  inactive with a warning while nothing matches, and follows the track to another PID on every new PMT. ISO 639-1
  languages (`nl`, `en`, `de`) are stored as ISO 639-2 (`nld`, `eng`, `deu`), codec aliases (`mp2a`, `mp4`/`avc`,
  `h265`, `mp4a`, ...) as the canonical name, and bibliographic language codes match their terminology form (`dut` is
  `nld`, `ger` is `deu`), also in `processing.languages` and the component filters. Earlier selector forms keep their
  meaning and spelling; only `audio:<codec>` (formerly read as a language code) now selects the codec.
- `GET /api/v1/streams/{id}/pids/select[?select=...]`: the elementary streams of the input program in selector terms
  (PID, kind, codec, language, position, bitrate and the shortest selector per stream) and what a selector matches
  and resolves to, for the PID map builder.
- `settings.service.provider`: one SDT provider name for every stream without a `processing.service.provider` of its
  own; applied live (new SDT version, no restart).
- TLS certificates for the HTTP listeners, with their own docs page [docs/tls.md](docs/tls.md):
  - Upload in the dashboard (Settings, TLS) and through `POST /api/v1/tls/inspect` and `/tls/upload`: any number of
    files at once, each file and PEM block recognised (leaf, intermediates, full chain, root, PKCS#1, PKCS#8 and SEC1
    keys, DER, PKCS#12/PFX with its password). gammity assembles the chain leaf first, checks that the key belongs to
    the leaf, refuses broken, expired or not yet valid sets with the reason, warns about an incomplete chain, an expiry
    soon and a name that does not match. The pair is stored in `<data_dir>/tls/<name>/` (mode 0600) and the listener
    pointed at it through the normal config write (audited as `tls.upload`).
  - The certificate of every HTTPS listener in the dashboard and `GET /api/v1/tls`: names, issuer, expiry, SHA-256
    fingerprint, source and problems.
  - The alert `tls_cert_expiring` when a certificate enters its last `monitoring.tls_expiry_days` days (default 14)
    and when it expired.
  - Let's Encrypt with certbot: `gammity tls letsencrypt --domain ... --email ... [--listener ...] [--staging]`, run
    as root. gammity serves the HTTP-01 challenge from `<data_dir>/acme-webroot` on every listener on port 80 and on
    listeners with the new `acme` role (only the challenge), or certbot answers itself when port 80 is free. A deploy
    hook (`gammity tls deploy-hook`) copies every renewal to `<data_dir>/tls/<domain>/` for the service user;
    `/etc/letsencrypt` keeps its permissions. The dashboard (`POST /api/v1/tls/letsencrypt`) checks DNS and certbot,
    can add the challenge listener and shows the exact command to run as root: the hardened service cannot run
    certbot itself. `gammity doctor tls --domain ...` checks DNS against this host's addresses, port 80 and certbot.
- Lock-out protection for listener changes:
  - `gammity check`, every reload and every API change load the TLS files of new or changed listeners and refuse a key
    that does not belong to the certificate, unreadable files, a chain that does not parse or does not start with the
    server certificate, and an expired certificate (a warning when it expires soon). A refused reload keeps the running
    config and raises the new alert `listener_failed`.
  - A changed listener whose certificate does not load keeps the previous listener on that address running; one that
    cannot bind starts the previous one again; a removed dashboard/API listener stays while another listener of the
    same change failed. All of these raise `listener_failed`, as does a renewed certificate that does not load.
  - A change through the API of the listener the request came in on is applied with a 60 s confirm-or-rollback window:
    the answer carries `listener_change`, the dashboard asks to reconnect on the new address, and
    `POST /api/v1/config/listeners/confirm` from a new listener keeps it. Without it a timer in the server restores the
    previous listeners (audited as `config.listener_rollback`).
- Media library for fallbacks: upload PNG, JPEG, TS and MP4 files once (**Media** tab of the Streams section, or in
  the picker behind **Fallback: Picture / Video** on the Inputs tab, by drag and drop) and pick them from a grid with
  thumbnails, sizes and "used by N streams", instead of typing a path on the server. Files are recognised by content,
  stored under generated names in `<data_dir>/media/`, and can be renamed and deleted (refused with 409 while a
  stream uses the file, unless `?force=true`). An MP4 is converted to a transport stream at upload (needs ffmpeg).
  Streams keep referring to the file by its absolute path. New `GET`/`POST /api/v1/media`,
  `GET`/`PATCH`/`DELETE /api/v1/media/{id}`, `GET /api/v1/media/{id}/thumbnail`, the setting `settings.media.max_video_mb`
  (default 500) and the audit actions `media.upload`, `media.rename` and `media.delete`. In a cluster the files exist on
  the receiving node only; see [docs/media-library.md](docs/media-library.md).
- Bulk edit: **Set fallback** puts a picture or video of the library at the end of the inputs of the selected streams
  (or removes the fallback), with the usual per-stream review. New bulk action `set_fallback`
  (`POST /api/v1/bulk/streams`). Renditions of a transcoder are left out.
- Input media info and Output media info on the Overview of a stream: one line per track (id, codec, picture size,
  frame rate, interlaced or progressive, channels, sample rate, language, bit rate, PID), the ids being the selectors
  of `?tracks=` and the `track_id` of `media_info.json`. A click opens the track with all its fields and the selector
  and SRT stream id to copy. The output side shows the PID a track had at the input where it differs, and a line per
  other rendition of an inline-transcoded stream. The header of the stream page shows the picture class (SD, HD, FHD,
  UHD), the bit rate out and in and the depth of the archive. New `GET /api/v1/streams/{id}/media`; see
  [docs/stream-media-info.md](docs/stream-media-info.md).
- Known clients: `settings.known_clients` names the machines that pull streams by IP address or CIDR (IPv4 and
  IPv6, first match wins), so sessions show "transcoder80" or "DVR server" without any change on the consumer. The name
  is the `client` of every session (`GET /sessions` with a `?client=` filter, WebSocket snapshots and updates, stream
  status, session records, the CSV as the last columns, `session_start` and `session_end` webhooks) and
  `group_by=client` with `streams` and `avg_bitrate_bps` per group in the session statistics. Changing the list relabels
  open sessions and restarts nothing. The dashboard has a Known clients section under Settings, Access, and a Client
  column and filter in Sessions. See [docs/known-clients.md](docs/known-clients.md).
- A name a client gives itself, for callers that all arrive from one NAT address: the `u` field of an SRT stream id
  (`#!::u=transcoder99`) or a `client` query parameter becomes `client_claimed`, shown as "(claimed)" after the known
  client and the user. The `a` field of an SRT stream id is shown as `client_app` (Flussonic sends `v26.11-0-release`).
  Both are informational: they never admit or refuse a client.
- Sessions page: a summary bar (sessions, rate, sent, and a chip per client that filters), sessions grouped by client
  (or by stream, or flat) with the application and address per group, a details row per session instead of the raw
  stream id column, a sticky header and cards on a phone.

### Changed

- **The cluster key rotates by itself.** The controller replaces the key the nodes sign with every 30 days (and one
  day after a cluster first runs on its configured secret): it offers a new random key to every live node, sealed
  with the current key, and once all of them hold it every node switches; the old key stays accepted for a 7-day grace
  period and is then dropped by every node on its own. Orders carry the controller term and every step is idempotent,
  so a controller change in the middle finishes the rotation. The rotated keys live in `<data_dir>/cluster/keyring.json`
  (0600), never in the config file: `cluster.secret` stays the bootstrap value, and changing it is an override that
  starts a fresh key epoch. A node that was down catches up by itself during the grace period (it fetches the current
  key, sealed with the old one); after it, the dashboard says it needs to join again and offers a one-step **re-join
  code** (`"rejoin": true` on `POST /api/v1/cluster/join-codes` and `/cluster/join`, no restart). A secret from
  `${env:NAME}` is not rotated (managed in the variable). The dashboard shows one line, "Cluster key: rotated
  automatically · last rotation · next", with **Rotate now** (optionally dropping a leaked old key at once);
  `previous_secret` and `next_secret` are hidden from the settings form and deprecated (still valid for a rotation by
  hand). The rotation API keeps `GET /api/v1/cluster/secret/rotation` (new view) and `POST .../rotate`
  (`revoke_previous`, works on any node); `.../rotation/force`, `.../rotation/reset` and `DELETE .../rotation` are
  gone. See [docs/cluster.md](docs/cluster.md#rotating-the-cluster-key).

- **Chosen media in pickers**: the file chosen for a fallback or an input is one row with a larger thumbnail, the full
  name, a muted "JPEG · 1280×720 · 36 kB" line, a readable version choice and a "Change" button. The "Text on the
  picture" field is gone from the dashboard (the `text` setting of an `image` input still works in the config).

- A new DVB adapter is made in one form: pick a tuner from the tuners found on this machine (grouped by card, with
  who uses each), the delivery system with its fields right below, then the name. The id follows the system and
  frequency (`dvbc-346`) until you type one. Adapters can be deleted from their card in the list and from their
  page; one that streams read from lists those streams with a link to each. Multiplexes can be deleted from their
  row in the list too.
- Settings, EPG is a table of guide sources instead of two long lists. Each row says where the guide comes from
  (the broadcast of a stream, an XMLTV URL or an XMLTV file, with the stream name and a link to it), how it is doing
  (updated 2 minutes ago, programmes, or the error) and what it is published as (the file name and channel id). A row
  opens the page of that guide source: "Where the guide comes from" and, right under it, "Where it is published", where
  the XMLTV file or link and its channel id are added, changed and removed. An export that publishes several
  sources shows under each of them and can be edited from either. The separate list of exports is gone from Settings;
  the config keeps `epg.exports[]`. See [docs/epg.md](docs/epg.md#the-epg-settings-in-the-dashboard).
- The default HTTP listener (a config without `http.listeners`) and the config `gammity init` writes listen on
  `0.0.0.0:8000` instead of `127.0.0.1:8000`, like `gammity service install` already did. The default account
  still has to choose a new password at the first login; while an account has the default password and a
  listener with the `api` or `ui` role is reachable beyond loopback, every start logs a warning starting with
  `SECURITY:` that names those addresses.
- The log line of every SCTE-35 cue moved from `info` to `debug`; the `scte35` stream event is unchanged.
- `media_info.json` now has `is_progressive` for MPEG-2 video as well (from the sequence extension).

### Fixed

- **Astra import: `epg_export` channel ids.** Without `xmltv_id` the XMLTV channel id is now the Astra stream id, as
  Astra writes it, instead of gammity's `{service_id}.{tsid}.{onid}` default; the "no placeholder" warning no longer
  fires for an export that selects a single service.
- **Astra import: SRT on an interface.** `srt://eth0@:port` listeners bind all IPv4 addresses of the interface, like
  Astra, instead of only the first one.
- The built dashboard's Content-Security-Policy now allows `blob:` media and workers, so the live player (mpegts.js and hls.js) plays outside the development server too.
- DVB adapters on multi-tuner cards: `device_path` names the card, and every adapter of an octa DVB-C/T2 card
  shares it, so an adapter with `device_path` opened the card's first adapter, which another adapter already had
  ("Resource busy" in a retry loop). The new `device_index` says which adapter of the card is meant; without it
  the configured `adapter` number picks the card's adapter (older configs keep working), and a number that is not
  on the card is an error naming the candidates instead of another tuner. A frontend that another adapter or
  another program holds is reported as "in use by adapter X" or "in use by another process: name (pid)", retried
  with a growing pause (5 to 60 s) and logged once. The Devices listing and `GET /api/v1/adapters/devices` show
  each tuner's place on its card, who uses it (also another program) and its last driver error. See
  [docs/dvb.md](docs/dvb.md) (Device identity).
- NVENC transcoding with ffmpeg 4.4 (Ubuntu 22.04, older NVIDIA drivers): the probe reads the options of
  `h264_nvenc`, `hevc_nvenc` and `scale_cuda`, and the command leaves out `cbr_padding` and the `format` of
  `scale_cuda` when the build lacks them; renditions that need a pixel format conversion or a crop on the GPU
  are not put on such a pipeline. See [docs/transcoding.md](docs/transcoding.md) (Supported ffmpeg versions).
- "Pin defaults" no longer writes a setting where it does not apply: EIT-only settings (`schedule`, `days`,
  `tables`) on XMLTV EPG sources made the config invalid, and the same held for the inline-only settings of a link
  input, the burn-in settings of another type and the DVB-C/DVB-T settings of a modulator. The schema marks such
  settings with `x-applies-when`, and the dashboard follows it. "Pin all defaults" now also writes `settings.update.api`
  and the other settings of a section the config file leaves out.
- "Pin defaults" leaves out the settings that follow another layer when they are left out (the audio of a
  transcoder, rendition or audio track, a stream's `quality`, `backup` and EPG settings, anything in an entry
  with a `profile`; marked `x-inherits` in the schema): writing the default there would override the layer
  above. The same schema field also fixes a wrong default (`aac`) on the video codec of a rendition.
- Settings, Link & cluster no longer shows "unsaved changes" when you only look at it: an empty `cluster` section
  that the form opens is no change.
- The review dialog (save, pin defaults, conversion) is one column: the diff is the only thing that scrolls, the
  buttons stay in view and a long list of problems folds away behind its count.
- Closing a session on the Sessions page no longer turns the button into an inline confirmation that ran off the
  right edge of the table: closing one session, or all that are ticked, asks in a dialog that is always in view.

## [0.7.0] - 2026-12-02

### Added

- Flussonic-compatible per-stream JSON, for middleware that polls Flussonic: `/{stream}/media_info.json` (title from
  the SDT service name, `program_id`, SDT `provider`, and `tracks[]` with codec, bit rate, language, picture size,
  profile, level, frame rate, GOP, sample rate and channels; fields gammity cannot know are left out) and
  `/{stream}/recording_status.json` in Flussonic's shape (`{"news": {"from": .., "to": ..}}`, `{"news": {}}` without
  archive or data). Both follow `settings.dvr.flussonic_urls`, the access rules of a play request of the stream and
  never shadow another route. `media_info.json` reads the live analysis plus a short cached sample of the stream
  (at most once every five minutes) and, for an inline-transcoded stream, answers for the primary rendition.
  `/dvr/{stream}/recording_status.json` keeps its own shape; **the alias `/{stream}/recording_status.json` of a
  stream with an archive changed from that shape to Flussonic's.** The track ids of `media_info.json` are the
  selectors of `?tracks=`.
- RTSP playback: with the new RTSP server (`rtsp.listeners`, optional TLS for RTSPS) an output of type `rtsp` makes a
  stream playable at `rtsp://host:port/<name>` for players, set-top boxes and recorders. H.264 and H.265 video, AAC and
  Opus audio go over RTP interleaved in the RTSP connection or over UDP (from a configurable port pool, only to the
  player's own address), with RTCP sender reports; every player starts at a keyframe. `?tracks=` and `?alang=` pick the
  tracks as on the HTTP routes (a malformed selection is refused). On a stream that is transcoded itself the output
  takes `rendition`, keeps the stream id as its path and follows the access policy and session attribution of the
  stream. Players are admitted through the access policy with protocol `rtsp`: `?token=`, `?user=&password=` or RTSP
  Basic authentication; they are sessions (`rtsp`), honour `max_clients`, and a player that does not keep up is
  dropped as a slow consumer. A connection that is not admitted within 30 s (or 32 requests) ends, a client that
  pipelines requests without reading holds a bounded buffer, and a track whose codec or audio parameters change under
  a player (failover to a source with other audio) ends its session so the player describes the stream again. A
  changed `rtsp` section restarts only the RTSP server. See docs/rtsp.md.
- Embeddable player: `/embed/{stream}` (also `/{stream}/embed.html`) is a small light page with a `<video>` that
  plays a stream's HLS output in a browser, for an `<iframe>` on any site. It takes `token`, `tracks`/`alang`,
  `from` (plays the archive from that moment, with a seek bar), `mode=realtime` (WebRTC when the stream offers
  it), `autoplay` and `muted`. It follows the access rules of a play request exactly, makes no third-party request
  and can only be framed by its own origin, or by the origins in the new `http.embed_origins`. The script is a few
  KiB; hls.js is loaded only where the browser has no native HLS.
- Per-request track selection: `?tracks=v1a2` (video `v`, audio `a`, DVB subtitle `l` and teletext `t` streams, each
  kind counted from 1 in PMT order, as Flussonic does) and `?alang=nld` deliver
  only the chosen streams, with a rewritten PAT and PMT and the original continuity counters, on HTTP-TS, on
  HLS with TS segments and low-latency parts (the playlist keeps the selection on every segment URI) and on DVR
  catch-up segments, also when relayed from another server. Indexes count over the programme the output sends.
  RTMP play refuses a selection with an error instead of sending every track. `http.embed_origins` takes
  `https://*.example.net` for every subdomain and refuses a value the player policy cannot carry.
- Track selection on SRT listener outputs: a caller asks for streams in its stream id, in the access control syntax
  (`#!::r=news,tracks=v1a2,alang=nld`, the other fields keep their meaning) or as a query string
  (`tracks=v1a2&alang=nld`). Each caller with a selection gets its own rewritten PAT and PMT with continuous
  continuity counters; callers without one share the output's packets as before. A malformed selection is refused
  during the handshake with SRT reject code 1400 and logged. The session list shows each caller's selection.
  The whole reference is one page: [docs/track-selection.md](docs/track-selection.md).
- Transcode a stream itself. A `transcode` section on a stream (`streams[].transcode`) converts the stream while it
  keeps its id, its page and its play URLs: no transcoder entity and no rendition streams appear in the config or the
  stream list. The first rendition is what the stream carries; with two or more renditions its HLS and DASH outputs
  become ABR ladders by themselves. The section takes every field of a transcoder plus `enabled` (an off switch that
  keeps the settings), `profile`, `record`, `fallback` and `placement`. Docs: [Two ways to
  transcode](docs/transcoding.md#two-ways-to-transcode), examples `examples/transcode-inline.json` and
  `examples/transcode-inline-channels.json`, quick start "Transcode a channel".
  - Outputs choose their picture with `outputs[].rendition`: the whole ladder (`hls`, `dash`), the first rendition
    (every other type), one rendition by id, or the untranscoded `source`. An output on the first rendition keeps its
    address, so switching transcoding on or off changes no play URL or push target.
  - Inputs, failover, backups and the fallback slate sit in front of the transcoder: a switch never restarts the
    worker or changes the PIDs, codecs or numbering of the renditions. EIT generated from the guide is made on every
    rendition; DRM content ids and key server URLs of the whole ladder use the stream id; the archive is named after
    the stream whether it records the first rendition or the source (`transcode.record`), so switching transcoding
    on or off continues the same archive.
  - While the transcoder is down, every rendition sends the stream's fallback (its lowest-priority `image` or
    looping `file` input) instead of going off air (`transcode.fallback`, `auto` by default). The fallback is
    rendered once per rendition in its codec, size and bit rate, independently of the failed worker, cached in
    `<data_dir>/fallback/`, and the renditions return to the worker when it is back.
  - In a cluster a transcoded stream with `placement` is split like a standalone ladder: ingest on a headend node,
    the transcoder on a GPU node (`transcode.placement`, else the ingest group), delivery on edge nodes and the
    archive on DVR nodes. Nodes now speak cluster protocol 1.1; while a node of an older release is in the cluster,
    the controller refuses a shared change that adds or changes a transcoded stream.
  - A config that uses these fields does not load on an older release; convert to separate streams first to go back.
- A Transcoding tab on the stream page. One switch turns the stream's own transcoding on, with a preset (one H.264 and
  AAC rendition, or a 1080p to 360p ladder) and the room this node has shown before saving; once on, it shows the
  worker and every rendition live (state, encoder, CPU or GPU, frame rate, speed, bit rate, readers, last error, why
  a worker waits in the queue and whether each fallback is ready), the settings with the renditions editor of the
  Transcoders page, and the rest under Advanced. Outputs get a Rendition choice with the address it produces,
  Analysis a selector between the input, the picture before transcoding and each rendition after it, Archive says
  what is recorded, and the stream list shows a "Transcoded" badge with the state of the transcoder.
- Separate rendition streams (`transcoders[]` and one stream per rendition) stay as the alternative.
  `settings.transcoding.separate_streams` (default off) offers them for new setups, and a config that already has
  `transcoders[]` keeps working and shows them. The Transcoders page lists both ways in one table with a Kind column
  (Stream, Separate streams) and filters by kind, state and GPU. "Create ladder" is now "Transcode streams": it
  transcodes the stream itself by default, and offers "Create separate rendition streams" only where the server offers
  that model, saying that it creates new streams.
- Convert between the two ways without breaking a viewer. `POST /api/v1/transcoders/{id}/convert/inline` proposes
  transcoding of the transcoder's source stream itself (the rendition streams and the transcoder go away),
  `POST /api/v1/streams/{id}/transcode/convert/standalone` the reverse, with readable ids. Every URL, RTMP play name
  and push destination keeps working: outputs that move get an explicit `path` (or `name`) equal to their old
  address. The answer is the proposed config for the review dialog plus `changes`, `blockers` (what cannot be
  converted without losing something, for example a ladder that is not every rendition, or a DVR archive on a
  rendition stream; some can be confirmed) and `notes`. Nothing is written until you save the reviewed change; the
  dashboard has "Convert to stream transcoding" and "Convert to separate streams".
- The API, alerts and metrics speak of the stream. `GET /streams` lists a transcoded stream once with a `transcode`
  summary; its status lists the inputs, every output (with `rendition` where it differs), the sessions of all
  renditions and its `parts`, and `?part=source|<rendition>` reads one part. New: `GET /streams/{id}/transcode` and
  its restart and burn-in routes. Manual input selection, SCTE-35 insertion and the ECM view act in front of the
  transcoder, a restart restarts the whole stream, and change plans say what the transcoder and each part do (a
  change of only the transcoding restarts just the worker). The internal parts (`news~source`, `news~sd`,
  `news~transcode`) never appear in lists, playlists, the guide or the link catalogue; writing to one answers
  `409 managed_by_stream`, and a part other than the first rendition can be named as a service of a multiplex.
  `GET /transcoders` lists both kinds (`kind`), and `GET /transcoding/capabilities` says whether separate rendition
  streams are offered (`separate_streams`). Alert events (webhook, Slack, Telegram, e-mail) and WebSocket
  `stream.event` carry the stream plus a new `part` (`source`, a rendition id or `transcode`), there is one
  `stream_offair` per stream, templates get `{{part}}`, and sessions on another rendition are listed under the stream
  with `rendition` (also in the session records, the CSV and the Prometheus counters). `gammity_transcoder_*` series
  of such a transcoder gain a `stream` label (a transcoder of `transcoders[]` is unchanged).

### Fixed

- DVR: stopping gammity or restarting the archive could hang forever when an archive I/O thread was going to sleep at the moment of the shutdown (a lost wake-up). The shutdown flag is now set under the work lock.
- An RTMP listener output on a rendition of a stream transcoded itself registered its play name under the internal
  part id (`news~sd`) instead of the stream id that validation and the dashboard use.
- An ABR ladder of an on-demand stream now wakes its on-demand variant streams with it and keeps them running while
  the ladder is watched; before, a player of the ladder only saw the master's own variant.

## [0.6.0] - 2026-12-01

### Security

- No shared secret is typed or copied by hand any more. New cluster nodes and link peers join with a one-time join
  code (random token, address, certificate fingerprint, expiry; kept hashed, single use, revocable, audit-logged,
  never logged). The joining server accepts only the certificate named in the code, so the cluster secret or the new
  link key travels over a connection that a server without that certificate cannot read or answer; plain HTTP pairing
  is refused unless both sides allow it. The unauthenticated pairing routes lock out an address after 5 wrong codes
  in 10 minutes, rate-limit requests with unknown codes globally (never a pending one), and revoke a code after 3
  wrong tokens. Pairing, link-key rotation and server-made tokens go through the shared-config gate (`not_controller`
  for a shared part off the controller); cluster
  nodes pin each other's certificates from the join (`cluster.nodes[].fingerprint`), so self-signed TLS works; secret
  rotations start only on the controller after asking every node. A rotation is hygiene, not leak recovery: after a
  leak remove the node or peer on both sides and pair again (docs/cluster.md).

- Transcoding: `encoder_options` keys are now checked against the way ffmpeg reads them. Every key takes exactly
  one value, so options of the ffmpeg program itself (which ffmpeg reads with their own meaning), container
  options and options that read or write files are refused, values can no longer name a file or a protocol, and
  `x264-params`, `x265-params` and `svtav1-params` are checked key by key and merged with gammity's own. Before,
  some of these keys passed validation and could make ffmpeg write files in the state directory or change the
  output timing. A config that used such a key fails validation with the key named; the command builder checks
  the keys again. Present since `encoder_options` was added.

### Added

- Pairing with join codes (task 18.6). Cluster page: **Add node** makes a code for a new node id with its roles;
  **Join a cluster** on the new server joins with it (the member adds the node, tells the other nodes and hands over
  the cluster section; the new node starts as a member after a restart). Link page: **Add peer** makes a code with the
  peer's grant, **Join with code** adds the upstream with a key the publisher generated, pinning a self-signed
  certificate (`link.upstreams[].fingerprint`). API: `POST /cluster/join-codes`, `POST /cluster/join`,
  `POST /link/join-codes`, `POST /link/join`, `GET /pairing/codes`, `DELETE /pairing/codes/{id}`.
- Rotating the cluster secret by itself: **Rotate secret** (`POST /cluster/secret/rotate`) generates a new secret and
  walks every node through accept, sign and retire, with status per node, skipping unconfirmed nodes after an
  administrator's decision and abort during the first phase; it goes on after restarts. Cluster secrets now apply
  without a restart.
- Rotating a link key from either side (**Rotate key**, `POST /link/peers/{id}/rotate`,
  `POST /link/upstreams/{id}/rotate`), over the signed link, with the new key sealed.
- Generated secrets: **Generate** on every secret field (`POST /secrets/generate`), a generated key for a new link
  peer and a generated secret for a new cluster section saved without one (listed once in the answer), and API
  tokens created on the server and shown once (Settings, `POST /tokens`).

- Generated ids everywhere. A new entry in any dashboard form starts with a readable, free id you can type over: the
  slug of its name once it has one (`NPO 1` becomes `npo-1`, until the id is edited by hand), else its type
  (outputs and inputs: `hls`, `hls-2`, `udp`, `http` for `http_ts`) or its kind with a number (`stream-1`,
  `multiplex-1`, `dvbs2-1`, `newcamd-1`, `peer-1`, `upstream-1`, `rule-1`, `node-1`, `group-1`, `transcoder-1`,
  `profile-1`; a rendition is named after its height, `720p`; a new user `user-1`; a list keyed by a name, such as
  the API tokens, `api-token-1`). This was done for some lists in 0.5.0; it now holds for every list: inputs and
  outputs added from the wizard, the source picker, the fallback picker and the stream pages, the link drawers, users,
  transcoders, profiles and renditions, a copy (`-copy` is made free), a stream started from a scanned service, the
  bulk editor and the recipes of the bulk page (their output id field is prefilled the same way). Changing the type
  of a new output follows the id (`hls` becomes `udp`); an id you typed stays. The rules live in one place on each
  side (`ui/src/lib/ids.ts`, `gammity_config::ids`) and are tested with the same cases.
- API: `POST /streams`, `POST /multiplexes` and `POST /adapters` accept a body without an `id` and make one by the same
  rules (the answer carries it); `POST /users` does the same for `name`; an `add` of the bulk edit without an `id`
  gives each stream its own free id of the type (`hls`, `hls-2`). A given id is used as it is. See
  [Generated ids](docs/api.md#generated-ids).
- Dashboard: the bulk editor of streams is a page of its own now (`#/streams/+bulk?ids=a,b,c`, so it can be
  bookmarked and shared; a selection too long for an address is kept in the dashboard instead), opened with
  **Edit n streams...** in the selection bar of the Streams list. On the left the selected streams, each with a
  button to take it out and **Add streams** with the search and filters of the list; streams derived by the gammity
  link are listed and left out with the reason. On the right **Common changes** for the everyday jobs, each a small
  form and then the same review: turn previews on or off (a preview output is added to every stream that has none;
  a stream that has one is left out and said so), add or remove HLS and HTTP-TS outputs, add a UDP multicast output
  with the port or the last number of the address counting up per stream (the destinations are listed and a clash is
  shown before the review), DVR recording on or off with retention and size, descrambling of the DVB inputs
  (softcam, CI, none, follow the global setting), the EPG source and channel, the category and tags, and turning
  streams on or off. Below that the full editor (Outputs, Inputs & CAS, Processing, EPG, Access, DVR, Metadata)
  with "mixed (n values)" and **Leave unchanged**, and **Find a setting** to narrow the fields. After saving the page
  says what changed and links back to the list with the same streams ticked. The drawer is gone; the API is
  unchanged (the recipes only build `edit` operations, or the existing tag and on/off actions).
- Dashboard: the **Optimize** page (*Settings, Optimize*) checks whether the host is set up well for gammity and tells
  the operator what to change. Small checks in four groups: network (socket buffers, `udp_mem`, input queue, UDP
  datagrams dropped on full buffers, NIC link and ring sizes, congestion control, and the findings of `gammity doctor
  net`), system (open-files limit, kernel file limits, time synchronisation, memory, swap, free space of the data and
  DVR directories, CPU governor, clock source, kernel, irqbalance), GPU and transcoding (ffmpeg version, encoders, NVIDIA
  driver, the NVENC session limit of consumer cards with a pointer to the third-party nvidia-patch, VAAPI render
  nodes) and DVB (adapters and drivers, firmware errors in the kernel log when readable). Each check shows what was
  found, the value to aim for (exactly the values of `packaging/tune.sh`, compared by a test), the reason, and a fix
  with a copy button for the command. What cannot be read without root is `unknown` with the reason. A summary line
  counts `n ok, n warnings, n problems`. `GET /api/v1/system/optimize` (every dashboard role, cached five seconds) and
  `POST /api/v1/system/optimize/refresh` (operator) serve the same report. See `docs/operations.md`.
- `gammity doctor net` and the Optimize page share one implementation (`gammity_api::doctor::net`); the output of the
  command is unchanged.
- Defaults are visible and can be pinned (task 18.7). Every setting whose description names a literal default
  (`Default: 7`, `Off by default`, ...) now has it as the `default` of the config JSON schema (about a hundred
  settings that had it only in their text, among them `epg.sources[].days`); a test fails when a description names a
  default the schema lacks. The forms show it: an empty setting has the default as its placeholder and a small
  **Default: 7 days** on the label line, with the unit. What the dashboard creates (list entries, inputs and outputs,
  new streams, multiplexes and adapters, scan-created streams, outputs of a bulk edit) is prefilled with the defaults
  of the settings the form shows first. **Pin defaults** (per settings section and per stream, multiplex or adapter)
  and **System, Defaults, Pin all defaults** fill the empty settings of existing entries with today's defaults,
  through the review dialog, with the counts per section. Defaults that changed between versions are kept in a small
  table (`gammity-config::changed_defaults`): the first start of a newer version logs a warning for every changed
  default the config leaves out, and `GET /api/v1/config/changed-defaults` and System, Defaults list them with how
  to keep the old value.

- DVB scan wizard: a `This transponder` (`current`) scan now lists the announced transponders of the NIT (actual
  and other networks) with their delivery system tuning (`announced` in `GET /adapters/{id}/scan`), without
  interrupting the adapter. Each is marked "in use by <adapter>" or free, and a free one can be turned into a new
  adapter (*Add adapter here*).

- The Cluster page of the dashboard shows the whole cluster (AD-58): **Nodes** (state, roles, groups, version, load
  bars per resource, GPUs, clock skew, config sync, the controller and its term, drain and undrain with a
  confirmation), the **hot-standby pair** panel (both roles, the peer, the witnesses, the switch with a confirmation;
  force only while the peer is down, with a warning), **Topology** (groups as columns in stage order, streams as flows
  ingest to transcode to record and deliver with the bitrate of each hop and a state, filters by stream, group and
  node, click-through to the stream on the node that runs it, summed per group pair when zoomed out or with many
  flows; own SVG layout, no graph library), **Jobs** (pending ones with the reason, the share per node, move, drain and
  rebalance each previewed before they are applied), **Archives** (replication lag per stream and node), **Balancer**
  (status, weight and share per node, redirect counters, last decisions) and **Settings** (the `cluster` section as
  a schema-driven form). A placement form with group pickers and capacity hints sits on the stream page and in the
  transcoder settings. New WebSocket topic `cluster` (`cluster.snapshot`, `cluster.update`, latest wins).
- Dashboard: the Archive tab of a stream. A timeline of the archive in a window of an hour, a day or a week shows
  the recorded ranges, the holes between them, the ranges only an upstream holds, the programmes of the guide and a
  marker for now; click a point or a programme to play from there in an embedded player (hls.js, loaded only when
  something is played), drag to move the window and Shift+drag to mark a clip. The timeline works from the keyboard
  (arrows, Enter, I and O, + and -). *Export a clip* shows the length, the recorded part, gaps and an estimated size
  of the range (marked, typed or taken from a programme) and downloads it as MPEG-TS; the format select appears once
  there is a second format. The tab also shows the state of the archive with its sync or mirror lag and, in a
  cluster, which nodes hold it, the catch-up addresses (operators) and *Delete recordings* (administrators). The
  recording group of the Overview keeps the state and the settings and links to the tab; the play addresses and the
  trimming moved there.
- Cluster: multiplexes are placed by the scheduler like streams. `multiplexes[].placement { group, priority,
  adapters, zone }` runs a multiplex as the job `mux:<id>` on one node of a group with the role `ingest`, chosen by
  its exact bitrate, the adapters a node must have (for example a modulator card) and the zone, and moves it when that
  node fails. A multiplex with a push output (`udp`, an `srt` caller) or a Simulcrypt-scrambled service is an
  exclusive job: its push outputs send through the cluster's gate (`mux:<id>/<output>`) only while its node holds the
  fence, so a partitioned or dead node stops before another node sends the same multicast; moves and drains are
  break-before-make. The node that runs it pulls the streams of its services from where they run (the ingest group
  of a placed stream, the transcode group of a rendition stream, the nodes of a stream kept elsewhere by
  `cluster.nodes`). Multiplex jobs appear in `GET /api/v1/cluster/jobs` (kind `mux`), `GET
  /api/v1/multiplexes/{id}/status` has a `cluster` block with the job, and the multiplex page of the dashboard says
  where it runs. A node whose `placement.adapters` card is gone reports the job failed, so it moves. `placement` is
  refused together with `cluster.nodes` and in a hot-standby pair. A multiplex named to one node by
  `multiplexes[].cluster.nodes` keeps running there as before: no job, not fenced. In a cluster a multiplex with a
  push output or a Simulcrypt-scrambled service needs `placement` or exactly one node in `cluster.nodes` (several
  nodes now point to `placement`; a scrambled service without a push output was not checked before).

- The archive as fMP4 (AD-68): DASH and HLS-fMP4 catch-up and an MP4 export, next to the TS forms and with the same
  names. Below `/dvr/{stream}/` (and the Flussonic alias): `index-{from}-{duration}.mpd` (static),
  `index-{from}-now.mpd`, `timeshift_abs-{from}.mpd` and `timeshift_rel-{seconds}.mpd` (dynamic) with the track files
  `{track}/init-{from_ms}.mp4` and `{track}/{start_ms}.m4s`; the HLS names with `.fmp4.m3u8` or
  `.m3u8?container=fmp4`, with their media playlists and track files below `{track}.hls/`; and
  `archive-{from}-{duration}.mp4` (fragmented; `?faststart=1` gives a progressive file with the `moov` first, built
  through a temporary file in the new `settings.dvr.export_tmp_dir`, default `<data_dir>/tmp`, at most 4 GiB of TS,
  16 GiB for all exports together, with free space checked first). Nothing extra is recorded: each archived segment
  is remuxed per request into one fragment per track, placed on a timeline that follows from its own PTS and
  wall-clock start, so a fragment has the same bytes on every node; caches of remuxed segments (64 MiB), period
  descriptions (16 MiB) and decoder configurations (48 MiB), and one remux per segment for concurrent requests keep
  the cost down, with remuxing off the stream workers. Periods start at gaps, discontinuities, timestamp jumps and
  decoder configuration changes; a manifest holds at most 64 (a closed range with more answers 413). Access, sessions
  and limits follow the TS forms (`dash` for the DASH forms, `hls` for the HLS-fMP4 forms, `http_ts` for the export);
  MPEG-2 video answers `unsupported codec`. The link relay and the cluster fallback relay the new forms by their
  canonical names and check relayed manifests against an allowlist. See
  [docs/dvr.md](docs/dvr.md#catch-up-over-dash-and-hls-fmp4-mp4-export).
- DRM and the archive: the DASH forms of the archive are encrypted with the `drm` of the stream's `dash` output, the
  HLS-fMP4 forms with that of its `hls` (fMP4) output, with 16-byte `cenc` IVs derived from the stream, the output and
  every sample's content, and exact keys of past key periods fetched on demand from a key source of their own (503
  while pending, the period left out when the provider has none, never another key). For a stream with a DRM output
  the clear forms of its archive (TS catch-up without `dvr.encryption`, timeshift and clip TS, the MP4 export and their
  relays) now answer 403 `drm_protected` unless the new `streams[].dvr.allow_clear` is set; validation warns about
  such an archive with neither. Live `cenc` IV counters now start below 2^63. See
  [docs/dvr.md](docs/dvr.md#drm-and-the-archive).
- A host tuning script, `packaging/tune.sh` (also on gammity.com/tune.sh and, from the next release, in the
  release archive and in the signed `SHA256SUMS`). `check` lists every setting with the value now, the recommended
  one and why (and runs `gammity doctor net` when gammity is installed); `apply` sets them; `install` keeps them
  after a reboot (`/etc/sysctl.d/91-gammity-tune.conf`, the unit `gammity-tune.service` that runs before
  `gammity.service`, and a `LimitNOFILE` drop-in); `uninstall` and `restore` put the exact previous values back from
  `/var/lib/gammity-tune/backup-<timestamp>`. It sets socket buffers (64 MiB maxima, `udp_mem` scaled to RAM),
  `netdev_max_backlog` and budget, `fq` and `bbr` when the modules exist, a loose `rp_filter` (`--rp-filter`), the
  IGMP version on request (`--igmp`), `nf_conntrack_max` when conntrack is loaded, file limits, the CPU governor and
  the NIC ring sizes, and with `--irq-affinity` the interrupts of NICs and DVB cards. Only settings that exist on the
  running kernel are touched; `--dry-run` shows what would be done. `scripts/tune-sandbox-test.sh` runs it against
  a fake `/proc` and `/sys` (`TUNE_SYSROOT`) in CI, together with shellcheck.
- Quick start documentation (`docs/quick-start/`): installing, the dashboard, a first stream, media addresses,
  updating, managing the service, backup and restore, hardware requirements and the system tune.
- Dashboard: DRM without editing JSON (Settings, DRM). The page lists the key providers of `drm.providers[]` with
  their type, state, last answer and counters (`GET /api/v1/drm/providers`), and a Test button per provider
  (`POST /api/v1/drm/providers/{id}/test`) that says whether a usable key and which systems came back; Save & test
  does the same for every saved provider. A form per type: a key server (CPIX or SPEKE, starting as BuyDRM with its
  own url), static keys, Widevine and PlayReady; secrets show as `***` and stay as they are unless typed over;
  timeouts, retries and the stale limit sit under More options. HLS (fMP4) and DASH outputs get an Encrypt with DRM
  block (provider, scheme, the systems that provider can give, key rotation) that names a wrong combination at once
  (an unknown provider, FairPlay without cbcs, ClearKey with a key server, HLS without fMP4 or with AES-128). An
  output that stopped because it has no key shows "No DRM key (fail closed)" with the reason. The key providers
  moved from Settings, Access (Advanced) to their own section.
- The balancer for clusters: a node with the `balancer` role answers any play path under `/lb/`
  (`/lb/hls/ch1/index.m3u8?token=...`, `/lb/play/ch1`, `/lb/dvr/ch1/...`, `/lb/live/u/p/1.ts`, WHEP, embed) with a
  `302` (`307` for a WHEP `POST`) to the same path and query on the `play_url` of a delivery node. It picks among the
  `deliver` nodes that are up, have the stream and are below `cluster.balancer.max_load` (default 0.85), prefers the
  zone of the client's network (`cluster.balancer.zones`) and, for archive requests, the nodes whose DVR ranges
  cover the time, and chooses by capacity-weighted rendezvous hashing so a viewer keeps landing on the same node. A
  node that is down, draining or over the mark is only used when no other node can serve; with none, this node
  serves the path or answers `503`. Redirect targets come only from configured `play_url`s. New
  `GET /api/v1/cluster/balancer` (weights, shares, counters, last decisions) and the metric
  `gammity_cluster_balancer_redirects_total{node,reason}`; see [docs/cluster.md](docs/cluster.md#the-balancer).

- Transcoding: copy one track type and custom ffmpeg options. In the dashboard every rendition has **Video:
  Transcode | Copy from source** and **Audio: Transcode | Copy from source** (the default audio and each mapped
  audio track too; copying hides the encoder fields), subtitles and data tracks are Copy or Drop, and a ladder
  that copies everything gets a hint (and a validation warning). Under Advanced: "Extra encoder options" (the
  existing `encoder_options`, checked while typing with the allowed pattern in the help text) and the new
  "Custom ffmpeg arguments". New `extra_args` on `video` and `audio`: separate ffmpeg arguments (never a shell
  string) placed after gammity's own options in the stream's position, so they can override encoder settings
  (`-bf 0`, `-tune zerolatency`, `-preset p4 -rc vbr` on NVENC). Only the tuning options of an allow-list are
  accepted, each with a fixed arity and a value rule per track type and encoder family, so no item can become an
  extra output or swallow gammity's next argument; the dashboard checks with the same table
  (`gammity schema --extra-args`) and lists the options that apply. `-x264-params`, `-x265-params`,
  `-svtav1-params` and `-flags` are merged key by key into gammity's own, so CBR signalling, interlacing and the
  closed GOP stay. Keyframe and timestamp options (`-g`, `-force_key_frames`, `-sc_threshold`, `-copyts`, bitstream
  filters, AD-36) are refused with a pointer to `gop_s`, as are file writers, preset files, devices, URLs and paths;
  at most 32 arguments of 256 printable ASCII bytes. An option the encoder lacks (an NVENC option when `hw: "auto"`
  falls back to the CPU) is left out with a note in the status. The effective command shows under "Counters and
  command" and in the transcoder status. See docs/transcoding.md, "Copy one track type, custom options".
- "Keep me signed in" for the dashboard: the sign-in page offers a checkbox that keeps the browser signed in for
  `auth.remember_days` (new, default 30, `0` turns it off; Settings, Access) after its last visit, also across a
  restart of gammity. The server keeps only SHA-256 hashes of the random tokens in `<data_dir>/auth/remember.json`
  (0600, atomic writes); every use rotates the token, and a reused old token signs the user out everywhere and is
  audited (`auth.remember_created`, `_used`, `_revoked`, `_reuse`). A remembered login counts as a login with the
  second factor it was made with, and ends with logout and with any change of the user. The user menu has
  Signed-in devices (sign out one browser or everywhere: `GET`/`DELETE /api/v1/auth/devices`,
  `DELETE /api/v1/auth/devices/{id}`); admins sign out every browser of a user from Users (`DELETE
  /api/v1/users/{name}/devices`). `GET /api/v1/auth/options` tells the sign-in page whether the option is on.
  Only requests of the dashboard itself exchange the cookie (not cross-site, cross-origin or navigations), the
  cookie is `__Host-` prefixed over HTTPS, and logins that still have to change their password or set up the
  second factor get none.
  Dashboard sessions now also end when the role, `enabled` or `allow` of their user changes, not only the
  password, the second factor or `must_change_password`.
- Transcode ladders on GPU nodes (task 15.8, AD-48): `transcoders[].placement` now places the ladder by what the
  nodes of the group really have. Every node reports its GPUs (sessions, memory, `degraded`, the encoders, decoders and
  filters that passed their test), the encoders and filters that work on its CPU and the cores its transcoders take
  (`capacity.gpus`, `capacity.transcode`, `usage.transcode`), and per transcode job what its worker holds
  (`jobs[].gpu`, `cpu_cores`, `gpu_degraded`). The scheduler counts the sessions and memory per GPU like the node's own
  GPU manager does, treats the encoders and filters a ladder needs as constraints (a ladder with `hevc_nvenc` never
  lands on a node without it), prefers a node where the whole ladder runs on GPUs and uses the CPU of a node only when
  no node has a GPU with room, counts what a running ladder holds instead of its estimate, places a ladder of a dead
  node again at once, and moves a ladder whose node reports a degraded GPU to a node where it fits on GPUs
  (`gpu_degraded`, not within 10 minutes of its last move, never by rebalancing). A transcode job is now reported
  `running` while its worker delivers.
- `GAMMITY_TRANSCODE_BACKEND=fake:<json>` replaces ffmpeg by echoing workers and fixed capabilities (a node with
  NVIDIA GPUs for the cluster tests).
- `cargo test -p gammity-transcode --test nvenc_real`: a real NVENC run (probe, a ladder on a chosen GPU, the spread
  over two GPUs), skipped without NVIDIA GPUs and ffmpeg NVENC unless `E2E_REQUIRE` names `nvenc`.

### Changed

- Performance: UDP inputs read their socket at most once per `settings.udp_read_ms` (new, default 10 ms, live) while
  data keeps coming, so the input, the stream and its outputs wake once per window instead of once per datagram.
  The kernel arrival time of every datagram (`SO_TIMESTAMPNS`) is kept, so the input PCR-jitter analysis does not
  change. A slow stream is read at once, and a read of more than 64 KiB does not hold the next one back. The window is
  shortened to what the socket's receive buffer holds at the stream's bitrate (warning once per input, counter
  `read_window_capped`) and capped at 20 ms. A UDP relay uses 30 to 45 % less CPU (bench harness on the Lima VM:
  100 streams 74 % to 45 %, 500 streams 281 % to 194 %, full delivery, no CC errors), at the price of up to 10 ms
  more latency and output bursts of up to one window for outputs without CBR (use `cbr_kbps` for set-top boxes and
  IRDs). `0` reads every datagram as it arrives.
- Performance: an HTTP-TS output reads the stream bus once for all its clients and hands them the stream in shared
  pieces of `settings.http_flush_ms` (new, default 20 ms, live): each client wakes and is written to once per window
  instead of once per 7-packet chunk. About 85 to 89 % less CPU for many clients (1000 clients of a 4.9 Mbit/s
  stream: 526 % to 63 %, `writev` calls 332 000 to 43 000 per second), clients get the stream up to 20 ms later
  (capped at 100 ms, shortened for streams that would fill half the stream bus). A client starts exactly at its
  join; the slow-consumer rule, the component filter, PSI first and the session counters are unchanged, and chunks
  the shared reader missed are counted but never close a client. `client_buffer_kb` is counted in bytes. `0`
  turns the shared reader off (each client reads the stream bus itself, as before).
- TCP zero-copy (`MSG_ZEROCOPY`) for HTTP-TS was evaluated and not adopted: after the fan-out, copying the payload
  is 3.7 % of the CPU at 1000 clients (`docs/decisions/tcp-zerocopy.md`).
- The bench harness's `http` scenario takes `--tools` like `udp`.

### Fixed

- Transcoding: a cold start of many hardware transcoders no longer ends in a restart loop. When gammity started,
  restarted or reloaded its config, every NVENC worker initialised CUDA at the same moment; none read its stdin for
  about 2 s, the stdin stall watchdog killed them and the whole herd restarted together after the same backoff. On
  the office build server (2x GTX 1080 Ti) 40 NVENC 1080p transcoders levelled off at 22 to 24 running channels
  whatever the number of GPUs, with the encoders 20 to 80 % busy. Now a worker that has not delivered yet is in a
  start grace (`settings.transcoding.start_grace_s`, default 30 s for hardware pipelines, 5 s on the CPU) during
  which the stdin stall, the output watchdog, the source-idle check and the socket accept timeout do not fire; its
  first output ends the grace. Starts are paced per device: at most `settings.transcoding.max_concurrent_starts`
  (default 4) workers per GPU are starting at once, 250 ms apart (on the CPU at least one per core); a waiting
  worker is `queued` with the reason. Restart delays are drawn between half of the backoff delay and all of it, so
  workers that failed together restart apart. See "Cold starts" in docs/transcoding.md.
- Values you write stay written. A setting written down in the config file (also one equal to its default, such as
  a pinned `settings.flush_ms: 5` or a new entry prefilled with the defaults) is kept through every change: `PUT
  /config`, the entity routes (`PUT`, `PATCH`, `POST`, `DELETE`), bulk edit, renames, restoring a version, user
  changes, the shared cluster config and the `gammity user` command. Before, the file was written back from the
  parsed config, which leaves out every value equal to its default, so pinning a default (task 18.7) was lost on
  the next save and its "changed default" finding never cleared. The file is now kept as the document you wrote:
  a change replaces, adds or removes only the keys it touches, key order included, and a save that changes nothing
  leaves the file byte for byte as it is. `GET /config` shows the file's own values. A change of a variant (an
  output's `type`, a tune's `system`) or of what an Astra-style URL stands for writes that entry in full, so no key
  of the old variant and no stale URL option (such as a `#passphrase=`) stays behind; bulk edit and the entity
  routes see URL options expanded into their fields, as the dashboard does. Should the document ever not load back
  to the changed config, the canonical form is written and the API answer, `GET /config` and the System page say
  so. In a cluster that shares config, pins in shared parts live on the controller: the documents it distributes
  carry the parsed values, a node that applies them takes that form in its shared parts, and a node that is not
  the controller refuses to write a default down in a shared part (`409 not_controller`); local parts keep their
  pins.
- A stream with an on-demand HLS or DASH output (`on_demand: true`) showed as degraded ("1 of 3 outputs not running") while nobody watched: an on-demand output that waits for viewers now counts as running.

- `ffmpeg` installed after gammity started is found without a restart: while it is missing, the preview outputs
  and the transcoders look for it again every 60 seconds, and `POST /transcoding/capabilities/refresh` does so at
  once. The preview decoder and the transcoder probe share one detection (`gammity_core::ffmpeg`).
- Cluster: placed streams (and placed multiplexes) no longer run on every node from the start until the first stage
  derivation. A node that runs nothing placed derives the empty overlay, which was no change, so it kept running the
  configured stream (inputs, tuner, processing; its push outputs stayed gated) until something else changed. The
  config that runs from the start is now the file config with the placement applied.
- The capability probe no longer refuses `hw: "nvenc"` on a machine whose CUDA kernel cache is empty: the first
  `scale_cuda` test compiles kernels for several seconds and timed out after 5 s; a timed-out CUDA test is repeated once
  with a longer timeout.
- `tests/hw_real.rs` picks a render node by its driver instead of the first `renderD*`, which on a host with an NVIDIA
  GPU is the NVIDIA node, and skips (or fails with `E2E_REQUIRE=vaapi`) when there is none.

- Hot-standby pair (`cluster.standby`, task 15.12): two nodes run every stream warm, and the outputs that must not
  exist twice (multicast/RTP, modulators, SRT callers, RTMP and HTTP push, HLS/DASH push, multiplex push outputs)
  send only on the active node, through the same per-flush send gate as the cluster fence (one atomic load per
  flush). The pair exchanges a signed heartbeat every 300 ms; at start a node waits `dead_after_ms` (default 1500)
  for its peer, both starting together elect by `priority` then node id, a node that cannot hear its peer becomes
  active only while a majority of its `witness` targets (`tcp://host:port` or an HTTP URL) answers (an isolated
  active node steps down), two actives after a partition resolve to the higher rank, and a returning node stays
  passive unless `preempt` (after `preempt_delay_ms`, default 30 s, with its gated streams on air; the active node
  hands over first and the other waits until its session outputs have stopped). `outputs[].standby` (`active_only`/`always`)
  overrides the default per output. Simulcrypt ECMG channels connect only on the active node (the ECMG link shows
  `standby` on the passive one); in a pair `cas[].fail: "open"` is not honoured (never clear on the passive node), and
  HTTP-TS and link pulls of Simulcrypt-scrambled streams answer `503 standby_passive` with `Retry-After` there. `POST /api/v1/cluster/standby/switch` moves the role by hand (demote, then promote;
  refused while the peer is down unless `force`, which then holds against down witnesses until the peer is heard), `GET /api/v1/cluster/standby` and `standby` in
  `GET /api/v1/cluster` show the pair, the alert events `standby_active` and `standby_passive` and the metrics
  `gammity_cluster_standby_active`, `_state`, `_peer_up` and `_transitions_total` report it.
  `gammity cluster status --exit-code` exits 0/3/4 for active/passive/undecided for a keepalived `vrrp_script`
  (`--token-file` reads the API token from a file); `packaging/keepalived.conf.example` moves a virtual address
  along (no VRRP in gammity, AD-57). `outputs[].source_address` on `udp` outputs binds the source address (for
  source-specific multicast from a pair's virtual address). See "The hot-standby pair" in docs/cluster.md.


## [0.5.0] - 2026-12-01

### Breaking

- Cluster configs (task 15.7): a multiplex with a push output (`udp`, an `srt` caller) must now name exactly one
  node in `multiplexes[].cluster.nodes`; a cluster config without it is refused by validation. Placed streams (with
  `placement`) no longer run on every node: only where the scheduler's table puts them.

### Added

- DRM key providers (task 16.4, AD-67): HLS (fMP4) and DASH outputs with `drm` take their keys from the key server of
  a DRM service. `drm.providers[]` gets the types `cpix` (CPIX 2.3 over HTTPS with the presets `speke` for SPEKE v2,
  `buydrm` for BuyDRM KeyOS with its `auth-token`, and plain `cpix`; token, basic or header authentication, a private
  CA and mutual TLS), `widevine` (the Widevine key API with AES-signed requests) and `playready` (keys from a key seed,
  with a PlayReady header written by gammity). Widevine and PlayReady `pssh` boxes, `ContentProtectionData` and key
  URIs come from the provider's answer; FairPlay is signalled in HLS with the provider's `skd://` URI,
  `KEYFORMAT="com.apple.streamingkeydelivery"` and its IV (`cbcs` only). Keys are fetched ahead of rotation, cached in
  memory only and shared by outputs with the same content id; a provider failure keeps the last key for at most
  `max_stale_s` (default 600 s), then the output publishes nothing and is `failed` until the provider answers again
  (fail closed, never clear). HTTPS via rustls only, no redirects, bounded answers, timeouts and retries. Credentials
  are secrets (`***` in the API, put back on save). `GET /api/v1/drm/providers` shows the state and last error of every
  provider and `POST /api/v1/drm/providers/{id}/test` asks one for a test key. ClearKey is now refused with keys of a
  DRM service. Key periods of key providers follow the wall clock (UTC seconds divided by `rotate_s`), so a restart
  never reuses an earlier key, and key ids depend on the scheme and `rotate_s` too; two streams with one content id at
  a provider are a validation error. Tested against fake key servers only; docs/drm.md has the BuyDRM setup the
  operator completes with a KeyOS account.
- External key server for AES-128 HLS (task 16.4): `encryption.keyserver` (`url` that answers the 16 key bytes of a key
  period, `publish` written as the `EXT-X-KEY` URI, token, headers, TLS, timeouts and stale limit). Keys are fetched
  ahead and kept in memory; without a key the output publishes nothing and is `failed` until the key server answers.
  See docs/hls.md.

- Catch-up from the node that has the range (task 15.11). When a catch-up request names a range this node's archive lacks
  and the DVR range table of another cluster node holds it, `cluster.dvr_fallback` decides: `redirect` (the default)
  answers `302` to that node's `play_url` with the same path and query plus `_r=1` (a request that carries the mark is
  never redirected again, and the target comes only from the configured `play_url`s), `proxy` plays the other node's
  playlists, segments, clips and thumbnails through the cluster link after this node's own access check (with every
  safeguard of the link's catch-up relay: re-rendered file names, hop counter, local headers, rewritten playlists,
  per-viewer limits, one source per growing playlist), and `off` keeps the old `404`. The lookup reads the range
  tables in memory and allows for their under-claimed open end, so catch-up up to the live edge is found too. A stream
  with `dvr: { "enabled": false }` is a delivery node: its M3U playlist offers catch-up, its programme lookups count the
  other nodes' ranges as recorded, and its requests go to the recording nodes; with a node gone the next holder serves.
  Outside a cluster nothing changes.

- Updating from the dashboard is easy to find and on by default. Settings, System now starts with an **Updates**
  block: the running version, the latest release with its notes, and the state of the dashboard updater with one
  next step: the command to run as root when the update helper is missing (`sudo gammity service install`, with a
  copy button), a switch "Allow updates from the dashboard" (saved through the review dialog) when it is off, or
  **Update to vX.Y.Z** with confirmation, step-by-step progress (requested, downloading, checking the signature,
  installing, restarting) and the result (done, rolled back, failed), reloading into the new version afterwards. The
  update pill in the top bar links there, and the dashboard never offers a downgrade. **`settings.update.api` now
  defaults to `true`** (it still needs the update helper on the host and an admin); set it to `false`, or use the
  switch, to turn updating from the dashboard off.
- Stage derivation: placed streams run where the scheduler puts them (task 15.7). Every node turns the shared
  config and its assignment table into its own streams: the node of `ingest:<id>` runs the inputs, processing and
  push outputs; every member of the deliver groups serves the viewer outputs, pulling the stream over the link from
  the node that ingests it (one `gammity` input from the ingest group, so a move switches provider without a
  restart); DVR replicas pull and record; a transcoder with `placement` runs with its rendition streams on its node.
  One node holding every role runs one local stream without a hop. The new `outputs[].stage` (`ingest` or
  `deliver`; default `ingest` for push outputs and previews) moves an output to the other stage. Placed streams and
  transcoders never run by default (also not before the first table): only what the table gives a node runs there.
  Exclusive jobs are safe on the wire: every push output of a placed stream sends through a gate that follows the
  node's fence and table at every flush and closes by itself when the fence ends (no timer or packet needed); a
  tuner or Simulcrypt job stops while its node is not fenced in. Nodes now report the jobs their data plane
  actually runs (a stopping job until it stopped), `fenced` only once nothing exclusive leaves the node, and
  `failed` (with a reason) for a job whose adapter has no device, which the scheduler then places elsewhere. A
  stream that waits to come back after a controller change keeps running with its gates closed, so viewers do not
  notice the change. `GET /api/v1/cluster/streams/{id}` shows the node per stage, state and bitrate per hop; the
  catalogue says the stage a node runs a stream as (`ingest`, `transcode`, `dvr`, `deliver`). See "Stage
  derivation" in [docs/cluster.md](docs/cluster.md#stage-derivation).
  - HLS and DASH outputs with `push` are push outputs (ingest stage, gated: no upload while the gate is closed, an
    upload in progress is abandoned when it closes); an RTMP output is a push output only in `push` mode.
  - The gate is checked where bytes leave: every UDP batch and pacer datagram, every modulator write, every frame of
    an HTTP push body, every chunk and socket write of SRT and RTMP. SRT callers, RTMP push and HTTP push connect only
    while the gate is open and end their session after 250 ms closed, so a waiting node never holds a second session.
  - Tuner and Simulcrypt jobs are released by stopping the stream: the node's stage loop looks at the fence every
    250 ms on the cluster clock, the stream stops (within 1 s) and its tuner read lingers up to 5 s in the source
    registry (the DVB adapter itself stays tuned as configured); the node reports the job meanwhile and the
    controller waits `fence_ms` + 10 s before it gives such a job of a silent node to another node.
  - DVR replicas (two or more) repair their archives from each other (`sync: { from: [<dvr group>], mode:
    "repair" }`, unless the stream sets `dvr.sync`).
  - In a cluster a multiplex with a `udp` or `srt` caller output must name exactly one node in the new
    `multiplexes[].cluster.nodes`; it runs there only (its outputs are not fenced: move it only while the old node is
    reachable, or stop it first).
  - The output list shows `gate_open` for gated outputs (dashboard: "Cluster: held, sends nothing").

- `gammity doctor net` (task 17.3): a read-only check of the host's network settings. It reads `/proc` and `/sys` (and
  the qdiscs over rtnetlink) without root and reports, per check, a severity, what it found, the recommended value, why
  it matters and the command that fixes it: `rmem_max`/`wmem_max`/`netdev_max_backlog`, packets dropped in the input
  queues and by the NICs, NIC queues against CPU cores, RPS/XPS, interrupt spread, `fq` or `etf` per interface (a
  warning when `-c <config>` has `settings.net.txtime` on), multicast route, `rp_filter`, IGMP version, CPU governor,
  clock source and the open-files limit. `--json` prints the report as JSON, `--strict` also fails on warnings; the exit
  code is 2 when a critical item fails. On other platforms every check is skipped. The guide to the checks, with the
  measurements of task 17.1, is "Tuning guide" in docs/perf.md. The same report over the API and in the dashboard
  (`GET /system/net`) is not part of this change.

- SRT between cluster nodes, by rule (task 15.13). `cluster.transport` (`http`, the default, or `srt`) and
  `cluster.transport_rules[]` choose the transport of every hop between two nodes: a rule names two sides of node ids,
  group ids or `zone:<name>` and covers the hops between them in both directions, with an optional `latency_ms` (and
  `cluster.srt_latency_ms` as the default). The most specific rule wins (node over group over zone, then the first),
  so lossy hops between sites run over SRT while hops inside a site stay on HTTP-TS. The cluster resolver hands the
  transport to the `gammity` input with the provider, an input's own `transport` still wins, a rule changed in the
  config restarts only the pulls whose transport it changed, and a node with SRT hops must have `link.srt_port`
  (validation). `GET /api/v1/link` shows per hop the transport, what decided it (`transport_rule`) and the
  round-trip time, loss and retransmissions. The SRT security properties of the link are unchanged (signed stream id,
  per-peer AES-256 passphrase from the cluster secret). See "Transport per hop" in docs/cluster.md.

- DVR replication between cluster nodes (task 15.10). `streams[].dvr.sync.from` also names the nodes and groups of the
  cluster (a group stands for its other members); the mirror and repair workers of the link copy from the node whose
  archive holds the most of the retention window, skip nodes that do not answer, and fall back to the next. Every node
  publishes a DVR range table (per stream the recorded ranges and how the node keeps them, generation-gated and
  bounded like a link descriptor) that the others fetch from `GET /cluster/v1/dvr/ranges`; the new
  `GET /api/v1/cluster/dvr` shows per stream and node the mode, provider, lag, holes and bytes behind, and the node
  status carries `dvr_lag_ms` for the topology view. The catalogue entry now says `has_dvr` for streams a node
  records. See "DVR replication between nodes" in docs/cluster.md.

- Common encryption of HLS (fMP4) and DASH outputs (task 16.3, AD-67): `drm: { "provider", "scheme", "systems",
  "rotate_s" }` on an output encrypts its CMAF segments with `cenc` (AES-128-CTR) or `cbcs` (AES-128-CBC, 1:9
  pattern), with keys from `drm.providers[]` of type `static` (key ids and keys in the config, keys shown as `***`,
  optional Widevine and PlayReady `pssh` data). Video is encrypted per NAL unit with the NAL and slice headers clear (the slice header measured
  bit-exact with the SPS/PPS; an unmeasurable one keeps a 1024-byte clear margin, counted), audio as whole samples; init segments carry `encv`/`enca` with `sinf`/`tenc` and `pssh`, every fragment and every
  LL-HLS chunk `senc`/`saiz`/`saio`. Key rotation by media time (`rotate_s`, a `seig` sample group and `pssh` per
  fragment; DASH then names no key in the manifest, HLS gets a new `EXT-X-KEY` and a per-key init segment behind a
  new `EXT-X-MAP`); a changed key provider restarts the outputs that use it. DASH manifests get `ContentProtection` (`mp4protection` with `cenc:default_KID`,
  ClearKey with `dashif:laurl`, Widevine, PlayReady), HLS playlists `EXT-X-KEY` and `EXT-X-SESSION-KEY` with
  `SAMPLE-AES-CTR`/`SAMPLE-AES` and the `KEYFORMAT` of each system. `settings.clearkey_licence` switches on a
  ClearKey licence endpoint for tests (`POST {path}/clearkey`, HLS `{path}/drm/{kid}.key`; loopback only unless
  `allow` says otherwise; only outputs that signal `clearkey`). Validation: `drm` with `encryption` or with TS
  segments, unknown providers, systems without `pssh` data and ABR ladder members with another `drm` are errors;
  outputs of a protected stream without `drm`, and the ClearKey endpoint without `http.trusted_proxies`, are
  warnings. Shaka Player in headless Chromium plays `cenc` DASH and `cbcs` HLS-fMP4 with ClearKey, also with
  rotating keys (opt-in test in `tests/drm-player`). See docs/drm.md.

- Capture input (task 18.2, AD-74): `type: "capture"` takes a V4L2 video device (USB webcam, HDMI-to-USB capture
  stick, PCIe card) and an optional ALSA audio device as the input of a stream, Linux only. An ffmpeg worker per input
  runs under the supervision of the transcoders (restart with backoff, watchdogs, process group, `max_processes`) with
  the same hardware encoders and GPU accounting, stamps both devices from the wall clock and keeps the audio on it
  (`aresample=async=1`); H.264 cameras are passed through. One device feeds one input (config check and a runtime lock
  that also sees a by-id symlink as the same device); a missing or busy device is the state `waiting_for_device`,
  looked for every second, so hot-plug works. `GET /api/v1/capture/devices` lists the devices (sysfs, `/dev/v4l`,
  ffmpeg's `-list_formats` and `-sources alsa`, no ioctl FFI), the stream detail (REST and WebSocket) shows the state,
  the negotiated format, dropped frames and the audio/video drift, and the dashboard has a **Capture device** tab in
  the source picker, device fields in the input's settings and the status on the input. The service unit and
  `gammity service install` add the `audio` group and `DeviceAllow` for Video4Linux and ALSA devices. See
  docs/capture.md. Not tested on real capture hardware.
- Mirror rules in a cluster (task 15.5). `link.mirrors[].from` also names the nodes and groups of the cluster, a
  stream that several nodes offer becomes one derived stream whose `gammity` input lists all of them (the cluster
  ranking picks the provider and fails over), and the new `link.mirrors[].nodes` scopes a rule to nodes or groups
  (default inside a cluster: the nodes with the role `deliver`; a node outside the scope ignores the rule and never
  reads its catalogues). `link.mirrors` is now part of the shared `"defaults"`, so one rule entered on the controller
  serves every edge; `link.peers`, `link.upstreams` and `link.srt_port` stay local. See "Mirror rules in a cluster" in
  docs/cluster.md.
- SRT as a transport of the gammity link (task 15L.11). Over a lossy path between sites a link pull can now run
  over SRT instead of HTTP-TS: set `link.srt_port` on the publisher, and `transport: "srt"` on a `gammity` input or
  on an upstream (`auto` stays HTTP-TS, an explicit `srt` is never silently HTTP: that provider fails and the
  next one, or a backup input, takes over). Every SRT caller is authorised in the handshake with the link key,
  before a byte moves: a signed stream id (peer, stream, time, nonce, HMAC; replays, expired ids, other keys,
  address and grant checked like HTTP, refused with an SRT reject code) and an AES-256 passphrase derived from the
  peer's key. The latency is the largest of the input's `latency_ms`, the new `link.upstreams[].srt_latency_ms` and
  what the publisher offers (200 ms by default); the descriptor offers `srt` only while the listener is
  configured; AES-256 is mandatory (a caller without the passphrase or with another key length is refused or closed before any data), and the nodes of a cluster pull over the same listener (`link.srt_port` on a node, `transport: "srt"` on a `gammity` input that names nodes). `GET /api/v1/link` shows the listener, and the round-trip time, loss and retransmissions of every
  SRT pull on both sides. See "SRT as a transport" and its threat model in docs/link.md.


- The gammity link in the dashboard (task 15L.12): a **Link** view on the Cluster page (tab Link) and in Settings,
  Link & cluster. Peers (state, streams, what they may read, their pulls with bit rate and **Disconnect**), upstreams
  (state in words with the reason of a failure, the clock hint, version, what the other server shares, the streams
  used), mirror rules with the number of streams they derive, the `gammity` inputs with their providers and the
  archives that come over the link with the mirror state and lag. Adding or changing a peer, upstream or rule opens a
  drawer with **Save** and **Save & test** and goes through the review dialog with the revision it was opened at (a
  409 reviews the change again). **Generate key** makes a key in the browser (32 random bytes), shown once and then
  handed over (peer id, key, address, link id, the entry to paste on the other server); keys stay write-only
  (the review shows "(new key)", the server only ever sends `***`). A stream's `gammity` input shows its link status,
  searches the catalogue of its upstreams for the stream and the upstreams for `from`; derived streams and parts are
  marked **from link**; the archive panel shows the catch-up mode, state and lag. WebSocket topic `link`
  (`link.snapshot`, `link.update`, latest wins). `GET /api/v1/link` upstream streams carry a `summary` (service,
  tracks, timing hints, and whether the guide, preview, catch-up and archive copy are shared). Walk-through in
  [docs/link.md](docs/link.md#the-link-in-the-dashboard).

- Cluster placement and the scheduler (task 15.6, AD-48/AD-49). `streams[].placement { ingest, deliver, dvr: { group,
  replicas }, priority, bitrate_mbps, zone }` and `transcoders[].placement { group, priority, cpu, zone }` name the
  groups (which must share the stage's role) where a stream's stages and a transcoder run; `cluster.scheduler.rebalance`
  is `manual` (default) or `auto`. The controller turns them into jobs (`ingest:<stream>`, `transcode:<id>`,
  `dvr:<stream>#<n>`) with a demand per resource and hard constraints (group, adapters, zone, replicas on different
  nodes; ingest jobs with a tuner, a push output or Simulcrypt are exclusive) and assigns them once a second with a
  pure, deterministic scheduler: adoption of the reported jobs at the start of a term, sticky placement, the most free
  capacity in the scarcest resource, priority order, failover of `down` nodes, drain (make-before-break,
  break-before-make for exclusive jobs), manual moves and guarded rebalancing; every job is assigned or pending with
  a reason. Nodes fetch the table when its generation moves, report the jobs they run in their status, and fence
  exclusive jobs: a node runs them only while it hears from a controller that sees it, and the controller re-places
  them only after `lease_ms` plus an explicit margin (`fence_ms`), so a partition never gives two senders; every controller
  change takes exclusive outputs off air for roughly 8 to 10 s. Drain is kept in `<data_dir>/cluster/drain.json`. API: `GET /cluster/jobs`,
  `POST /cluster/nodes/{id}/drain|undrain`, `POST /cluster/rebalance?preview=1`, `POST /cluster/jobs/{id}/move`;
  metrics `gammity_cluster_jobs` and `gammity_cluster_job_moves_total`; alert events `cluster_job_unplaced`,
  `cluster_job_moved` and `cluster_node_down`. Until stage derivation (task 15.7) the assignments do not yet change
  which streams a node runs. See docs/cluster.md.

- Cluster on the link (task 15.4): inside a cluster every node pulls any stream from the node that runs it over the
  gammity link, with no `link` section. Every other node is an implicit link peer (every stream, every share, keys
  derived from the cluster secret, both secrets during a rotation) answered on `cluster` listeners only, and an
  implicit upstream (`cluster.nodes[].url`, the cluster's TLS) whose descriptors are fetched when their generation in
  the node's catalogue moved (no watch loop between nodes). A `gammity` input may name nodes and groups in `from` and a
  `stage`; the cluster resolver ranks the nodes that are up and have the stream (stage filter, overloaded nodes last,
  sticky, least loaded first). Guide, preview and catch-up of the node follow through the existing derivation. The
  descriptor fills `state.stage`; `GET /api/v1/link` shows node upstreams (`cluster_node`) and per input
  `bitrate_bps` and `cluster_hop`. Validation refuses a name that is both an upstream and a node or group, this node
  in `from`, a `link.peers` entry with a node id and a cluster group with the id of a node. Nodes are not rate
  limited, share one grant, and follow a moved assignment generation of the cluster. A subscriber pauses and repeats
  a request the publisher refused as rate limited (signed `429` or `503 busy`) instead of reconnecting.
- `GET /api/v1/sources?kind=gammity&q=`: one searchable catalogue of the streams of the other cluster nodes and the
  link upstreams, with provider health, codecs and stage, without URLs or keys. The "Other gammity servers" tab of
  the new-stream wizard uses it (search, node or upstream, status, codecs; the transport of an upstream can be set to
  HTTP-TS, inside the cluster it is automatic). Cluster and link catalogue entries carry `codecs`.

- Fallback picture and video through the transcoder (task 13.12). A slate (`image` input) or a looping `file` as the
  last input of a transcoder's source stream now goes through the transcoder without changing the renditions: the
  feeder maps whatever the source carries onto a fixed track layout (the main input's PAT/PMT) by role (video by
  order, audio by language then order, subtitles, teletext, SCTE-35 and data by order), keeps the PIDs and
  continuity counters ffmpeg sees, drops tracks the layout has no place for and generates silence for audio tracks
  the fallback lacks (MP2 and AAC built in gammity, AC-3/E-AC-3 rendered once by ffmpeg). The worker is no longer
  restarted on a failover inside the source (before: twice per failover, and the renditions lost tracks while on
  the fallback); only a different video codec restarts it, with the same layout. The stream page has
  "Fallback: None / Picture / Video" under the inputs, and the validation warns about a non-rendition backup input
  on a rendition stream. `SourceView` has a new `primary` field.

- Softcam failover made visible and easier (task 16.14). The descrambling editor shows a **Primary softcam** and
  **Backup softcams** (searchable select, reorder by dragging or with the up and down buttons, the connection state
  of each softcam); the global default in Settings, DVB & CAS is the same editor, so channels that follow it share
  one primary and backups. The descrambling panel of an input says which softcam is in charge and, while a backup is,
  "using backup oscam-b since 21:40, primary: no answer" (new `failover` and `parallel` in the status of the input).
  New events `softcam_failover` and `softcam_recovered` in the stream's event log and as alert and webhook events;
  the old `cam_switch` event is replaced by them. New optional keys of `descramble.type = "cam"`: `mode` (`failover`
  or `parallel`: ask the first two connected softcams at once and use the first valid control word, within the
  per-connection `max_ecm_per_s` cap of each), `failover_after` (failures before a backup takes over, default 3) and
  `return_after_s` (seconds an earlier softcam must be healthy before it takes over again, default 30, at least 10).
  In parallel mode a request without control words gets one verdict when both softcams are done (an empty answer
  of either makes the channel wait, and a softcam is not asked again for an ECM it answered empty), a failing
  partner drops out of the pair whichever softcam it is, its time-outs count as `leg_timeouts` (no `cw_timeout`
  event while the other softcam answers), and the keys of the pair count as one source. The softcam events are also
  listed in `GET /streams/{id}/ecm`.

- DVR gap repair over the gammity link (task 15L.10). `streams[].dvr.sync.mode: "repair"` (no longer refused as "not
  available yet") records the stream and fills the holes of the archive from an upstream that shares `dvr_mirror`:
  shortly after the start and then every minute, the gaps of more than 2 s between two local extents (inside the
  retention, above the delete floor) are compared with the upstream's extents, and the upstream's whole segments that
  fit into a hole (at most 1 s of overlap on either side) are imported as new local extents flagged imported, under
  sequence numbers from the top of the block the recorder skipped at its restart (one left free before the data after
  the hole, so both joins are discontinuities). Imports reuse the mirror's verified, crash-safe placement (a crash
  leaves nothing or the whole extent; a half-filled hole is finished at the next pass, never duplicated), never touch
  a sealed local extent, share the bandwidth cap and the two transfers per upstream, retry a failed upstream soon and
  back off per hole after a refusal (1 min doubling to 1 h), and respect pause, disk pressure and removal. Until a
  hole is filled its catch-up is relayed from the upstream (the range fallback now also works in `repair` mode).
  `GET /streams/{id}/dvr` shows `sync.state`, `holes`, `pending`, `repaired` and `segments`; metric
  `gammity_dvr_repair_holes`. Readers ignore the gap flag of the first segment after an imported extent (the hole it
  marked is filled), so a repaired archive is one range again. A placement whose directory sync fails after its index
  is in place now enters the extent table (nothing can be placed beside it). The recorder now also reserves a
  sequence number per second of a pause while the stream is off air (not only at a restart), and that pause no longer
  stops a repair (a separate idle flag beside the operator's pause). Imports are numbered by time, so gaps left inside
  an import stay fillable from another upstream; holes without free numbers are reported as `unfillable` and never
  looked up; holes no upstream covers are looked up again after 5 min (doubling to 1 h). The copy floor is checked
  again at every placement (mirror too), and the mirror no longer plans extents that start below it. Imported segments
  must start with a TS sync byte, part files carry a hash of the upstream's records, and parts of waiting holes are
  kept. The link's extent list is read page by page when it is truncated, and a switch between `mirror` and `repair`
  waits for the old worker to stop.
- DVR mirror over the gammity link (task 15L.9). `streams[].dvr.sync.mode: "mirror"` keeps a byte-identical,
  crash-safe copy of an upstream's archive and serves catch-up from it like from a recorded archive (encryption,
  thumbnails and the programme list included), also while the upstream is down; no recorder runs for such a stream.
  The publisher offers the raw archive to peers with the `dvr_mirror` share: `GET /link/v1/streams/{id}/dvr/extents`
  (extent list with committed lengths, record counts and the SHA-256 of sealed extents) and ranged reads of
  `.../extents/{day}/{name}.idx|.ts` (committed bytes only, digits-only names, a 2 s long poll for index growth),
  read beside the recorder and signed like a stream. The mirror downloads missing sealed extents within the local
  retention into resumable part files, verifies them (checksum, record CRCs, lengths) and places them atomically,
  and follows the open extent as a live tail in the recorder's write order; it never rewrites a sealed local extent,
  takes over the next extent when the upstream rolls, switches provider on failure and reports `not_shared` (without
  relaying instead) when the share is missing. `settings.dvr.sync_mbps` caps the bandwidth (live), at most 2
  transfers run per upstream. `GET /streams/{id}/dvr` shows `sync.state`, `lag_s`, `bytes_behind` and the provider;
  metrics `gammity_dvr_sync_lag_seconds` and `gammity_dvr_sync_bytes_total`; the event `dvr_sync_lag` fires when a
  copy is more than 60 s behind. `mirror.dvr: "mirror"` on a `gammity` input derives the section. The extents API
  lives in `gammity-dvr` (`sync`), free of HTTP behind the `ExtentSource` trait. `GAMMITY_DVR_EXTENT_S` (with
  `GAMMITY_TEST=1`) is a test knob that shortens extents. A failed session resumes the open tail instead of
  wedging; refused downloads back off per extent (1 min doubling to 1 h); the publisher allows 4 reads and 4 long
  polls per peer (`429` beyond, waited out by the mirror); list checksums are cached and lists say when they are
  truncated; the mirror honours pause, disk pressure, removal and rename of its archive (state `paused`); a
  `DELETE ?before=` on a mirror sets a floor the backfill respects; an upstream of another recording is refused
  (`provider_incompatible`) instead of retried; part files are synced chunk by chunk; sealed identical copies are
  checked against the upstream checksum (`sync.diverged`); shutdown waits for the mirrors to seal their tails.
- DVR: catch-up by programme (task 10.5). `GET /streams/{id}/dvr/programmes` lists the programmes of the stream's
  guide channel that overlap a window, each with how much of it is recorded (`full`, `partial`, `none`) and the URLs
  to play it; `programme-{unix}.m3u8` and `.ts` below `/dvr/{stream}/` (and the Flussonic alias) redirect (302, query
  string kept) to the programme on air at that time, and answer 404 without a guide or a recording.
  `streams[].dvr.epg_padding_s` (default 0) widens the range on both sides. The M3U playlist adds `catchup`,
  `catchup-days` and `catchup-source` to streams with a DVR archive; streams without one are listed exactly as
  before. The guide is only read, never stored with the archive. `EpgStore::programmes_between` is the range query.
  A stream with `dvr.sync.mode: "proxy"` (no local archive) gets programme catch-up too: the ranges of its link
  upstreams count as recorded. A source now keeps the programmes that have already ended of the channels of streams
  with a DVR archive, for the retention of the archive (at most 14 days), across refreshes, so past programmes stay
  listed.

- Stable mode for unstable internet and CDN sources (task 13.13). `stable` on an `hls`, `http`, `srt` or `udp`
  input puts a delay buffer (`delay_s`, default 15 s) between the input and the stream: the output plays behind live
  at the rate of the source's PCR, so stalls, slow segments and short outages are absorbed; when the buffer runs dry
  it holds for up to `hold_s` before the normal failover takes over, and after an outage it skips forward at a
  keyframe only past `max_delay_s` (no speed-up). Continuity counters and timestamps stay continuous across
  reconnects, skips and discontinuities. Memory is bounded by `max_delay_s` times `max_bitrate_mbps`.
  `stable.redundant` merges other inputs of the stream with the same programme GOP by GOP: the first complete,
  clean GOP wins, so a loss on one source does not reach the output; sources with other timestamps serve as hot
  standby. HLS and HTTP inputs got `mirrors` (per-segment switching with health scoring), segment retries within the
  buffer budget, every A/AAAA address of a host, connection reuse, stuck playlist detection, a master playlist reload
  on 401/403/410 and (HLS, `abr: true`) an adaptive variant choice; HTTP-TS reconnects within 100 ms in stable mode.
  The stream page shows a status line per input, the API `inputs[].stable` and `inputs[].fetch`, Prometheus
  `gammity_input_stable_*`, `gammity_input_fetch_*` and `gammity_input_mirror_*`, and the events `input_stalled`,
  `mirror_down` and `buffer_underrun`. `stable.refill` (`half`/`full`) sets how far the buffer refills after
  it ran dry; `cache_buster` (HLS, off by default) adds a query parameter to a stuck playlist URL without a query.
  Sources without a usable PCR, with a misplaced PCR or with a changed PMT are handled within the memory bound.
  See `docs/inputs.md`, "Unstable internet sources".

- Bulk edit of streams (task 18.3). `POST /bulk/streams` (and `/plan`) takes the action `edit` with a list of
  operations (`set` and `unset` of a schema-checked dotted path on the stream or on the inputs or outputs a `match`
  selects, `add` of an output or input from a template, `remove`), with per-stream placeholders (`{stream.id}`,
  `{stream.name}`, `{n}`, `{5000+n}`) so a bulk add of UDP outputs gives every stream its own port. It is one config
  change with all-or-nothing validation (a value invalid for one stream refuses everything and names the stream),
  clash detection (the same UDP destination, SRT port or URL path twice is 409 `output_clash`), operations that find
  nothing reported as `skipped` in the plan (or refused with `on_missing: "error"`), and no copying of secrets. The
  Streams page gets **Edit...** in the bulk bar: a bulk editor (Outputs, Inputs & CAS, Processing, EPG, Access, DVR,
  Metadata) that shows the common value or "mixed" of every setting, changes only what you touch, can set
  descrambling to "Follow global setting", and reviews one collapsed diff per stream with the server's plan.
  See [docs/api.md](docs/api.md#bulk-actions) and [docs/dashboard.md](docs/dashboard.md).

- Catch-up over the gammity link (task 15L.8). The publisher answers `GET /link/v1/streams/{id}/dvr/<file>` for
  every catch-up file (playlists, segments, timeshift, clip export, `recording_status.json`, thumbnails) to peers
  with the `dvr` share, through the normal archive code in a peer mode: no play policy, no viewer session, never
  encrypted, no key route, the limits counted per peer. The subscriber gets `streams[].dvr.sync { from, mode }`;
  `mode: "proxy"` relays what the local archive lacks (everything with `enabled: false`, only the missing ranges
  when the stream records too) after the local policy, limits and session, sending the upstream nothing of the
  viewer's request but the re-rendered file name, `Range` and `If-None-Match`, with a hop counter
  (`X-Gammity-Link-Hops`, at most 4) and bounded memory (64 KiB pieces at the viewer's pace, slow consumers
  dropped). A stream with a `gammity` input derives `{ enabled: false, sync: { mode: "proxy" } }` when its upstream
  shares catch-up (`mirror.dvr`, default `proxy`); `recording_status.json` and `GET /streams/{id}/dvr` (new `sync`
  and `remote_ranges`) merge the upstreams' ranges, and a relaying stream is offered on to the next server.
  `mirror` and `repair` validate and are refused as not available yet; `encryption` with `proxy` is refused.

- API: test, probe and helper endpoints for the dashboard redesign (task 18.5, B1). "Save & test" for softcams,
  EPG sources, access backends, link peers and upstreams and monitoring exporters
  (`POST /softcams/test`, `/epg/sources/test`, `/auth/backends/test`, `/link/peers/test`, `/link/upstreams/test`,
  `/monitoring/test`), a probe of an input (`POST /inputs/probe`: connect, bit rate, PIDs with codecs, scrambling; a DVB
  input reports its adapter and is never tuned) and a connection test of push outputs (`POST /outputs/test`). They test the
  entry of the request body, resolve a `***` to the stored secret of the entry with the same id, never persist anything,
  and are admin-only and rate limited. Also `GET /streams/{id}/capture` (a `.ts` download of a stream or one of its
  inputs: at most 60 s and 128 MiB, one per stream), `GET /streams/{id}/ecm` (the ECM and softcam view of a stream with
  its latest descrambling events), `GET /suggest/multicast` (the next free multicast group) and `GET /system/interfaces`.
  See [docs/api.md](docs/api.md#tests-and-probes).

- Dashboard: Transcoders (task 13.11). A Transcoders page under Streams with the live list (state, hardware and
  device, decoder, software hops, fps, speed, restarts, last error, renditions with their readers), a page per
  transcoder (status, settings grouped as global, video, audio, overlays and advanced with the codec and hardware
  options flagged by the capability probe, logo upload with a position preview, live burned-in text, ffmpeg log,
  restart), a profiles editor with "apply to streams", a "Create ladder" helper (transcoder, rendition streams,
  HLS/DASH outputs and `variants` in one reviewed change), a capabilities panel with refresh, and a GPU panel on
  System. The Input form offers the Transcoder rendition type and the HLS and DASH forms the `variants` list.

- Default account, forced password change and optional two-factor authentication (task 18.4). A config without users
  gets the account `admin` / `gammity` at the first start of `gammity run`, written to the config file with
  `must_change_password: true` (a read-only config gets none: the new password could not be stored; see
  `docs/operations.md`, "First start"). A flagged session may only read `GET /auth/me`, change its password and log
  out (403 `password_change_required` otherwise, the dashboard shows a "Set a new password" page); every start warns
  and the dashboard shows a banner while an account still has the password `gammity`. A password a user chooses
  needs 12 characters and must not be `gammity`, `admin`, the user name or the current one. Optional TOTP per user
  (RFC 6238, SHA-1, 6 digits, 30 s, one step of drift): set up under the user menu with a QR code (rendered by the
  server as SVG) and the secret, confirmed with a code, ten one-time recovery codes shown once and stored as SHA-256;
  the login takes the code in the same request (`code`, 401 `two_factor_required` / `invalid_code`), a used code is
  refused within its window, wrong codes share the login rate limit, a used recovery code is removed from the
  config. `auth.require_2fa: false | "admins" | "all"`; admins reset another user's 2FA (`POST
  /users/{name}/2fa/reset`). Secrets and recovery code hashes are `***` in every config view. CLI for lock-outs:
  `gammity user reset-password <name>` (a temporary password, printed once) and `gammity user reset-2fa <name>`.
  `must_change_password` is also settable when an admin creates a user or sets a password. The default password
  is only accepted from local networks. Sessions end when the password, the second factor or the forced change of
  their user changes (the session that made the change stays). After 10 wrong codes in a row an account's codes
  are refused for 5 minutes; in-session password checks are rate limited; IPv6 clients count per /64 for the
  login limit. Turning 2FA off needs a code; a config restore keeps the current credentials of existing users (a
  restored user that was deleted must change its password). The session that changes its own credentials gets a
  new cookie and CSRF token; a locked account answers like a wrong password. See `docs/api.md`
  (Authentication).

- Shared configuration through the controller (task 15.3, AD-55 with per-group sync): `cluster.sync` and
  `cluster.groups[].sync` (`{ "share": [...], "exclude": [...] }`) choose what the nodes share, by section
  (`auth`, `softcam`, ...), part (`epg.sources`, `settings.failover`, `link.mirrors`), list entries (`streams:tag=news`,
  `streams:id=npo-*`), `<section>:none` or `defaults`; everything else stays local, and without `sync` nothing is
  shared. A group's `sync` wins for its members per section; a node in several groups gets all their parts, and two
  groups sharing the same part for one node is a validation error. Only the controller accepts changes of shared
  parts (other nodes answer `409 not_controller` with the controller's `id`, `api_url` (new
  `cluster.nodes[].api_url`) and `url`); it stores each revision `(term, seq)` on a majority of the candidates in two
  steps (put, commit; `<data_dir>/cluster/shared*.json`, `0600`) before it writes its own file and answers
  (`503 shared_write_failed` / `shared_write_unknown` otherwise), and a new controller adopts the newest committed
  revision of a majority before it accepts changes, so an acknowledged change survives a controller change. Every node
  fetches a new revision (sealed with the cluster secret), writes the shared parts over its own config, validates and
  applies it as a config version with source `cluster` and an audit record `cluster:<controller>`; a node on which
  the result does not validate keeps its last good config and reports `config_out_of_sync` (status, alert event
  `cluster_config_out_of_sync`, metric `gammity_cluster_config_out_of_sync`). Candidates store only for a candidate with the same candidate list, in a
  term they know, and one node per term; a change committed but not written on the controller answers
  `503 shared_committed_local_failed`, and a controller that refuses the newest state takes a change that fixes it
  (`422 shared_base_refused` otherwise). A restore on the controller restores
  shared parts cluster-wide, elsewhere only local parts (`plan.cluster` says which). `streams[].cluster.nodes` limits
  a stream to named nodes. `GET /api/v1/cluster/shared` shows the state; the dashboard follows `not_controller`,
  marks cluster versions and has a Cluster page with the shared parts per group. Property tests for overlay and
  extract, a deterministic simulation of writes through controller failovers, and multi-node tests. See
  `docs/cluster.md` (Shared configuration).

- Component filters (task 15L.13): which components travel down the chain, by type instead of PID, so a filter keeps
  working when the provider moves a component. `filter: { "drop": [...] }` or `{ "keep": [...] }` on every output
  that carries a transport stream (udp/RTP, srt, http_ts, hls, dash, rtmp, icecast, http_push, modulator, link), on
  `link.peers[]` (every stream the peer pulls; a pull gets the `link` output's filter and the peer's together, a drop
  always wins), on the `gammity` input and on mirror rules (the subscriber refuses components), and
  `streams[].cluster.filter` as the hook of intra-cluster replication (task 15.x; falls back to the `link` output's
  filter). One vocabulary: `video`, `audio`, `audio:<lang>`, `audio#<n>`, `subtitle[:<lang>]`, `teletext`, `scte35`,
  `data` (also new as a PID selector), `codec:<name>`, `eit`, `eit_pf`, `eit_schedule`, `sdt`, `nit`, `tdt`, `tot`,
  `ca`. The PSI stays consistent: removed streams leave the PMT (with the `CUEI` registration when the last SCTE-35
  stream goes, CA descriptors with `ca`), the SDT clears its EIT flags, a removed NIT leaves the PAT, EIT and time
  tables are filtered per section, a PCR on a removed stream stays as adaptation-only packets, rewritten tables get a
  new version and CRC. The link descriptor tells the subscriber what it gets (`filter.rules`,
  `filter.removed_tables`, filtered `service.tracks`, `epg.eit_in_ts`/`tot_in_ts`), and a filter change ends the
  affected pulls (`filter_changed`) and moves the generation for that peer, so a subscriber's mirrored guide starts
  or stops generating EIT accordingly (also when its own input filter refuses EIT). The filter applies to the live TS
  only; a filter next to a shared archive (`dvr`, `dvr_mirror`) is warned about. A pre-shaped multiplex UDP output
  never adopts a predecessor whose filter differs. Validation: `keep` with `drop` and a filter on a `preview` are errors, an unknown
  component does not load, removing the video is a warning. Dashboard: a "Forward downstream" panel on the Outputs tab
  per component kind, output, the cluster and link peer, with the effective result per peer. See `docs/outputs.md`
  (Component filters), `docs/link.md` and `docs/cluster.md`.
- Mirrored guide over the gammity link (task 15L.6, AD-72 point 7): the EPG of a linked stream is available on the
  subscriber without configuring anything. The publisher serves `GET /link/v1/epg.xml.gz`, the XMLTV of the
  streams a peer may see with the `epg` share (channel id = stream id, built with the export builder, cached per
  distinct channel set with at most 16 documents, rebuilt at most once a minute, `ETag`/`If-None-Match`, signed over
  `streaming`); descriptors and the watch carry the guide revision and `epg.eit_in_ts`/`tot_in_ts`. For every stream
  with a `gammity` input (or from a mirror rule) whose upstream has a guide, `mirror.epg` on and no `epg` of its own,
  the effective config gets one EPG source `_link_<upstream>` per upstream (new `link` field of an EPG source,
  derived only; the document is fetched through the signed link and verified before it reaches the XMLTV parser,
  which keeps its limits) and an `epg` section for the stream; the source refreshes when the guide at the upstream
  moved and at `refresh_s`. An `epg` section with `present_following` and `schedule` both `false` now generates no EIT
  and leaves the EIT of the input alone (it used to drop it), which is what a stream gets when its upstream already
  carries EIT: the EIT is never generated twice. See `docs/link.md` (The guide) and `docs/epg.md`.
- Mirrored preview over the gammity link (task 15L.7, AD-72 point 7): the picture of a linked stream is available on
  the subscriber without ffmpeg and without configuring anything. The publisher serves
  `GET /link/v1/streams/{id}/preview.jpg` (the picture of the stream's first enabled preview output, in `on_demand`
  mode made as for a viewer; a JPEG of at most 2 MiB signed over its body, `ETag`/`304`, `Cache-Control: no-store`,
  `preview` share) and the descriptor's `preview` block says how often it changes. A preview output has a new
  `source`: `decode` (default, ffmpeg) or `link`, which relays the picture of the stream's `gammity` upstream when a
  viewer or the dashboard asks (conditional request after the upstream's `interval_s`, at least 2 s; one request for any
  number of viewers; the last picture is served stale for up to five intervals while the upstream fails, then
  `preview_unavailable`; a body that is not a JPEG is refused; no polling and no ffmpeg; `mode`, `width` and `quality`
  are ignored, with a validation warning when set; a `gammity` input is required). For every stream with a `gammity`
  input (or from a mirror rule) whose upstream has a preview, `mirror.preview` on and no preview output of its own, the
  effective config gets `{ "type": "preview", "id": "preview", "source": "link" }`, and loses it again when the upstream
  switches its preview off; nothing restarts. See `docs/link.md` (The preview) and `docs/api.md` (Previews).
- Ids in the dashboard forms: a new entry of a list (softcams, CA systems, EPG sources, streams, multiplexes,
  adapters, ...) starts with a unique id (`newcamd-1`, `stream-1`) that follows the slug of its name until the id is
  edited by hand. Ids stay editable after creation: renaming one rewrites every reference to it in the same reviewed
  change (`gammity_config::rename_id`: softcam ids in `descramble`, adapter ids in `dvb` inputs and EIT sources,
  backend ids in `play.backend`, EPG sources, multiplexes, streams, transcoders, link peers and upstreams, ...).
  New API: `POST /config/rename-id` (rewrites a candidate config, writes nothing) and `POST /adapters/{id}/rename`,
  `POST /multiplexes/{id}/rename` (and `?action=rename` on their plan routes), next to the existing stream rename.
- `descramble` of type `cam` as the default of an adapter, and a global default `descramble` at the top of the config
  (`biss`, `biss_e`, `cam`, `ci` for `dvb` inputs only). The chain is input, adapter, global; `{ "type": "none" }`
  ends it. The status of an input shows `source` and `inherited_from`; the dashboard selector offers "Follow ..."
  with the source and value, "None" and the types, and never offers a type validation refuses at that place.
- Newcamd `des_key` is optional: without it the standard key `01 02 ... 14` is used (docs/cas.md). The type of a
  softcam defaults to `newcamd`.

- ABR ladders (AD-36, task 13.9): an HLS or DASH output lists the streams of other renditions of its transcoder as
  `variants` and becomes one URL for the whole ladder: a multivariant HLS playlist (TS or fMP4; measured
  `BANDWIDTH`/`AVERAGE-BANDWIDTH`, `CODECS`, `RESOLUTION`, `FRAME-RATE`, high to low; fMP4 audio renditions of the
  first member; low-latency rendition reports; AES-128 per variant) or a DASH manifest with one aligned video
  adaptation set. Member files are served below `{path}/v/{stream}/` with the ladder output's access check and
  session. Outputs of streams fed by a transcoder cut in grid mode (the first keyframe of each `segment_s` cell of
  the PTS timeline) and share a `SegmentSync` per transcoder, so equal segments get equal sequence numbers,
  durations and program date times, and in fMP4/DASH the same decode times; a worker restart starts a new epoch
  (the manager flags the first PCR of a new worker). Variants that are down are left out until they are back.
  Validation of `variants` (same type and container, same transcoder for DASH, same `segment_s`, a warning for an
  unaligned HLS variant) and no `open_gop` for a ladder's transcoder. See `docs/transcoding.md` (Adaptive bitrate)
  and `docs/hls.md`.
- The effective config and mirror rules of the gammity link (task 15L.5, AD-72 points 7 and 8): the server now runs
  `config file + derived overlay`, where the overlay is a pure function of the config and the link state, applied
  through the normal diff and apply path (a change starts or stops only what it changes; a derived output of a
  running stream restarts neither the stream nor its input). `link.mirrors[]` (`id`, `from`, `include`/`exclude` by
  ids, categories, tags and packages, `on_demand` or `false`, `outputs` without addresses or paths, `play`, `dvr`,
  `mirror`, `enabled`) derives one stream per matching catalogue entry of the named upstreams, with one `gammity`
  input over every upstream that offers it; the catalogue is followed by generation, a play request for an unknown
  path reads it again first (at most once a second), and a stream that left it is stopped after 10 s. A configured
  stream with a `gammity` input takes over the upstream's metadata for the fields it leaves unset. Derived streams
  and parts are marked in `GET /streams` (`origin`, `derived`), shown read-only in the dashboard, refused with
  `409 derived_stream` by every stream mutation, and never reach the config file, `GET`/`PUT /config`, the config
  versions or the audit log; `GET /link` shows `mirrors` and `derived_warnings`. Without mirror rules, `gammity`
  inputs or a `cluster` section the effective config is the config file itself. Template outputs cannot have a
  `path`, a `push` or the type `link`; a derived stream or output whose play path is already served is left out
  with a warning; package names are taken over only with `mirror.packages: true` (new, default off) and the
  upstream's `packages` share; a changed upstream entry (key rotation) keeps its catalogue, so derived streams keep
  running.
- Software transcoding matrix (task 13.8): `tests/e2e/tests/transcode_matrix.rs` runs ffmpeg-generated sources
  (progressive 25, 50 and 29.97 fps, 50i and 29.97i in both field orders, anamorphic SD, MPEG-2, H.264 and HEVC,
  AAC, AC-3 and MP2, teletext, DVB subtitles and SCTE-35) through the real binary and the libx264 and libx265
  paths and measures what comes out: size, exact frame rate, field order, aspect ratio, GOP length, bitrate,
  audio codec, channels and loudness, PIDs and languages, continuity (own analyzer and TSDuck), and A/V sync
  between picture and sound with the drift between captures (`GAMMITY_TRANSCODE_LONG=1` takes them after 5 and
  30 minutes). `scripts/transcode-density.sh` measures the CPU per rendition; docs/perf.md has the density on
  an Apple M5 Max arm64 VM (14 vCPUs): about 2.5 renditions per core at 720p and 1.5 at 1080p with libx264
  `veryfast`. See docs/testing.md.

### Fixed

- A stream whose input stopped sending stayed "on air" in the dashboard and the API, with the last bit rate
  frozen, when it was restarted (for example by a config change) while the input delivered nothing: the new
  pipeline inherited the previous "on air" and its output analyzer never closed a window without packets. A
  new pipeline now starts off air, and the output analyzer wakes the stream when its window is due, so a
  silent input is shown off air.

- Softcam ECM storm: a program with several ECM channels for the card's CAID (seen with Irdeto, where several ChIDs
  share one ECM PID) of which the card is subscribed to one made gammity send every repetition of the unsubscribed
  channels' ECMs to the softcam again (about 16 requests per second to an OSCam reader that production shares), and a
  softcam that answered every ECM empty was asked in a tight loop. Empty answers were not remembered, the next ECM
  candidate was asked at once after each empty answer, failed requests were retried at once, and an ECM that could
  not be asked was asked again every 250 ms. Now an ECM is asked once per content per channel (a channel is an ECM
  PID, or an Irdeto ChID on it); an ECM already answered, with or without control words, in flight or waiting is not
  sent again while it is current; the channel that returns control words is kept and is the only one asked; a channel
  that fails while another may deliver is left alone for 60 s, otherwise it backs off 1, 2, 4 .. 10 s (reset by an
  answer with control words); the channel in charge gets one retry after a passing empty answer; only inputs on air
  ask, and an ECM that timed out is retried for at most 30 s. Empty answers on unsubscribed channels are no softcam
  failures (so two softcams that lack the same channels no longer bench each other), and only channels of a CAID a
  softcam accepts count as alternatives. A timeout still fails over to the next softcam of `cams` after three in a
  row; what the channels learned is kept per softcam. A new softcam setting `max_ecm_per_s` (default 50, 1..1000)
  caps the requests of one connection; requests beyond it wait (new ECMs of working channels first), and a full
  queue no longer pushes out older requests. A connection that is closed answers every request it holds.
  The softcam status, the input's descrambling status and the metrics
  (`gammity_softcam_ecm_not_sent_total{reason="deduped"|"suppressed"|"capped"}`) count the ECMs that were not sent;
  the input's status says why it has no control words (`not_found`, `timeout`, `connection_lost`, `rejected`,
  `no_softcam`) and the dashboard shows it. The log has one warning when an input loses its control words, a summary
  every five minutes while it lasts, and one line when they are back, instead of a warning per request.
- The shipped systemd unit could not open DVB adapters: `ProtectClock=` and `ProtectKernelLogs=` turn on a device
  allow list, so opening `/dev/dvb/adapterN/frontend0` failed with `Operation not permitted`. The unit now has
  `DeviceAllow=char-DVB rw`. Existing installs: add that line to `/etc/systemd/system/gammity.service` (or a drop-in)
  and run `systemctl daemon-reload && systemctl restart gammity`. Found on real TBS 6209/6216 cards.
- A new softcam showed "newcamd" in the Type select while the form said the type is required: a select of a
  required setting without a default now starts on an empty "Choose..." option instead of showing the first option.
- Renaming an entry that has redacted secrets (`***`) no longer fails with "there is none at this place": the client
  names the rename (`renames` of `PUT /config`, `POST /config/plan` and `POST /config/validate`), and the
  placeholders are restored from the entry it was. Entries are never matched by position after an id change, and an
  `id` that matches nothing does not fall through to the `name`, so a new entry cannot take the secrets of a stored
  one. `POST /config/rename-id` answers the running config redacted.
- The global default `descramble` only reaches inputs that read a raw source and have a `descramble` setting (`udp`,
  `http`, `hls`, `srt`, `rtsp`, `file`, `dvb`), not `stream`, `rtmp`, `image`, `transcode` or `gammity` inputs.

- A copied SCTE-35 track of a transcoded rendition now has stream type `0x86`, the `CUEI` registration in the
  program info and its cues as sections in the packets. ffmpeg's MPEG-TS muxer wrote the track as a private PES
  stream (type `0x06`, the sections wrapped in PES packets), so the cues were invisible to everything that looks
  for SCTE-35: HLS and DASH ad markers, `split_at_cues`, the SCTE-35 monitor and API, downstream splicers and
  TSDuck. The transcoder now rewrites the PMT of the rendition (CRC recomputed, version bumped only when the
  content changes) and unwraps the PES packets of the SCTE-35 PIDs the command builder keeps from the source (never
  a guess by stream type: teletext and DVB subtitles are private PES too). Not applied when the source tracks are
  not known (the output PID is not either).
- Cues of a transcoded stream now follow a timeline fold. The `TimelineRewriter` in front of ffmpeg shifts PCR, PTS
  and DTS by its offset when it folds a jump (a looping source, a restarted encoder), but left the splice times of
  SCTE-35 sections alone, so after a fold ads would splice at the wrong moment. The rewriter now adds its offset to the
  `pts_adjustment` of the sections on the source's SCTE-35 PIDs (modulo 2^33, also for encrypted sections, over
  several packets and several to a packet) and recomputes the `CRC_32`. The cues are still not shifted by the encoding
  delay of the video.
- A viewer that joined a running HTTP-TS output (and a transcoder fed from a stream) started with the cached PAT and
  PMT carrying the continuity counters they had when they were last published, followed by the live packets of the
  same PIDs: a counter jump on every PSI PID at join, counted as an error by analyzers and receivers. The stream now
  records the counter the next PAT/PMT packet will carry and re-stamps the cached packets so they lead straight into
  the live ones; a joined stream is continuity-clean from its first byte.

### Removed

- The anonymous localhost administrator: without users the API used to treat every localhost client as an admin.
  Every API request now needs a login or an API token; while a config has no users at all, the API and the
  dashboard additionally stay localhost-only with the DNS-rebinding `Host` check. The last user cannot be deleted
  any more (409 `last_admin`). `gammity cluster status` needs `--token` (or `GAMMITY_TOKEN`) on localhost too.
- Access control is now only the IP allow list, a `static` backend (tokens and users) and an `http` backend. A config
  that still uses a removed feature is refused when it is loaded, with an error that names the path and the
  replacement (`docs/auth-backend.md`, "Removed features"). The dashboard forms follow.
- Packages (subscription groups): `streams[].packages`, the top-level `packages[]`, the `packages` map of a static
  backend and `packages` on its tokens and users, the `packages` link share, the `packages` selector of the gammity link
  and `mirror.packages`, `GET /packages`, the package filter and grouping of the session statistics (and the `packages`
  column of the CSV), and the `packages` field and `X-Gammity-Packages` header sent to backends. A token or user lists
  the stream ids it may open in `streams`; an HTTP backend decides per request. The Astra import converts a user with
  packages to an entry of a `static` backend with the packages expanded to stream ids.
- The Ministra, Smarty and IPTVPORTAL middleware backends. Use an `http` backend: `200` admits, a `4xx` refuses.
- Signed tokens: `require: "token"`, `token_secret`, `token_ttl_s`, `token_format` (`gammity`,
  `md5_secret_path_expiry`, `nginx_secure_link_md5`, `flussonic_sha1`), `token_bind_ip`, the `gammity token sign` command
  and the `signed`, `expires`, `ip` and `ttl_s` of `POST /streams/{id}/dvr/urls`. A static `?token=` still travels on
  HLS and DASH segment URIs and playlist entries.
- Country rules and GeoIP: `countries` of a policy, `settings.geoip`, `GET /geoip`, the `country` field of sessions,
  session records, the statistics (filter, grouping and CSV column), the dashboard and the requests to HTTP backends
  (and the `X-Gammity-Country` header), and the `maxminddb` dependency.
- The promo redirect (`promo`), revoked tokens (`auth.token_deny`) and the IP `deny` list; only allow lists remain.

### Changed

- HTTP access backend: `200` admits and any `4xx` refuses; the client gets `401`, `403`, `404` or `429` as sent and a
  `403` for every other `4xx`. A `5xx`, a redirect, any other `2xx`, a transport error and a timeout follow `on_error`
  (`deny` by default). A `4xx` always refuses, whatever `allow` in the JSON body says.
- `POST /streams/{id}/dvr/urls` no longer takes `ip` and `ttl_s` (there are no signed URLs): a client that still sends
  them gets `400`, and the answer has no `signed` and `expires`.
- `allow` lists (policies, dashboard users, link peers) take single addresses, CIDR networks and ranges
  (`10.0.0.5-10.0.0.20`, IPv4 and IPv6); a range is validated (same family, start not above end).
- Every refused client is logged at `warn` with the backend, stream, output, protocol, address, user agent, the backend's
  HTTP status (or `error` or `timeout`), the reason and whether the answer was cached, never with a credential;
  identical refusals are logged once per 30 seconds per client. This covers the allow list, `require`, static and HTTP
  backends and `on_error`.

## [0.4.0] - 2026-11-30

### Added

- Cluster controller election (AD-44): the nodes with the `controller` role (1, 3 or 5) elect one controller by
  leases with terms, without an external service. A candidate grants each term once and writes the grant to
  `<data_dir>/cluster/term.json` (synced) before it answers; a controller holds grants from a majority, renews them
  every second (`cluster.lease_ms`, default 3000) and steps down before any of them can run out, so two nodes are
  never controller at the same time, also across partitions and with skewed clocks (only local durations count).
  When the controller dies or is cut off, the majority side elects a new one within about two leases; the minority
  side has none. Every controller order carries its term and nodes refuse lower terms than they have seen. One
  candidate is controller at once. New: `GET /api/v1/cluster/controller` (also `controller` in `GET /cluster` and in
  the status documents), the metrics `gammity_cluster_controller{node}` and `gammity_cluster_term`, the alert event
  `cluster_controller_changed`, and the controller line of `gammity cluster status`. The peer routes
  `POST /cluster/v1/election/{request,renew,release}` accept only cluster signatures.
- Overlays for transcoding (task 13.7, AD-62): `logo` (a PNG with alpha from `<data_dir>/overlays/`, nine positions
  plus offset, opacity, `before_resize` once on the decoded picture or `after_resize` per rendition with its own
  file) and `burn[]` (`text`, `time` with `format` and `timezone`, and `subtitles` from teletext, CEA-608 or DVB
  bitmaps), drawn by gammity with `swash` (fonts from `<data_dir>/fonts/`, a Latin DejaVu subset comes with it,
  size relative to the rendition height, colour, box, outline) so the ffmpeg of the node needs no `drawtext`,
  `libass` or `libzvbi`. A plane reaches ffmpeg as a DVB subtitle stream inside the input (rewritten PMT, PIDs from
  `0x1F40`), so it is on the source timeline: the clock changes every second, a cue shows from its own PTS (0 to
  20 ms off in the VM e2e), and the drawing thread never runs on a stream worker. Why not an image that ffmpeg
  re-reads: [docs/decisions/transcode-overlay.md](docs/decisions/transcode-overlay.md). Burning subtitles holds the
  stream back one second. Hardware paths use `overlay_cuda`, `overlay_vaapi` and `overlay_qsv` (download, CPU overlay
  and upload, reported in `sw_hops`, where the build lacks them); untested on real GPUs. New:
  `PUT /api/v1/transcoders/{id}/burn/{name}` (change a text without a restart), `GET /api/v1/transcoders/{id}/burn`,
  and `GET`, `PUT` and `DELETE /api/v1/transcoding/overlays/...` for the logo files.
  `POST /cluster/v1/election/{request,renew,release}` accept only cluster signatures. Hardened after review: a grant
  whose write to the term file fails is forgotten entirely (no grant, lease or longer lease lives on in memory only);
  a node whose term file is missing or repaired neither grants nor stands for 1.1 x the longest `lease_ms` of the
  other candidates (60000 ms for one it has not heard from; `quarantine_remaining_ms` in the controller view,
  `lease_ms` in the status documents); leases are counted on `CLOCK_BOOTTIME`, so a controller that wakes from a
  suspend knows its validity ended; a dead controller stops blocking the election when the lease it last reported
  ends (a new controller within 3 x `lease_ms` also with `lease_ms` 1000), and a node does not stand while a peer
  follows a live controller; asks with a lease over 60000 ms are refused; a change of `lease_ms` ends the node's
  term; and an exclusive lock on `<data_dir>/cluster/term.lock` keeps a second process off the same term file.
- GPU manager for transcoding (task 13.6, AD-61; untested on real GPUs): a device table with the limits of
  `settings.transcoding.gpus[]` (default 16 sessions and the probed memory), exact session and memory accounting
  (reserved before a worker is spawned, released after it exits), usage read every 5 s from `nvidia-smi` and sysfs
  where available, `device: "auto"` placement on the GPU with the most free sessions (ties by free memory), and
  `on_full` per rendition: `cpu` encodes what does not fit in software in the same process, `split` puts it on a
  second NVIDIA GPU (one download, one `hwupload_cuda` per rendition), `fail` keeps the transcoder `queued` until a GPU
  has room. A worker that dies with a device error (encoder open failed, out of memory, device lost) marks the GPU
  `degraded` for 5 minutes (new event `gpu_degraded`) and restarts on another GPU or the CPU. Per-GPU status in
  `GET /api/v1/transcoding/capabilities` (`gpus`), `split_device` in the transcoder status, and new metrics
  `gammity_gpu_sessions`, `gammity_gpu_sessions_limit`, `gammity_gpu_memory_bytes`, `gammity_gpu_utilization` and
  `gammity_gpu_degraded`.
- Updates from the API and the dashboard (AD-73): admins can start an update with "Update now" in the update notice
  or `POST /api/v1/system/update` (`{ "version": "latest" | "vX.Y.Z" }`, audited as
  `system.update`). The service only writes a request file under `/var/lib/gammity/update/`; the new root helper
  `gammity update --from-request` (started by `gammity-update.path` / `gammity-update.service`) checks the file's
  owner and mode, trusts only the version, verifies the release with the key embedded in the installed binary,
  installs it atomically, restarts the service, waits up to 60 s for `/api/v1/health` and rolls back to
  `gammity.old` when the new version does not come up healthy. Progress is in `GET /system/update` (`api.run`).
  Off by default: `settings.update.api: true` turns it on and `settings.update.pre` allows pre-releases (also for
  the update check). `gammity service install` writes and enables the helper units (`--no-api-update` skips and
  removes them), `gammity service uninstall` removes them, and release archives include them. Refused with `409`
  when the helper is missing (containers), an update is under way, or the version is the running one or older
  (downgrades stay a root action on the host: `gammity update --version` / `--rollback`; the helper refuses
  them too); one request per 10 minutes. A new version that is not healthy within 60 s, or restarts in that
  time, is rolled back.
- Gammity link, publisher side (AD-72): another gammity can pull streams of this server over a signed, read-only
  server-to-server protocol under `/link/v1/`, served on listeners with the new role `link` (never a default role).
  Default closed: without `link.peers` nothing under `/link/v1/` exists. Each peer (`link.peers[]`: `id`, `key` of at
  least 32 characters, `previous_key` for a rotation, `streams` as `"linked"`, `"all"` or a selector of ids,
  categories, tags and packages, `share`, `allow`, `max_streams`, `enabled`) signs every request with its own key and
  the publisher's link id (`link.id`, else `cluster.id`, else a random instance id kept in
  `<data_dir>/link/instance.json`). A new output `{ "type": "link" }` offers a stream to the peers whose `streams` is
  `"linked"` and can narrow its `share` and `peers`; it starts no task and changing it restarts nothing. Package
  names and the raw archive (`dvr_mirror`) are only shared when a peer names them. `GET /link/v1/hello` answers the
  protocol, the ids, the time and the peer's share; `GET /link/v1/streams/{id}/ts` streams the TS with the slow-consumer
  rule of HTTP-TS outputs, starts an on-demand stream and keeps it up while the pull runs. An unknown peer, a bad
  signature, a disabled peer and an address outside `allow` all get the same `401`; streams outside the grant are
  `404`. Pulls are peer sessions, not viewer sessions: `GET /api/v1/link` lists the peers (without keys), their pulls
  and refusal counters, `DELETE /api/v1/link/sessions/{id}` ends a pull, and a removed or disabled peer loses its pulls
  within a second. New metrics `gammity_link_peer_sessions`, `gammity_link_bytes_total`, `gammity_link_refusals_total`
  and an opt-in alert event `link_peer_refused`. The subscriber side follows in a later version. See docs/link.md.
- Hardware transcoding pipelines for NVENC/CUDA, Intel QSV, VAAPI and AMD AMF (task 13.5): `hw` other than `none`
  now really runs on the GPU. Decoding, crop, deinterlacing (frame or field rate), every resize strategy (`scale`,
  `fit` with device padding, `crop`) and 8- and 10-bit output stay on the device; each family maps every encoder
  setting (presets, profiles, levels, CBR with HRD, VBR, constant quality, B-frames, references, interlaced output
  where the encoder can, forced IDR keyframes on the GOP grid with scene cuts off) or names what it cannot do.
  `hw: "auto"` tries NVENC, QSV, VAAPI, AMF, then the CPU, driven by the probe; `device` takes an index or a render
  node; `decode: auto|hw|sw` decodes on the device when the probe's decode test of the source codec passed, else in
  software with one upload. Renditions a device cannot encode (MPEG-2, AV1, 10-bit H.264, ...) run on the CPU in the
  same process with one shared download. Every copy through system memory (a filter missing in the build, software
  decoding, the AMF download) is reported in the transcoder status (`hw`, `device`, `decoder`, `sw_hops`). The probe
  adds `device_tests` (decode and filter tests per device) and names the line that says why a test failed. **Untested
  on real hardware**: the command lines are golden-tested against the ffmpeg 8.0 filter and encoder options and the
  VAAPI failure path ran on a render node without a driver; docs/transcoding.md has the driver, permission and
  container setup per vendor, docs/testing.md the checklists to confirm a family on a GPU.
- Gammity link, what a peer learns and how it follows changes: `GET /link/v1/streams/{id}` answers a descriptor
  (identity and metadata, on air, the service and tracks the analyzer saw, timing hints, where to pull the TS, and
  the guide, preview and archive blocks when the stream has them and the peer's share covers them). It is built field
  by field from runtime state, never from the config: input URLs, headers, credentials, tokens, play policies, backends,
  paths and other peers cannot reach a peer, and a leak test scans every link answer for planted markers. Package
  names are only sent to a peer whose `share` names `packages` (together with `meta`). Every descriptor has a
  generation that moves when something but the bitrate changes (the recorded ranges at most every 10 s); the answer
  carries an `ETag` and `If-None-Match` is honoured. `GET /link/v1/catalogue` lists the streams a peer may see (500 per
  page, gzip when asked) and `GET /link/v1/watch?cursor=&wait=` is a long-poll (at most 30 s, 4 per peer) that returns
  the streams that changed, or that left the peer's grant, within a second. The cluster catalogue carries the
  descriptor generation per stream (`link_generation`). See docs/link.md.
- Gammity link, subscriber side: a new input type `gammity` pulls a stream of another gammity over the link as a
  plain transport stream source. `link.upstreams[]` (`id`, `url`, `peer`, `key`, `previous_key`, `publisher`,
  `transport`, `allow_plaintext`, `ca`, `enabled`) says where the other server is and with which key (`https://`
  unless `allow_plaintext`; a private CA via `ca`); a `gammity` input names its upstreams in `from` (best first) or
  carries one inline (`url`, `peer`, `key`), and can pull a stream with another id (`stream`). Each upstream is
  contacted with `hello` and then one watch long-poll for all its streams, and only the descriptors of the streams
  that inputs pull are fetched and kept current, so a rename or an on-air change at the origin shows up within a
  few seconds. A failing upstream costs one request per back-off step (1 s doubling to 30 s). The input stays with
  a provider while data flows and moves on after `timeout_s` without data (default: what the upstream suggests,
  at least its start time plus 5 s), when the connection ends, when the provider withdraws the stream or goes off air
  while another is on air; it does not return to a higher-ranked provider while the current one works. A stream that
  already passed through this server (or through more than 8) is refused as `link_loop`; a server republishing a
  stream it pulls passes the `via` list on. A wrong key shows as upstream state `unauthorized` and lets a backup
  input take over; clocks that are far apart show a hint. `GET /api/v1/link` lists the upstreams and the `gammity`
  inputs (provider, generation, reconnects, the state of every provider), `GET /api/v1/link/upstreams/{id}/catalogue`
  lists what an upstream offers, and `gammity_link_upstream_up`, `gammity_link_upstream_clock_skew_seconds` and
  `gammity_link_upstream_descriptor_fetches_total` are new metrics. A changed upstream restarts the streams that pull
  from it; the `mirror` setting restarts nothing. The guide, preview and catch-up of the stream, mirror rules and SRT
  follow in later versions. See docs/link.md and `examples/link-edge.json`.
- `GET /api/v1/packages` lists the packages that `packages[]` declares and the names `streams[].packages` use, with the
  streams of each (observer role). See docs/api.md.
- SAT>IP client: an adapter of `type: "satip"` with a `satip` section (`host`, `port`, `source`, `fe`, `transport`
  `udp` or `tcp`, `username`, `password`, `timeout_s`) uses a frontend of a SAT>IP server as a tuner. The tuning
  becomes the RTSP `SETUP` query (DVB-S/S2, DVB-T/T2, DVB-C), the PID plan becomes `PLAY` with `pids`, `addpids`
  and `delpids`, the signal comes from the RTCP APP packets, the session is kept alive with `OPTIONS` and recovered
  with the usual backoff, and a refused tune shows as the adapter state `error` with the server's reason. Streams,
  scans and the EPG from the transponder work as for a local card; LNB, Unicable and DiSEqC settings are ignored (validation
  warns) and `ci` is not allowed. No SSDP discovery. Tested against a fake SAT>IP server only, not on hardware;
  see docs/dvb.md and docs/testing.md. The adapter list shows the `kind` and `server` of each adapter, and an
  adapter that fails a device call now shows the reason as its `error` state until it is open again.
- RTMP and RTMPS playback: an `rtmp` output with `mode: "listener"` registers a play name on the shared RTMP server
  and players play `rtmp://host/<app>/<name>?token=...` (`rtmps://` through an RTMPS listener). The stream is converted
  once, with the converter of the push output (H.264 as classic FLV, H.265 as enhanced RTMP, AAC); a player gets
  `onMetaData`, the sequence headers and the frames from the next keyframe on, with its own time origin, and a stream
  with codecs RTMP cannot carry shows the output status `unsupported_codec`. Players are admitted through the access
  gate with the new protocol `rtmp` (address lists, countries, `require: "token"`, backends), are sessions
  (`protocol: "rtmp"`) with `max_clients`, `max_duration` and re-checks, and share the connection limits, the small
  limits of an unauthenticated peer and a failed-attempt backoff with the publishers (every refusal answers the same
  `NetStream.Play.StreamNotFound`). A player that cannot keep up is closed (`slow_consumer`), never waited for. New
  fields of the `rtmp` output: `mode` (`push` or `listener`), `name`, `max_clients`, `play`, `ad_markers`; `GET /rtmp`
  lists the play names. See docs/rtmp.md.
- SCTE-35 cue points on RTMP: an `rtmp` output (push and listener) with `ad_markers: "cue_point"` sends every cue as an
  `onCuePoint` data message (name `scte35`, splice time in seconds on the timeline of the frames, `cue` out/in/other,
  event id, planned duration, the section in base64). See docs/rtmp.md and docs/scte35.md.
- Cluster foundation: nodes that know, authenticate and watch each other. A new `cluster` section names this node
  (`id`), the shared `secret` (and `next_secret` and `previous_secret` during a three-step rotation), every node of the cluster (`nodes[]`: `id`,
  `url`, `play_url`, `roles`, `zone`, declared `capacity`), `groups[]`, optional mutual TLS (`tls { ca, cert, key }`),
  `allow_plaintext` and the timings `dead_after_ms` and `lease_ms`. Validation checks unique ids, that this node is
  listed, that every group member holds the group's roles, 1, 3 or 5 controllers, at most 64 nodes, and https or an
  explicit `allow_plaintext`. Nodes talk over listeners with the new `cluster` role under `/cluster/v1/`: every
  request and every answer is signed with HMAC-SHA256 under keys derived from the secret (HKDF), with a 30 s time
  window and a per-sender nonce cache against replays; a request names the node it is for, so it is useless at any
  other node, and every answer is signed with the key that verified its request, so nodes keep talking during a
  rotation; the secret never travels and never appears in logs, the API or the audit log; cluster routes accept
  nothing but cluster signatures and API routes never accept them. The signing code is the shared peer transport the
  gammity link will use too, with the protocol label in the key derivation and the signed strings, so a signature of
  one protocol is never valid in the other. A cluster listener checks the signature headers before it reads the
  body, accepts no body on its read routes, handles at most 64 peer requests at once and, when it serves only the
  cluster role, at most 256 connections; a sender over its nonce quota gets a signed `busy`. A secret from
  `${env:NAME}` shorter than 16 bytes stops gammity at start. With mutual TLS the client certificate is reloaded when
  renewed (a certificate of another CA is refused) and must name the node id as a DNS name. Payloads with secrets
  can be sealed with ChaCha20-Poly1305, bound to their kind and generation. Every node polls the others once a second and keeps their state (`up`,
  `suspect`, `down`, `draining`, `incompatible`, `unauthorized`), round trip and clock skew, and fetches their stream
  catalogue only when it changed. `GET /api/v1/cluster`, `GET /api/v1/cluster/nodes[/{id}]`, the metrics
  `gammity_cluster_node_up`, `gammity_cluster_rtt_seconds` and `gammity_cluster_clock_skew_seconds`, and `gammity
  cluster status`. Without a `cluster` section nothing changes. See docs/cluster.md.
- DVR timeshift and clip export over HTTP-TS: `timeshift_abs-{from}.ts` and `timeshift_rel-{seconds}.ts` below
  `/dvr/{stream}/` (and the Flussonic alias) stream the archive as plain MPEG-TS at real time, the first segment at
  once and then one per segment duration, following the recording at the live edge and marking gaps with a packet with
  `discontinuity_indicator`; `archive-{from}-{duration}.ts` downloads a range unpaced with `Content-Disposition`
  and, when the range is complete, `Content-Length`. `settings.dvr.max_exports` (default 4) limits concurrent
  exports (429). Streams and exports are sessions with protocol `http_ts` and output `dvr` with `max_duration` and
  re-checks, `HEAD` is supported, a client that does not read is closed as a slow consumer, and each request reads one
  segment at a time. `recording_status.json` lists the state and the recorded ranges. `POST /streams/{id}/dvr/urls`
  also returns `clip` and `timeshift_ts` addresses and the dashboard offers *Download clip*. See docs/dvr.md.
- HTTP push (task 16.7): gammity uploads its output to a server it does not run. An `hls` or `dash` output takes a
  `push { url, method, headers, auth, delete_old, timeout_s, retries, queue }`: every segment and init segment
  is uploaded with `PUT` (or `POST`), then the playlists or the manifest that name them, and with `delete_old`
  the segments that left the window are deleted. Works with TS and fMP4 HLS, WebVTT renditions, AES-128 (the
  key files are uploaded too), `on_demand` and DASH. Uploads never block the segmenter: a bounded queue (`queue`)
  drops the oldest waiting upload when the destination is slow, and failed uploads are retried with a growing
  pause. `auth` is `none`, `basic`, `bearer` or AWS Signature Version 4 (`sigv4`, for S3 and compatible stores,
  built on the RustCrypto primitives already in the tree and tested against the published AWS vectors). Redirects
  are followed only within the same host; header values and credentials are secrets (redacted, never logged).
- Output `type: "http_push"`: the transport stream as one chunked `POST` or `PUT` to a URL, reconnected with a
  growing wait when the connection ends.
- Per-output push status in the stream detail (`outputs[].push`: uploaded, failed, dropped, retried, deleted,
  bytes, queued, `lag_ms`, `last_success_ms`, `last_failure_ms`, `last_error`). See [docs/push.md](docs/push.md)
  and `examples/push.json`.
- DVR catch-up over HLS: the archive of a stream plays at `/dvr/{stream}/` as a VOD playlist
  (`index-{from}-{duration}.m3u8`, `archive-...`), a growing EVENT playlist (`index-{from}-now.m3u8`,
  `timeshift_abs-{from}.m3u8`) and a sliding timeshift playlist (`timeshift_rel-{seconds}.m3u8`), with the archived
  segments as `{start_ms}.ts`. Playlists carry `EXT-X-PROGRAM-DATE-TIME`, `EXT-X-DISCONTINUITY` at gaps and the
  archive sequence as media sequence. With `settings.dvr.flussonic_urls` (default) the same file names answer at
  `/{stream}/` (only the exact names, after every other route). Access uses output id `dvr` and the new
  `streams[].dvr.play` (else the normal precedence), sessions are HLS sessions with output `dvr`, `max_clip_h` and
  `max_event_h` bound the ranges, and `streams[].dvr.encryption` serves segments AES-128 encrypted with an explicit
  IV per segment and keys at `key/{period}.key`. `POST /streams/{id}/dvr/urls` builds (signed) catch-up URLs, and the
  DVR tab of a stream has *Play from archive*. See docs/dvr.md.
- Thumbnails from the DVR archive: `{unix}-preview.jpg` below `/dvr/{stream}/` (and the Flussonic alias `/{stream}/`)
  is the JPEG of the nearest keyframe at or before the time, made with the existing preview decoder, and
  `{unix}-preview.mp4` is the same keyframe wrapped as a one-frame MP4 without `ffmpeg` (H.264 and HEVC; other times
  are redirected to the keyframe's own second, and `preview.mp4` to the newest keyframe). `thumbnails-{from}-{duration}.vtt`
  is a WebVTT thumbnail track for the scrub bar of a player. Access is as for the playlists, a picture opens no session;
  requests for one picture share a generation, finished pictures are cached (bounded), at most 16 are made at once
  and decodes stay inside `settings.preview_concurrency`. `POST /streams/{id}/dvr/urls` also returns the
  thumbnail addresses, and *Play from archive* in the dashboard shows the picture at the start time. See docs/dvr.md.
- T2-MI decapsulation in the sources: `"t2mi": { "pid": 4096, "plp": 0 }` on an adapter or on a `udp`, `http`, `srt` or `file` input
  takes the inner transport stream of one PLP out of a T2-MI feed (normal and high efficiency mode, ISSY, null packet
  deletion, packets split over frames) and puts it on the source bus in chunks of at most 7 packets. On an adapter the
  hardware filter passes the PAT and the T2-MI PID, and the service list, the `current` scan and the SI monitor read the
  inner stream; a `file` input is paced on the PCR of the inner stream. Two inputs with the same address and another
  `t2mi` are two sources; sources without `t2mi` are untouched. The adapter page, the stream page (input panel) and
  the API show the PLPs seen in the feed and the counters (CRC errors, counter gaps and packets lost, dropped frames,
  inner packets); the importer converts `#t2mi_pid=` and `#plp=` on network and file inputs. **Untested on real feeds and
  hardware**: it was tested with a synthetic encapsulator, the fake DVB backend and a TSDuck cross-check only. See
  docs/dvb.md.
- Low-latency HLS, first part: `"low_latency": { "part_ms": 500 }` on an `hls` output with TS segments also cuts
  every segment into parts (a part ends at the first video frame at or after `part_ms`, radio at audio frames, and
  always with its segment), served as `{sequence}.{part}.ts` and listed in a version 9 playlist with
  `EXT-X-PART` (`INDEPENDENT=YES` from a keyframe), `EXT-X-PART-INF`, `EXT-X-SERVER-CONTROL`
  (`CAN-BLOCK-RELOAD=YES`, `PART-HOLD-BACK`), `EXT-X-PRELOAD-HINT` and `EXT-X-PROGRAM-DATE-TIME`. Parts are slices
  of the segment buffers (no copies); the parts of the open segment and of the newest three segments are kept.
  Segment boundaries, files and the playlists of outputs without `low_latency` do not change. The validation
  checks `part_ms` (200 to 2000, at most half of `segment_s`) and refuses `low_latency` together with
  `encryption`. Blocking playlist reloads follow. See docs/hls.md.
- Low-latency HLS with fMP4 segments: `low_latency` now also works with `container: "fmp4"`. Every part is one
  CMAF chunk (`moof` + `mdat`) per track, served as `{track}/{sequence}.{part}.m4s`; the first chunk of a segment
  starts with `styp` and the media segment is exactly its chunks one after the other, so players without LL-HLS
  (and `ffmpeg -c copy`) read the segments as before. Audio parts end where the video parts end on the timeline.
  Every track's media playlist is a version 9 low-latency playlist with its parts, a preload hint, blocking reloads
  per track and an `EXT-X-RENDITION-REPORT` for the other tracks. A new decoder configuration within a segment
  closes the segment at the keyframe where it starts. The DASH output and outputs without `low_latency` are
  unchanged (their segments are byte for byte the same). See docs/hls.md.
- LL-HLS program date-time: the dates of segments and parts no longer run ahead of the wall clock when the source's
  clock runs fast (the newest part was dated about 300 ms in the future); a segment whose date had to be re-anchored
  gets its own `EXT-X-PROGRAM-DATE-TIME`.
- DVR recorder: a stream with `"dvr": { "retention_h": 168, "max_size_gb": 200 }` records its outgoing transport
  stream into an archive of immutable 10-minute files (`settings.dvr.dir`, default `<data_dir>/dvr`), written by a pool
  of I/O threads (`settings.dvr.io_threads`, default half the cores, 2 to 8) through a bounded queue per archive: a slow
  or full disk drops segments (counted) and never slows the stream or its other outputs. The recorder is an output of
  its own with the reserved id `dvr` and restarts alone when `streams[].dvr` changes; `segment_s` (default 6) sets the
  segment length. Retention per stream (`retention_h`, `max_size_gb`) and over all archives (`settings.dvr.min_free_gb`,
  `max_size_gb`, `on_full`: `delete_oldest` or `pause`) is applied by a janitor every minute; a full disk puts the
  archive in `disk_full`, retried every 10 s. After a crash the archive is truncated to its last good record and shows
  one range up to about two seconds before the crash and a new range after the restart; archives are recovered in the
  background at start so streams start at once. A renamed stream takes its archive along; archives of removed streams
  stay on disk and show in `GET /dvr`. `GET /api/v1/streams/{id}/dvr` (state, recorded ranges, size, dropped segments),
  `GET /api/v1/dvr` (all archives and the disk), `DELETE /api/v1/streams/{id}/dvr?before=` (administrators, audited as
  `dvr.delete`), a `dvr` block in the stream rows and status, the metrics `gammity_dvr_bytes`, `gammity_dvr_seconds`,
  `gammity_dvr_dropped_segments_total`, `gammity_dvr_state` and `gammity_dvr_disk_free_bytes`, and the opt-in alert
  events `dvr_disk_full` and `dvr_recording`. The dashboard has a DVR column in the stream table and a DVR tab on the
  stream page (state, ranges, size, settings, delete before a time). Playing the archive back follows in later
  changes. See docs/dvr.md.
- The `s` field of an SRT stream id is redacted in session details.
- Low-latency HLS, first part: `"low_latency": { "part_ms": 500 }` on an `hls` output with TS segments also cuts
  every segment into parts (a part ends at the first video frame at or after `part_ms`, radio at audio frames, and
  always with its segment), served as `{sequence}.{part}.ts` and listed in a version 9 playlist with
  `EXT-X-PART` (`INDEPENDENT=YES` from a keyframe), `EXT-X-PART-INF`, `EXT-X-SERVER-CONTROL`
  (`CAN-BLOCK-RELOAD=YES`, `PART-HOLD-BACK`), `EXT-X-PRELOAD-HINT` and `EXT-X-PROGRAM-DATE-TIME`. Parts are slices
  of the segment buffers (no copies); the parts of the open segment and of the newest three segments are kept.
  Segment boundaries, files and the playlists of outputs without `low_latency` do not change. The validation
  checks `part_ms` (200 to 2000, at most half of `segment_s`) and refuses `low_latency` together with
  `encryption` or `container: "fmp4"`. See docs/hls.md.
- Low-latency HLS, blocking requests: a playlist request with `_HLS_msn` (and `_HLS_part`) is held until that
  segment (part) exists, and a request for the hinted part until it is complete, then served; the wait is on the
  output's part counter (no polling), at most three segment durations (`503`), and ends with a `404` when the
  output stops. Malformed directives, `_HLS_part` without `_HLS_msn` and `_HLS_msn` more than two segments ahead
  of the live edge are a `400`; a client has at most `window` waiting requests (`429`); a waiting request keeps
  the client's session alive; `_HLS_` parameters are no longer copied into the URIs of the playlist. Error
  answers are `no-store`. Stream status: `low_latency` (part target and latency estimate) for running LL outputs,
  shown in the dashboard; the HLS output form has `low_latency`. The playlist renderer can write
  `EXT-X-RENDITION-REPORT` (TS outputs have no other media rendition, so they write none). See docs/hls.md.
- Transcoding configuration and capability probe (the first part of the transcoder; the ffmpeg command builder and
  process supervision follow, so a `transcode` input validates but delivers no data yet). New top-level
  `transcoders[]` (one ffmpeg process per ladder: `source` stream, `renditions[]` with `video` as `"copy"` or an
  encoder setup, `audio` and `audio_tracks[]`, `logo`, `burn[]`, `hw`, `device`, `deinterlace`, `crop`, `gop_s`,
  `fps`, `on_full`, ...), reusable `transcode_profiles[]` that a transcoder names and overrides field by field,
  `settings.transcoding` (`max_processes`, `nice`, per-GPU limits) and an input type `transcode` that makes a
  rendition a stream. Validation covers ids, references, loops (a transcoder feeding on its own output), even
  dimensions, rate-control and per-codec value ranges, 10-bit rules, files for logos and fonts inside `data_dir`,
  and `encoder_options` keys and values (no option that writes files or changes inputs, outputs or filters).
  `GET /api/v1/transcoding/capabilities` reports what this node's ffmpeg and GPUs can do: the version, encoders,
  decoders, filters and hardware acceleration methods, the NVIDIA GPUs (`nvidia-smi`) and DRM render nodes, a short
  test encode per device and encoder with a 5 s timeout, and whether AV1 can be muxed into MPEG-TS; it needs no GPU,
  a failing device does not hide the others, and `POST .../refresh` probes again. Hardware paths are untested on
  hardware. See docs/transcoding.md and examples/transcode.json.

  Audio profiles take `encoder_options` (the same rules as for video). The command builder now also maps audio
  tracks explicitly, filters and encodes them (`aac`, `mp2`, `ac3`, `eac3`, `opus`, G.711), keeps the PIDs of
  copied tracks, the program number and the service name, and copies teletext, DVB subtitle and data tracks;
  the Opus streams of an input are recognised and packaged for HLS and DASH (`Opus`/`dOps`).
- Low-latency HLS, first part: `"low_latency": { "part_ms": 500 }` on an `hls` output with TS segments also cuts
  every segment into parts (a part ends at the first video frame at or after `part_ms`, radio at audio frames, and
  always with its segment), served as `{sequence}.{part}.ts` and listed in a version 9 playlist with
  `EXT-X-PART` (`INDEPENDENT=YES` from a keyframe), `EXT-X-PART-INF`, `EXT-X-SERVER-CONTROL`
  (`CAN-BLOCK-RELOAD=YES`, `PART-HOLD-BACK`), `EXT-X-PRELOAD-HINT` and `EXT-X-PROGRAM-DATE-TIME`. Parts are slices
  of the segment buffers (no copies); the parts of the open segment and of the newest three segments are kept.
  Segment boundaries, files and the playlists of outputs without `low_latency` do not change. The validation
  checks `part_ms` (200 to 2000, at most half of `segment_s`) and refuses `low_latency` together with
  `encryption` or `container: "fmp4"`. Blocking playlist reloads follow. See docs/hls.md.
- Transcoding runs: the transcoder manager starts one supervised ffmpeg process per transcoder while any of its
  renditions is read by a `transcode` input (transcoding on demand, stopped 5 s after the last reader), feeds it the
  source stream on stdin (bounded: a worker that stops reading for 2 s is killed, lagged chunks are dropped and
  counted, the source stream is never held up) and publishes every rendition as an ordinary stream, read from a
  unix socket per rendition (directory 0700 under `<data_dir>/run/transcode`, or a short directory in the temp
  directory when that path would be too long). The tracks, PIDs, languages, program number and service name of the
  source come from its PAT/PMT and stream settings; a change rebuilds the command. Workers restart after a crash,
  after 10 s without output while input flows and after a `kill`, with a backoff of 1 to 30 s; errors a restart will
  not fix (a missing encoder, a GPU that cannot be opened) give `failed`, without ffmpeg `unavailable`, both retried
  every 60 s and on a config change. Stop is SIGTERM to the process group, SIGKILL after 2 s, and the process is
  always awaited. `settings.transcoding.max_processes` queues extra workers (`queued`) and `nice` lowers their
  priority. A config change restarts only the worker; the rendition streams keep running and a `transcode` input
  can fail over to a backup (for example the untranscoded source). `GET /api/v1/transcoders`,
  `GET /api/v1/transcoders/{id}` (state, worker pid, progress with fps and speed, renditions with readers and
  bytes, counters, the ffmpeg command and its last 50 messages) and `POST /api/v1/transcoders/{id}/restart`; the
  metrics `gammity_transcoder_processes`, `gammity_transcoder_state`, `gammity_transcoder_restarts_total`,
  `gammity_transcoder_failures_total`, `gammity_transcoder_speed`, `gammity_transcoder_fps`,
  `gammity_transcoder_input_dropped_chunks_total`, `gammity_transcoder_rendition_bytes_total` and
  `gammity_transcoder_rendition_subscribers`; the alert events `transcoder_down`, `transcoder_up` and
  `transcoder_slow` (speed below 0.95 for 30 s). The capability probe now reads the filter list of ffmpeg 9.
  Hardware pipelines still run on the CPU (the status says so). See docs/transcoding.md.

### Changed

- Dashboard restyle with its own identity: a deep navy primary colour (rail, buttons, links, focus rings), a slimmer
  rail with an inset active item, underline tabs, bordered inputs with modest radii, a segmented status pill and
  hairline table rows. Cooler greys; status colours and layout are unchanged.
- `gammity import astra` converts Astra `mpts` entries with exactly one `sdt` service into a normal stream:
  PNR, TSID, ONID, service name, provider and type, a generated TDT, the channel input and the outputs. Loopback
  UDP inputs (an EIT helper's feed) are reported instead of becoming backup inputs, and the TOT `country` and
  `offset` (minutes) become `processing.psi.tot` with a fixed `"+HH:MM"` offset (one `info` line suggests
  `"offset": "auto"` with a `timezone` for daylight saving). MPTS entries with several services stay unsupported. See
  docs/import.md and docs/astra-migration.md.
- TOT generation per stream: `processing.psi.tot` (`country`, `region_id`, `offset`, `timezone`) sends a TOT with a
  local time offset descriptor next to the generated TDT, with the same 5 s interval. `offset: "auto"` (default)
  follows an IANA `timezone` including the next daylight saving change; a fixed offset such as `+01:00` is sent as
  is. It needs `processing.psi.tdt: "generate"`. Receivers that take their local time from the TOT no longer show
  UTC after a migration from Astra's EIT helper (`[tdt-tot]`). See docs/epg.md and docs/astra-migration.md.
- Unicable I (EN 50494) and Unicable II / JESS (EN 50607): `adapters[].lnb.unicable` (`version`, `scr`,
  `frequency_mhz` of the user band, `position`, optional `pin`) tunes through a single-cable LNB or multiswitch. The
  adapter sends the channel change command (18 V, command, 13 V), then tunes to the user band frequency with the
  tone off, on every tune, retune and scan step; a tune without lock is repeated up to five times after a random
  50-500 ms delay (collisions on the shared cable) before the normal failure handling. The adapter status and
  dashboard show the version, user band, its frequency and the last command. The fake backend can simulate
  collisions (`unicable_collisions`). The Astra import converts `unicable` and `uni_*`. Untested on hardware.
- Internet radio output: `{ "type": "icecast" }` serves the audio of a stream (ADTS AAC as `audio/aac`, MPEG audio as
  `audio/mpeg`, passed on without re-encoding) over HTTP with ICY headers (`icy-name`, `icy-genre`, `icy-br`) at
  `/radio/<stream id>` and `/<stream id>/shoutcast`, for Icecast/SHOUTcast players. A client that sends
  `Icy-MetaData: 1` gets `StreamTitle` metadata (the programme on air from the EPG, else the stream name); a new
  listener gets a burst of two seconds for a fast start; `language` picks the audio track. Listeners go through the
  access gate and are sessions with the protocol `icecast`; slow listeners are closed without holding up the
  stream. AC-3, E-AC-3 and DTS audio gives the status `unsupported_codec` (use a transcoder profile). See
  docs/operations.md.
- Kernel-paced CBR outputs: with `settings.net.txtime` a CBR UDP output (`cbr_kbps`) hands its datagrams to the
  kernel up to 8 ms ahead with a transmit time each (`SO_TXTIME`/`SCM_TXTIME`), and the `fq` (or `etf`) qdisc of
  the interface sends them on time; the pacer thread wakes every 2 to 4 ms instead of for every datagram. Each output
  checks its interface when it starts and falls back to the user-space pacer with a logged reason when there is
  no such qdisc (a start-up warning says when no interface has one). Multiplex outputs stay in user space.
- `settings.net.busy_poll_us`: `SO_BUSY_POLL` on UDP input sockets for hosts dedicated to ingest.
- UDP inputs read with `recvmmsg` (up to 32 datagrams per system call) and unicast UDP outputs without CBR send
  runs of equal datagrams as one UDP GSO message (`UDP_SEGMENT`), falling back to plain datagrams where the path
  refuses it.
- `scripts/udp-pacing-bench.sh`: N CBR multicast outputs across a veth pair in two network namespaces, measuring
  CPU (process and pacer thread), send system calls and PCR arrival jitter; numbers in docs/perf.md.

### Fixed

- Transcoding: a source whose timeline jumps (a looping `file` input starting over, an upstream encoder restart, a
  failover inside the source stream) no longer stalls ffmpeg. ffmpeg runs with `-copyts` and dropped frames with
  "Non-monotonic DTS" until the 10 s output watchdog restarted the worker. The feeder now folds such jumps into one
  continuous timeline before ffmpeg's stdin (new `gammity_ts::timeline::TimelineRewriter`: one offset for PCR, PTS
  and DTS of the whole stream, 33-bit wrap aware, `discontinuity_indicator` cleared). Folded jumps are counted as
  `timeline_jumps` in the transcoder status and `gammity_transcoder_timeline_jumps_total`.

## [0.3.0] - 2026-11-30

### Added

- Config versions and rollback: every accepted change of the config (API, dashboard, an edit of the file, a restore)
  and the config gammity starts with is kept as a full copy of the config file in `<data_dir>/config-history/`
  (`<unix_ms>-<revision>.json` plus an `index.jsonl` with time, revision, source, actor and what the change touched;
  a missing or damaged index is rebuilt from the files). `settings.config_history.keep` (default 50, `0` = off)
  prunes the oldest. Versions hold secrets like the config file does (files `0600`, directory `0700`) and are shown
  redacted, to administrators only. Saving a version never fails the change. `GET /api/v1/config/history`, `GET
  /config/history/{rev}`, `GET /config/history/{rev}/diff?against=current|{rev}`, `POST /config/history/{rev}/plan`
  and `POST /config/history/{rev}/restore`: a restore is not a file copy but a normal change (validated, `If-Match`,
  hot-applied with a change plan, audited as `config.restore`, saved as a new version); a version that no longer
  validates can be read and compared but not restored. The dashboard has a Versions tab in Config with a diff against
  the running config or the previous version and a Restore button that opens the usual review; the audit log links
  revisions to their versions. See docs/operations.md.
- Audit log: an append-only JSON Lines file per month, `<data_dir>/audit/YYYY-MM.jsonl`, records who changed what,
  when and from where: every config change made through the API (with a JSON diff of the config as
  `{ path, before, after }`, list entries addressed by `id` or `name`, capped at 200 changes and 64 KiB), edits of
  the config file (actor `file`, or the user who called `POST /config/reload`), stream, multiplex and adapter
  actions, bulk actions, closed sessions, user changes, logins, logouts and failed logins (the name that was tried,
  never the password; one record per address per minute). Secrets are redacted before anything is written; a changed
  secret shows as `"***"` to `"***"` with `changed: true`. Writing the log never fails or delays an action: a full
  queue drops the record (counted), an unwritable log is an error log line, `status.writable: false` and the metrics
  `gammity_audit_writable` and `gammity_audit_records_dropped_total`. `settings.audit` has `enabled` and
  `retention_days` (default 365). `GET /api/v1/audit` (administrators only) filters by time, actor, action and
  target and pages with a cursor; the dashboard has an Audit log tab in Config with filters and an expandable diff.
  See docs/operations.md.
- Transcoding configuration and capability probe (the first part of the transcoder; the ffmpeg command builder and
  process supervision follow, so a `transcode` input validates but delivers no data yet). New top-level
  `transcoders[]` (one ffmpeg process per ladder: `source` stream, `renditions[]` with `video` as `"copy"` or an
  encoder setup, `audio` and `audio_tracks[]`, `logo`, `burn[]`, `hw`, `device`, `deinterlace`, `crop`, `gop_s`,
  `fps`, `on_full`, ...), reusable `transcode_profiles[]` that a transcoder names and overrides field by field,
  `settings.transcoding` (`max_processes`, `nice`, per-GPU limits) and an input type `transcode` that makes a
  rendition a stream. Validation covers ids, references, loops (a transcoder feeding on its own output), even
  dimensions, rate-control and per-codec value ranges, 10-bit rules, files for logos and fonts inside `data_dir`,
  and `encoder_options` keys and values (no option that writes files or changes inputs, outputs or filters).
  `GET /api/v1/transcoding/capabilities` reports what this node's ffmpeg and GPUs can do: the version, encoders,
  decoders, filters and hardware acceleration methods, the NVIDIA GPUs (`nvidia-smi`) and DRM render nodes, a short
  test encode per device and encoder with a 5 s timeout, and whether AV1 can be muxed into MPEG-TS; it needs no GPU,
  a failing device does not hide the others, and `POST .../refresh` probes again. Hardware paths are untested on
  hardware. See docs/transcoding.md and examples/transcode.json.
- AES-128 encryption of HLS outputs: `"encryption": { "method": "aes-128", "rotate_s": 3600 }` on an `hls` output
  encrypts every TS segment, or every fMP4 media segment, once when it is made (AES-128-CBC, PKCS#7, the media
  sequence number as IV) and keeps only the ciphertext; init and WebVTT segments stay clear. Keys rotate by time
  (`rotate_s`, 0 for one key) and are derived with HMAC-SHA256 from one secret per installation,
  `<data_dir>/keys/hls.key` (created on first use, mode 0600). The playlists name `key/{period}.key` with the
  client's token; the key endpoint answers 16 bytes (`no-store`) after the same access check as a segment, only for
  periods the window uses, and counts towards the client's session. The output status shows `encryption` and the
  current key period; the validation warns when no HTTPS listener has the `play` role. It stops casual copying, not
  a determined viewer (no DRM). Works with `on_demand`. See docs/hls.md.
- RTMP pull and push. An input `{ "type": "rtmp", "mode": "caller", "url": "rtmp://host/app/stream?key=..." }` connects
  to an RTMP or RTMPS server, plays the stream and turns H.264/H.265 and AAC into a transport stream like the
  listener input does; it reconnects with a backoff, and `timeout_s` without media is a failure, so failover works.
  A new output `{ "type": "rtmp", "url": "rtmp://a.rtmp.youtube.com/live2", "key": ..., "reconnect_s": ... }`
  pushes a stream to YouTube, Twitch or another gammity: H.264 as classic RTMP, H.265 as enhanced RTMP, AAC; it sends
  `onMetaData`, sequence headers and starts at a keyframe, sends new sequence headers when an input switch changes the
  codecs, reconnects after a loss, and closes a server that does not take the data (a slow consumer) without holding up
  the stream. A stream with MPEG-2 video or MP2/AC-3 audio gives the output status `unsupported_codec`. Stream keys are
  secrets: masked in the API, never logged. See docs/rtmp.md.
- Alert routing: one event pipeline with several sinks. New exporter types `slack` (an incoming webhook URL as a
  secret; Mattermost and Discord's Slack-compatible endpoint work as well) and `telegram` (`bot_token` as a secret,
  `chat_id`; Bot API `sendMessage`, a `429` answer is waited out as Telegram asks). The `webhook` exporter and the new ones share
  `events`, `errors_threshold`, `timeout_s`, `retries`, `queue` and the new `cooldown_s` (minimum seconds between
  two events of one kind for one stream) and `template`: text with `{{field}}` placeholders (`event`, `stream`,
  `stream_name`, `input`, `from`, `reason`, `value`, `time`, `host`, `version`, `url`; values are JSON-escaped
  where the body is JSON, an unknown field is a validation error). The webhook also gets `content_type`, and
  `monitoring.dashboard_url` makes `{{url}}` a link to the stream. The events `rtmp_publish_start` and
  `rtmp_publish_end` can be sent (only when listed in `events`). `POST /monitoring/exporters/{id}/test` sends a
  clearly marked test message through one exporter and returns the delivery result, `GET /monitoring` shows what
  each exporter delivered, and Settings, Monitoring has a status table with a *Send test* button. Webhook requests
  are unchanged for existing configs. Secrets (the Slack URL, the bot token) are hidden in the API and the
  dashboard and never logged or shown in error messages. See docs/alerts.md.
- E-mail alerts: an exporter of type `email` submits plain-text mail to an SMTP server (`host`, `port`, `tls`:
  `starttls` (default, port 587; a server without `STARTTLS` is an error, never a clear text fallback), `tls`
  (implicit, 465) or `none` (flagged); `username` and `password` for `AUTH PLAIN` or `LOGIN`; `from`, `to[]`,
  `subject` and `template`). Server certificates and names are verified. Events within 10 seconds are combined into
  one message (the subject of the first, a line per event); messages have a `Date`, a `Message-ID`, UTF-8 encoded
  headers and cannot be given extra headers by event text. It uses the `lettre` crate with rustls on the `ring`
  provider (no OpenSSL, native-tls or aws-lc). See docs/alerts.md.
- GeoIP country rules. `settings.geoip.database` names a MaxMind-format database that you supply (GeoLite2 or DB-IP
  Lite; gammity ships none and never downloads one). It is read into memory with the pure-Rust `maxminddb` crate and
  read again when the file changes (checked every 10 minutes and on every config reload). A policy (`auth.play`,
  `streams[].play`, `outputs[].play`, publishers too) gets `countries: { allow, deny, unknown }` with upper case
  ISO 3166-1 alpha-2 codes, checked right after the address lists: `deny` wins, a non-empty `allow` must contain the
  country, and `unknown` (`allow` by default) decides for private, loopback and unlisted addresses and when no database
  is loaded. A refusal is a `403` with the reason `country_not_allowed`, and the policy's `promo` still applies.
- A top-level `packages[]` list (`id`, `name`, `countries`) gives the packages of `streams[].packages` a display name and
  country rules; a stream passes when its client satisfies at least one of its packages that define rules. Packages
  still work as plain names without an entry.
- The country of a client is recorded: in live sessions (`country` in the API and a Country column on the Sessions page),
  in the session records (also when `record_ip` is off), in the CSV export (last column), and sent to HTTP backends as
  the field `country` and to middleware backends as `X-Gammity-Country`. The statistics API filters by
  `country=NL,BE` (`none` for unknown) and groups by `country`; the statistics tab shows a "By country" block.
- `GET /api/v1/geoip`: the path, type, build date and state (loaded or failed) of the database.

### Changed

- Dashboard: restructured and restyled, light only. A narrow icon rail on the left (Streams, Statistics, Config,
  DVB adapters, Mosaic, EPG, CAS, Logs, and Servers when `ui.servers` lists servers; the hamburger expands it to show
  labels) replaces the top bar and its pages, each page has a title or breadcrumb with a status pill (version,
  streams online, clients, in and out Mbit/s, uptime) and tabs for the pages of its section, the streams list is a
  table with status filters, sorting and pagination, the stream page has Overview, Input, Processing, Output, EPG, Auth,
  CAS, Analysis, Play sessions, Logs and Advanced tabs with the playback addresses of every output, and a sticky footer
  with Delete and Save, and the Config section groups the settings in two-column cards. The dark theme and its toggle
  are gone, and the dashboard no longer loads the Barlow fonts. Old addresses keep working.

### Fixed

- RTMP push output: an input switch with a timestamp jump starts one new timeline for audio and video, keeping their
  offset; folding the jump per track caused a lip-sync error.
- RTMP ingest: a second `publish` on an admitted connection is refused instead of stalling the connection until the
  media timeout.
- RTMP ingest: a backlog of more than 5 s whose only keyframe is the oldest frame waiting is dropped (video waits for
  the next keyframe) instead of dropping nothing and resetting the pacing on every frame.

### Security

- RTMP server: an unauthenticated client can no longer make gammity allocate gigabytes. Until a publish is admitted,
  messages are limited to 64 KiB, partly received messages to 128 KiB and commands to 1024 AMF values (data messages
  are not decoded); admitted publishers may send media up to 8 MiB and commands and `onMetaData` up to 1 MiB. The AMF
  decoder has a value budget and never reserves memory from a count the peer announces, and the chunk reader grows a
  partial message as its chunks arrive instead of reserving the announced length.
- RTMP server: at most half of `max_connections` may be in admission, so connections that never publish cannot lock
  reconnecting publishers out; `max_connections_per_ip` counts an IPv6 /64 (and an IPv4-mapped address as IPv4) as one
  client.
- RTMP server: 5 failed publishes (unknown name or wrong key) from one client network within a minute refuse it for
  the rest of that minute; an unknown name and a wrong key get the same answer (`NetStream.Publish.Unauthorized`), so
  names cannot be probed. Stream keys shorter than 16 characters get a validation warning.
- RTMP: the stream key no longer shows in `Debug` output of RTMP URLs and client settings, nor in the
  `NetStream.Publish.Start` description.
- HLS encryption: the secret is written through a temporary file with a random name (a stale file of a crashed PID 1
  in a container no longer fails the next start), and a secret or key directory open to other users is logged as a
  warning.

## [0.2.0] - 2026-11-29

### Added

- RTMP ingest: OBS, encoders and ffmpeg publish H.264 or H.265 (enhanced RTMP) with AAC to gammity. A new top-level
  `rtmp` section starts one RTMP server (`listeners`, optionally RTMPS with `tls`; `app`, default `live`; connection
  limits), and an input `{ "type": "rtmp", "mode": "listener", "name": ..., "key": ... }` receives what is published
  to `rtmp://host/live/<name>?key=<key>` (OBS: server `rtmp://host/live`, stream key `<name>?key=<key>`) and turns it
  into a transport stream for every output. The stream key is a secret compared in constant time; publishers can
  also be checked by `allow`/`deny` and access backends (`inputs[].publish`, `auth.publish`, protocol
  `rtmp_publish`, with `token`, `user` and `password` from the stream key's query). One publisher per name; a
  publisher that sends faster than real time is paced and dropped to the newest keyframe after 5 s of backlog.
  `GET /rtmp` and `DELETE /rtmp/publishers/{id}`, the events `rtmp_publish_start` and `rtmp_publish_end`, the metric
  `gammity_rtmp_publishers`, and an RTMP panel on the stream's Inputs tab (server URL and stream key to copy, the
  connected publisher) and an "RTMP server" settings page in the dashboard. A changed `rtmp` section restarts only
  the RTMP server. See docs/rtmp.md.
- On-demand HLS and DASH outputs: `on_demand: true` (with `idle_s`, default 120) on an `hls` or `dash` output
  runs the segmenter only while somebody watches. It holds no segments until the first request; that request
  waits (at most `2 * segment_s + 5` seconds, concurrent requests share the wait) for the first segments, and
  after `idle_s` without a request every segment is freed. A restart keeps the media sequence increasing and
  starts a new discontinuity (new period in fMP4 and DASH, same `availabilityStartTime`). The output shows
  `idle` while it is stopped. The default stays `false`; `gammity import` now creates `on_demand: true` HLS
  outputs for Astra's `http_play_hls`, which is meant for occasional viewers. See docs/operations.md.

### Changed

- The `no_data` failover condition no longer fires on a one second stall of a network input. The window is now
  configurable (`settings.failover.no_data_after_ms` and `streams[].backup.no_data_after_ms`, 200 to 30000 ms,
  applied live) and defaults to 2000 ms for `http`, `hls`, `srt` and `rtsp` inputs and 1000 ms for `udp`, `dvb`,
  `file`, `image` and `stream` inputs; an explicit value applies to all inputs. On HTTP sources this removes
  most of the "input unavailable cause=no_data" blips that recovered within a fraction of a second.
- Backup inputs are cold by default and silent while they are not on air. `warm_on_degraded` now defaults to
  `false`: a backup is started only when the input on air is really failing (`start_delay_s`), not for a short
  blip or a burst of continuity errors; set `warm_on_degraded: true` or `warm_standby: true` to keep the old
  behaviour. An input that is not on air no longer logs its own health or reconnects above debug level (no
  "input unavailable/available", no "lost, retrying" lines for UDP, HTTP, HLS, SRT or RTSP sources); the API,
  dashboard and metrics still show it. An input on air that keeps failing to reconnect logs the first loss
  and then one "still retrying" line per minute instead of every attempt.

### Fixed

- Idle SRT listeners no longer burn CPU. libsrt's receive worker (one `SRT:RcvQ:w` thread per bound port)
  read with a blocking `recvmsg` and a 100 µs receive timeout, so on Linux it woke up every kernel tick: with
  92 SRT listener outputs and no receivers that was about 40,000 wake-ups per second and more than half a
  core. The vendored libsrt is patched so that a multiplexer without connected or connecting sockets waits in
  `poll()` until a packet or a wake-up arrives (at most 1 s); connected sockets keep the upstream timing.
  The same 92 idle listeners now cost 92 wake-ups per second and no measurable CPU.

## [0.1.1] - 2026-11-29

### Added

- `gammity service install | uninstall | status`: installs the running binary as the systemd service
  `gammity` in one command (binary, system user, config directory, starter config with a generated admin
  password, unit file, socket buffer sysctl, enable and start), safe to run again. `uninstall` removes the unit;
  `--purge` also removes config, data, binary and user. `status` exits 0 when the service is active, 3 when not.
- One-line installer: `curl -fsSL https://gammity.com/install.sh | sh` downloads the latest release for x86_64
  or aarch64, checks it against `SHA256SUMS` (and the minisign signature when `minisign` is installed), installs
  the binary and, after asking (default yes), runs `gammity service install`. Running it again upgrades. The
  script is `packaging/install.sh` and is checked with shellcheck in CI.

## [0.1.0] - 2026-11-29

The first release. gammity receives MPEG-TS from network sources and DVB tuners, processes it and sends it
out again, from one static Linux binary with an embedded dashboard and one JSON config file.

### Added

- Inputs: UDP and multicast (with source-specific multicast), HTTP-TS, HLS, SRT (caller and listener), RTSP,
  files, DVB tuners (satellite, terrestrial, cable, with scanning), still images as a "no signal" slate, and
  other gammity streams.
- Outputs: UDP and multicast with a paced sender, HTTP-TS, HLS, DASH, SRT, a preview for the dashboard and DVB
  modulators (experimental).
- Failover between inputs, passive or active, with seamless switches: the backup is warmed up first and takes
  over on a keyframe with continuous timestamps. A degraded input (continuity errors, low bitrate) starts its
  backup early.
- Processing: PID filtering and remapping, service selection, a multiplexer that builds an MPTS
  from several streams, and a TS analyzer (continuity, PCR, PSI/SI, bitrates) per stream.
- Conditional access: BISS descrambling and scrambling, newcamd softcams, and a DVB Simulcrypt head-end. All
  of it is off unless the config turns it on.
- Subtitles: teletext and CEA-608 as WebVTT in HLS and DASH, DVB bitmap subtitles as text through OCR
  (`gammity models fetch`), TTML in DASH, SRT downloads, and teletext or DVB subtitle PIDs inserted into TS
  outputs.
- SCTE-35: cue pass-through, HLS `EXT-X-DATERANGE` and `EXT-X-CUE-OUT`/`-IN` markers, DASH `EventStream`, and
  manual ad breaks behind `settings.manual_ad_breaks`.
- Quality monitoring with ffmpeg: black or frozen picture, silence and EBU R128 loudness.
- EPG from XMLTV sources and DVB EIT, served as XMLTV and inserted into TS outputs.
- Access control: users with roles, API tokens, signed play URLs, packages, IP networks and HTTP or middleware
  backends.
- Per-session viewing statistics in daily files, with a Statistics tab, an API and a CSV export.
- Monitoring: Prometheus `/metrics`, webhooks, InfluxDB and Zabbix.
- The dashboard: streams, multiplexes, adapters, sessions, logs and every setting, editable in place while
  streams run. Saving a change restarts only what it affects, and the review dialog says beforehand what will
  restart. Lists have bulk actions.
- `gammity import astra` converts a Cesbo Astra config (JSON or Lua) and reports what it could not map; the
  same import is under Settings > Tools in the dashboard.
- `gammity update` installs a newer release from GitHub after checking its minisign signature and checksum,
  and `gammity update --rollback` puts the previous binary back.
