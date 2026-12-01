//! Descrambling on the packet path.
//!
//! [`DescrambleStage`] sits right after `select` ([`StageSlot::AfterSelect`]) and works on
//! input PIDs. Per batch:
//!
//! 1. ECM packets (the PIDs of [`CaPlan`]) go through a section assembler; an ECM section
//!    (table id 0x80/0x81) with new content goes to the key provider (a softcam later; BISS
//!    needs none).
//! 2. With `shift_ms` the whole stream first passes a [`delay`] line, so a slow CAM is in time.
//! 3. Scrambled packets (`transport_scrambling_control` 10 = even, 11 = odd) are routed to
//!    their key slot (per elementary-stream PID, else the default slot) and descrambled per
//!    slot in one call to `gammity_csa` (in place when one slot covers the whole window, else
//!    gathered into a reused scratch buffer). The keys of a slot are loaded once per batch,
//!    lock-free.
//! 4. A key must prove itself (CAS-AD-5): until a descrambled copy of a packet that starts a
//!    PES packet on a video or audio PID begins with `00 00 01`, that parity counts as missing
//!    a key. Once in use, ten misses in a row mark the key as wrong (`bad_key`) and tell the
//!    provider. Key changes from the source whose key proved itself in the slot (the same
//!    softcam and ECM PID, [`KeyState::source`](crate::KeyState::source)) are trusted
//!    provisionally (lead decision 6): used at the parity switch, even in the middle of a PES
//!    packet, and confirmed by the next PES start; a wrong one falls back to `bad_key` within
//!    the same threshold and the source loses its trust. The first key of a slot, a key after
//!    `bad_key` and a key from another source are checked first.
//! 5. Scrambled packets without a usable key follow `on_missing_key`: dropped (default) or
//!    passed unchanged.
//!
//! The stage counts into [`DescrambleStats`] and judges per second whether the input stayed
//! scrambled (at least 10% of its scrambled packets undescrambled); that judgement is the
//! input's [`HealthSignal`](gammity_core::HealthSignal) for the failover (CAS-AD-7). On an
//! input switch it takes the settings of the new input and empties assembler and delay line.
//! No locks, no await and no allocation per packet.
//!
//! [`StageSlot::AfterSelect`]: gammity_core::StageSlot::AfterSelect
//! [`CaPlan`]: gammity_core::CaPlan

pub mod biss;
mod delay;
mod stage;

use std::sync::Arc;
use std::time::Duration;

use gammity_config::model::{Descramble, Softcam};
use gammity_core::{CaSelect, HealthSignal};
use gammity_csa::KeyPair;

pub use stage::{
    BAD_KEY_AFTER, DescrambleFactory, DescrambleStage, HEALTH_WINDOW, InputDescramble,
    SCRAMBLED_SHARE_PERCENT,
};

use crate::cam::{CamInputSpec, CamInputStats, CamService};
use crate::key::{FixedKey, KeyProvider};
use crate::status::{DescrambleMode, DescrambleStats};

/// What [`from_config`] builds for one input.
#[derive(Debug)]
pub struct BuiltDescramble {
    /// Settings of the stage for this input.
    pub input: InputDescramble,
    /// What the selector must collect from the CA data.
    pub select: CaSelect,
    /// A problem worth a warning (never contains key material).
    pub warning: Option<String>,
    /// Softcam counters of a `cam` input (for the API).
    pub cam: Option<Arc<CamInputStats>>,
}

/// Where a `cam` input gets its control words: the process's softcam service and the ids of
/// the stream and input (for status and logs).
#[derive(Debug, Clone, Copy)]
pub struct CamContext<'a> {
    /// The softcam service.
    pub service: &'a CamService,
    /// Stream id.
    pub stream: &'a str,
    /// Input id.
    pub input: &'a str,
}

