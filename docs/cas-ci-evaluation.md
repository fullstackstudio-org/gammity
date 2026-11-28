# Evaluation: an external EN 50221 stack for DVB-CI

Decision: gammity uses its **own** EN 50221 host stack in `gammity-cas::ci`, behind the `CiCam`/`CiService` facade.
The external crates below are not a dependency (also not a dev-dependency). Recorded on 2026-11-28.

## Criteria

The same criteria as for the CSA backend, applied to a protocol stack (the exception for EN 50221 in the CAS design):

1. Licence in the allowlist of `deny.toml`, so the binary stays Apache-2.0 OR MIT.
2. No C code and no C dependency; static musl build.
3. The source can be read in full by the implementer and the reviewer, and stays stable once pinned (`=x.y.z`).
4. It fits gammity instead of bringing its own world: no second TS/SI layer next to `gammity-ts`, no own task or I/O
   model next to the adapter tasks, so that time-outs, recovery and the `ca_pmt` list follow our adapter events
   (PMT versions, retunes) and status.
5. It is testable without hardware against a fake module.

## Candidates

Both crates come from the same repository (`fishloa/rust-broadcast`) and were assessed from their crates.io metadata
and README (versions 0.14.0 and 0.22.0 at the time). Their source was **not** reviewed, because they fail criteria 3
and 4 already on what the metadata shows.

| | `dvb-ci` 0.14.0 | `dvb-ci-runtime` 0.22.0 |
|---|---|---|
| What | APDU and resource objects, session and transport PDUs, a `ca_pmt` builder from a `dvb-si` PMT | Device I/O, TPDU/SPDU poll loop, resource state machines, hot plug, the TS loop through a CI card |
| Licence | MIT OR Apache-2.0 (criterion 1 met) | MIT OR Apache-2.0 (criterion 1 met) |
| Dependencies | `broadcast-common`, `dvb-si`, `mpeg-ts`, `thiserror` | the same plus `dvb-ci`; `rustix` and `clap` with feature `linux` |
| History | 16 releases between June and November 2026 | 30 releases between June and November 2026 |
| MSRV | | 1.95 |
| Scope | | EN 50221 resources only, no CI Plus (matches our scope) |

Findings:

- **Criterion 4 fails.** Both crates build on their own TS and SI crates (`mpeg-ts`, `dvb-si`, `broadcast-common`):
  a second packet and table layer in the binary next to `gammity-ts`, and the `ca_pmt` builder takes their PMT type,
  not our raw sections. The runtime brings its own poll loop and hot-plug notifications; our adapter tasks, the
  `CaHook` of DVB-AD-10 and the status model would sit beside it instead of driving it. This is the reason the CAS
  design builds protocols itself (CAS-AD-2).
- **Criterion 3 fails for now.** About 30 releases in five months, with breaking version bumps every few weeks; a pin
  would need a full re-review at almost every update. Together with three support crates the code to read is several
  times the size of what gammity needs.
- Criteria 1, 2 and 5 look fine on paper (permissive licence, pure Rust, in-memory mocks), but do not outweigh the
  above.

## What we built instead

About 1,500 lines in `crates/gammity-cas/src/ci/`, written from ETSI EN 50221 and the kernel UAPI `linux/dvb/ca.h`
(no GPL or LGPL source was consulted; in particular not the en50221 library of linuxtv dvb-apps):

- `codec.rs`: length fields, TPDUs, SPDUs, APDUs, `ca_pmt` from a raw PMT section, `date_time`, `application_info`,
  `ca_info`, MMI texts; panic-free on hostile input.
- `host.rs`: `CiHost`, the host side as a sans-IO state machine on a caller clock (slot, transport connection,
  sessions, resource manager, application information, CA support with the `ca_pmt` list, date-time, minimal MMI).
- `service.rs`: `CiService` (the `CaHookFactory` of the adapter manager) and one CAM thread per adapter with `ci`.
- `fake.rs`: `FakeCam`, the module side, used by the tests and the fake DVB backend.

The CA device itself is reached through the backend trait of `gammity-dvb` (`TunerBackend::open_ca`, the `CaDevice`
trait; Linux: `CA_RESET`, `CA_GET_SLOT_INFO`, `read`/`write` of link-layer messages, the only `unsafe` in `sys.rs`).

Should a mature, stable stack appear later, it can replace `codec.rs` and `host.rs` behind the same facade.