/// Builds the descrambling of one input from its (effective) `descramble` setting.
/// `softcams` is the config's `softcam[]` (for the CAID, EMM, `shift_ms` and `skip_ecm` of a
/// `cam` input); `cam` is the softcam service (`None` when there is none: a `cam` input then
/// gets no keys).
pub fn from_config(
    descramble: &Descramble,
    softcams: &[Softcam],
    cam: Option<CamContext<'_>>,
    stats: Arc<DescrambleStats>,
    signal: HealthSignal,
) -> BuiltDescramble {
    let mut warning = None;
    let mut cam_stats = None;
    let (mode, on_missing_key, provider, supported, select, shift): (
        _,
        _,
        Arc<dyn KeyProvider>,
        _,
        _,
        _,
    ) = match descramble {
        Descramble::Biss(b) => {
            let key = b
                .key
                .resolve()
                .map_err(|e| e.to_string())
                .and_then(|k| biss::mode1_key(&k, b.checksum).map_err(|e| e.to_string()));
            let provider = match key {
                Ok(key) => FixedKey::new(KeyPair::same(key)),
                Err(e) => {
                    warning = Some(format!("BISS key unusable: {e}"));
                    FixedKey::none()
                }
            };
            (
                DescrambleMode::Biss,
                b.on_missing_key,
                Arc::new(provider),
                true,
                CaSelect::default(),
                Duration::ZERO,
            )
        }
        Descramble::BissE(b) => {
            let key = match (b.esw.resolve(), b.id.resolve()) {
                (Ok(esw), Ok(id)) => biss::mode_e_key(&esw, &id).map_err(|e| e.to_string()),
                (Err(e), _) | (_, Err(e)) => Err(e.to_string()),
            };
            let provider = match key {
                Ok(key) => FixedKey::new(KeyPair::same(key)),
                Err(e) => {
                    warning = Some(format!("BISS-E key unusable: {e}"));
                    FixedKey::none()
                }
            };
            (
                DescrambleMode::BissE,
                b.on_missing_key,
                Arc::new(provider),
                true,
                CaSelect::default(),
                Duration::ZERO,
            )
        }
        Descramble::Cam(c) => {
            let named: Vec<&Softcam> = c
                .cams
                .iter()
                .filter_map(|id| softcams.iter().find(|s| &s.id == id))
                .collect();
            let first = named.first().copied();
            let caid = c.caid.or(first.and_then(|s| s.caid));
            let shift_ms = c.shift_ms.or(first.map(|s| s.shift_ms)).unwrap_or(0);
            let skip_ecm = c.skip_ecm.or(first.map(|s| s.skip_ecm)).unwrap_or(0);
            let emm = named.iter().any(|s| s.enabled && s.emm);
            let provider: Arc<dyn KeyProvider> = match cam {
                Some(ctx) => {
                    let p = ctx.service.provider(CamInputSpec {
                        skip_ecm: skip_ecm.min(100),
                        emm,
                        mode: c.mode,
                        fails_to_switch: c.failover_after,
                        return_after: c.return_after_s.map(|s| Duration::from_secs(u64::from(s))),
                        ..CamInputSpec::new(ctx.stream, ctx.input, c.cams.clone())
                    });
                    cam_stats = Some(Arc::clone(p.stats()));
                    p
                }
                None => {
                    warning = Some("no softcam service: no control words".to_owned());
                    Arc::new(FixedKey::none())
                }
            };
            if named.iter().all(|s| !s.enabled) {
                warning = Some("every softcam of this input is disabled".to_owned());
            }
            (
                DescrambleMode::Cam,
                c.on_missing_key,
                provider,
                true,
                CaSelect {
                    caids: caid.map(|c| c.0).into_iter().collect(),
                    ecm_pid: c.ecm_pid,
                    emm,
                },
                Duration::from_millis(u64::from(shift_ms.min(10_000))),
            )
        }
        Descramble::Off(_) => {
            // The wiring never builds a stage for `none` (the effective descrambling is "off").
            warning = Some("descrambling is switched off (type none)".to_owned());
            (
                DescrambleMode::Biss,
                gammity_config::model::OnMissingKey::Pass,
                Arc::new(FixedKey::none()),
                false,
                CaSelect::default(),
                Duration::ZERO,
            )
        }
        Descramble::Ci(_) => {
            warning = Some(
                "ci descrambling runs in the CI module of the adapter, not in a stage".to_owned(),
            );
            (
                DescrambleMode::Ci,
                gammity_config::model::OnMissingKey::Pass,
                Arc::new(FixedKey::none()),
                false,
                CaSelect::default(),
                Duration::ZERO,
            )
        }
    };
    BuiltDescramble {
        input: InputDescramble {
            mode,
            provider,
            on_missing_key,
            shift,
            supported,
            stats,
            signal,
        },
        select,
        warning,
        cam: cam_stats,
    }
}
