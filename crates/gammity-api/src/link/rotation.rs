//! Rotating the key of a link peer without anyone typing it (task 18.6).
//!
//! The key of a peering lives on both sides: in the publisher's `link.peers[]` and in the
//! subscriber's `link.upstreams[]`. Either side may start a rotation; the new key travels
//! over the authenticated link (`POST /link/v1/rotate`, signed like every link request),
//! sealed with a key derived from the key that signed the request, so it is never readable
//! on the wire, not even over plain HTTP.
//!
//! - **The publisher rotates** ("Rotate key" on a peer): it moves the key to `previous_key`
//!   and writes a new `key`; both are accepted. The subscriber asks every
//!   [`POLL_EVERY`] (and at once when `hello` says `rotate`) with its key; a request
//!   verified with the old key gets the new one, sealed with the old one. The subscriber
//!   writes it (the old one becomes its `previous_key`), confirms with a request signed with
//!   the new key, and drops the old one; on that confirmation (or any `hello` signed with
//!   the new key) the publisher drops `previous_key`.
//! - **The subscriber rotates** ("Rotate key" on an upstream): it sends the new key sealed
//!   with the current one (`propose`); the publisher writes it as above and answers; the
//!   subscriber writes it and confirms with it.
//!
//! The state of a rotation is the config itself (`previous_key` on either side), so a
//! restart of either side in the middle simply goes on: the subscriber keeps confirming
//! while it has a `previous_key`. Keys from an environment variable are not rotated here.
//! A key is changed where its entry is written (`nodes[]` or `link.peers` / `link.upstreams`;
//! see `gammity_config::nodes::edit`).

use std::collections::HashSet;
use std::sync::{Mutex, OnceLock, PoisonError};
use std::time::Duration;

use axum::body::Bytes;
use axum::extract::State;
use axum::http::StatusCode;
use axum::response::{IntoResponse, Response};
use axum::{Extension, Json};
use gammity_config::MutationError;
use gammity_config::model::{LinkPeer, LinkUpstream, MIN_LINK_KEY_LEN};
use gammity_config::nodes;
use gammity_config::secret::Secret;
use serde::{Deserialize, Serialize};
use serde_json::json;
use tokio_util::sync::CancellationToken;

use super::client::HttpUpstreamApi;
use crate::ApiState;
use crate::pairing::{describe_error, write_config};
use crate::peer::auth::{KeySlot, LINK, Secrets};
use crate::peer::seal::Sealer;
use crate::peer::{PeerSender, PeerSlot};

/// How often the subscriber asks each upstream whether it rotated the key.
pub const POLL_EVERY: Duration = Duration::from_secs(15);
/// How often the subscriber works through hints and unfinished rotations.
pub const TICK: Duration = Duration::from_secs(3);

/// The body of `POST /link/v1/rotate`.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct RotateBody {
    /// A new key from the subscriber, sealed with the key that signs the request (URL-safe
    /// base64).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub propose: Option<String>,
    /// The request is signed with the new key: the publisher may drop the old one.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub confirm: bool,
}

/// The answer of `POST /link/v1/rotate` (always `200`, signed).
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct RotateAnswer {
    /// Whether the request was carried out.
    pub ok: bool,
    /// Why not.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    /// The publisher's new key for this peer, sealed with the key that signed the request.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key: Option<String>,
}

fn answer(r: Result<Option<String>, String>) -> Response {
    let body = match r {
        Ok(key) => RotateAnswer {
            ok: true,
            error: None,
            key,
        },
        Err(e) => RotateAnswer {
            ok: false,
            error: Some(e),
            key: None,
        },
    };
    Json(body).into_response()
}

/// What a sealed key is called: bound to the peer id.
fn kind(peer: &str) -> String {
    format!("link-key/{peer}")
}

fn sealer(key: &str) -> Result<Sealer, String> {
    Sealer::new(
        LINK,
        Secrets {
            current: key.as_bytes(),
            previous: None,
            next: None,
        },
    )
    .map_err(|e| e.to_string())
}

fn seal(with: &str, peer: &str, plain: &str) -> Result<String, String> {
    sealer(with)?
        .seal(plain.as_bytes(), &kind(peer), 0)
        .map(|b| crate::secrets::base64url(&b))
        .map_err(|e| e.to_string())
}

fn open(with: &str, peer: &str, sealed: &str) -> Result<zeroize::Zeroizing<String>, String> {
    let bytes = crate::secrets::base64url_decode(sealed).ok_or("malformed sealed key")?;
    let plain = sealer(with)?
        .open(&bytes, &kind(peer), 0)
        .map_err(|e| e.to_string())?;
    let key = String::from_utf8(plain).map_err(|_| "malformed sealed key")?;
    if key.len() < MIN_LINK_KEY_LEN {
        return Err(format!(
            "the new key is shorter than {MIN_LINK_KEY_LEN} characters"
        ));
    }
    Ok(zeroize::Zeroizing::new(key))
}

fn literal(s: &Secret) -> Option<String> {
    s.literal().map(str::to_owned)
}

// ---- the publisher -----------------------------------------------------------------------

/// `POST /link/v1/rotate` (behind the link guard, which verified the peer).
pub(crate) async fn serve(
    State(api): State<ApiState>,
    Extension(sender): Extension<PeerSender>,
    slot: Option<Extension<PeerSlot>>,
    body: Bytes,
) -> Response {
    let config = api.config().config();
    let Some(peer) = config.link.peer(&sender.0).cloned() else {
        return super::not_found();
    };
    let slot = slot.map(|Extension(s)| s.0);
    let Ok(req) = serde_json::from_slice::<RotateBody>(&body) else {
        return crate::peer::refuse(
            StatusCode::BAD_REQUEST,
            "invalid",
            "invalid rotation request",
        );
    };
    if req.confirm {
        if slot != Some(KeySlot::Current) {
            return answer(Err("confirm with the new key".to_owned()));
        }
        return answer(retire(&api, &peer.id).await.map(|()| None));
    }
    if let Some(sealed) = req.propose {
        if slot != Some(KeySlot::Current) {
            return answer(Err("propose with the current key".to_owned()));
        }
        if peer.previous_key.is_some() {
            return answer(Err(
                "a rotation is waiting on this side: fetch the new key first".to_owned(),
            ));
        }
        let Some(current) = literal(&peer.key) else {
            return answer(Err(
                "the key of this peer comes from an environment variable on the publisher"
                    .to_owned(),
            ));
        };
        let new = match open(&current, &peer.id, &sealed) {
            Ok(k) => k,
            Err(e) => return answer(Err(e)),
        };
        let id = peer.id.clone();
        let result = write_config(
            &api,
            &format!("link:{id}"),
            "link.peer_rotate",
            json!({ "peer": id, "by": "peer" }),
            move |c| {
                nodes::edit::<LinkPeer, _>(c, &id, |p| {
                    if literal(&p.key).as_deref() == Some(new.as_str()) {
                        return Ok(());
                    }
                    if literal(&p.key).as_deref() != Some(current.as_str()) {
                        return Err(MutationError::rejected(
                            409,
                            "changed",
                            "the key changed meanwhile",
                        ));
                    }
                    p.previous_key = Some(std::mem::replace(&mut p.key, Secret::new(new.as_str())));
                    Ok(())
                })
                .unwrap_or_else(|| {
                    Err(MutationError::rejected(
                        404,
                        "unknown_peer",
                        "the peer is gone",
                    ))
                })
            },
        )
        .await;
        return answer(result.map(|()| None).map_err(|e| describe_error(&e)));
    }
    // A fetch: a peer that still signs with the old key gets the new one.
    if slot == Some(KeySlot::Previous)
        && let (Some(new), Some(old)) = (
            literal(&peer.key),
            peer.previous_key.as_ref().and_then(literal),
        )
    {
        return answer(seal(&old, &peer.id, &new).map(Some));
    }
    answer(Ok(None))
}

/// Drops the `previous_key` of peer `id` (the peer signs with the new key).
async fn retire(api: &ApiState, id: &str) -> Result<(), String> {
    let id = id.to_owned();
    let detail = json!({ "peer": id });
    write_config(
        api,
        &format!("link:{id}"),
        "link.peer_rotate_done",
        detail,
        move |c| {
            nodes::edit::<LinkPeer, _>(c, &id, |p| p.previous_key = None);
            Ok(())
        },
    )
    .await
    .map_err(|e| describe_error(&e))
}

fn retiring() -> &'static Mutex<HashSet<String>> {
    static SET: OnceLock<Mutex<HashSet<String>>> = OnceLock::new();
    SET.get_or_init(Mutex::default)
}

/// Drops the `previous_key` of peer `id` in the background (once at a time per peer): its
/// `hello` was signed with the new key.
pub(crate) fn retire_in_background(api: &ApiState, id: &str) {
    if !retiring()
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .insert(id.to_owned())
    {
        return;
    }
    let api = api.clone();
    let id = id.to_owned();
    tokio::spawn(async move {
        if let Err(e) = retire(&api, &id).await {
            tracing::warn!(peer = %id, "cannot finish the key rotation: {e}");
        } else {
            tracing::info!(peer = %id, "link key rotation finished: the old key is gone");
        }
        retiring()
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .remove(&id);
    });
}

/// "Rotate key" on peer `id` (publisher side): a new key, the old one accepted until the peer
/// switched.
pub async fn rotate_peer(api: &ApiState, id: &str) -> Result<(), String> {
    let config = api.config().config();
    let peer = config.link.peer(id).ok_or("no such peer")?;
    if peer.previous_key.is_some() {
        return Err("a rotation of this peer's key is under way already".to_owned());
    }
    let current =
        literal(&peer.key).ok_or("the key comes from an environment variable: rotate it there")?;
    let new = crate::secrets::generate().ok_or("no random bytes available")?;
    let id = id.to_owned();
    write_config(
        api,
        "rotation",
        "link.peer_rotate",
        json!({ "peer": id, "by": "publisher" }),
        move |c| {
            nodes::edit::<LinkPeer, _>(c, &id, |p| {
                if literal(&p.key).as_deref() != Some(current.as_str()) || p.previous_key.is_some()
                {
                    return Err(MutationError::rejected(
                        409,
                        "changed",
                        "the key changed meanwhile",
                    ));
                }
                p.previous_key = Some(std::mem::replace(&mut p.key, Secret::new(new.as_str())));
                Ok(())
            })
            .unwrap_or_else(|| Err(MutationError::rejected(404, "unknown_peer", "no such peer")))
        },
    )
    .await
    .map_err(|e| describe_error(&e))
}

// ---- the subscriber ----------------------------------------------------------------------

async fn post(
    spec: &LinkUpstream,
    body: &RotateBody,
    with_previous: bool,
) -> Result<RotateAnswer, String> {
    let api = HttpUpstreamApi::new(spec)?;
    api.rotate(body, with_previous).await
}

/// Writes key `new` for upstream `id` (the old one, `old`, as `previous_key`).
async fn adopt_key(
    api: &ApiState,
    id: &str,
    old: &str,
    new: &str,
    action: &str,
) -> Result<(), String> {
    let (id2, old, new) = (
        id.to_owned(),
        old.to_owned(),
        zeroize::Zeroizing::new(new.to_owned()),
    );
    write_config(
        api,
        "rotation",
        action,
        json!({ "upstream": id }),
        move |c| {
            nodes::edit::<LinkUpstream, _>(c, &id2, |u| {
                if literal(&u.key).as_deref() == Some(new.as_str()) {
                    return Ok(());
                }
                if literal(&u.key).as_deref() != Some(old.as_str()) {
                    return Err(MutationError::rejected(
                        409,
                        "changed",
                        "the key changed meanwhile",
                    ));
                }
                u.previous_key = Some(std::mem::replace(&mut u.key, Secret::new(new.as_str())));
                Ok(())
            })
            .unwrap_or_else(|| {
                Err(MutationError::rejected(
                    404,
                    "unknown_upstream",
                    "no such upstream",
                ))
            })
        },
    )
    .await
    .map_err(|e| describe_error(&e))
}

/// Confirms the new key of upstream `id` (a request signed with it) and drops the old one.
pub async fn finish(api: &ApiState, id: &str) -> Result<(), String> {
    let config = api.config().config();
    let spec = config.link.upstream(id).ok_or("no such upstream")?.clone();
    if spec.previous_key.is_none() {
        return Ok(());
    }
    let answer = post(
        &spec,
        &RotateBody {
            propose: None,
            confirm: true,
        },
        false,
    )
    .await?;
    if !answer.ok {
        return Err(answer.error.unwrap_or_else(|| "refused".to_owned()));
    }
    let id = id.to_owned();
    let key = literal(&spec.key);
    write_config(
        api,
        "rotation",
        "link.upstream_rotate_done",
        json!({ "upstream": id }),
        move |c| {
            nodes::edit::<LinkUpstream, _>(c, &id, |u| {
                if literal(&u.key) == key {
                    u.previous_key = None;
                }
            });
            Ok(())
        },
    )
    .await
    .map_err(|e| describe_error(&e))
}

/// Asks upstream `id` whether it rotated our key, and adopts the new one.
pub async fn fetch(api: &ApiState, id: &str) -> Result<bool, String> {
    let config = api.config().config();
    let spec = config.link.upstream(id).ok_or("no such upstream")?.clone();
    if spec.previous_key.is_some() || !spec.enabled {
        return Ok(false);
    }
    let Some(current) = literal(&spec.key) else {
        return Ok(false);
    };
    let answer = post(&spec, &RotateBody::default(), false).await?;
    let Some(sealed) = answer.key else {
        return Ok(false);
    };
    let new = open(&current, &spec.peer, &sealed)?;
    adopt_key(api, id, &current, &new, "link.upstream_rotate").await?;
    tracing::info!(upstream = %id, "the upstream rotated our link key: the new key is in use");
    if let Err(e) = finish(api, id).await {
        tracing::info!(upstream = %id, "confirming the new key later: {e}");
    }
    Ok(true)
}

/// "Rotate key" on upstream `id` (subscriber side): proposes a new key, writes it once the
/// publisher took it, and confirms it.
pub async fn rotate_upstream(api: &ApiState, id: &str) -> Result<(), String> {
    let config = api.config().config();
    let spec = config.link.upstream(id).ok_or("no such upstream")?.clone();
    if spec.previous_key.is_some() {
        return Err("a rotation of this upstream's key is under way already".to_owned());
    }
    let current =
        literal(&spec.key).ok_or("the key comes from an environment variable: rotate it there")?;
    let new = crate::secrets::generate().ok_or("no random bytes available")?;
    let answer = post(
        &spec,
        &RotateBody {
            propose: Some(seal(&current, &spec.peer, &new)?),
            confirm: false,
        },
        false,
    )
    .await?;
    if !answer.ok {
        return Err(format!(
            "the upstream refused: {}",
            answer.error.unwrap_or_else(|| "no reason given".to_owned())
        ));
    }
    adopt_key(api, id, &current, &new, "link.upstream_rotate").await?;
    // Confirmed in the background (and again by the subscriber's loop until it works).
    let (api, id) = (api.clone(), id.to_owned());
    tokio::spawn(async move {
        if let Err(e) = finish(&api, &id).await {
            tracing::info!(upstream = %id, "the new key is written; confirming it later: {e}");
        }
    });
    Ok(())
}

/// The subscriber's side in the background: adopts keys the upstreams rotated (at once when a
/// `hello` hints at it, else every [`POLL_EVERY`]) and finishes rotations that were
/// interrupted.
pub fn spawn(api: ApiState, cancel: CancellationToken) {
    tokio::spawn(async move {
        let mut last_poll = std::time::Instant::now();
        loop {
            tokio::select! {
                () = cancel.cancelled() => return,
                () = tokio::time::sleep(TICK) => {}
            }
            let config = api.config().config();
            let poll = last_poll.elapsed() >= POLL_EVERY;
            if poll {
                last_poll = std::time::Instant::now();
            }
            let hints: HashSet<String> = api.link().state().rotation_hints().into_iter().collect();
            let mut work = Vec::new();
            for u in config.link.upstreams.iter().filter(|u| u.enabled) {
                if u.previous_key.is_some() {
                    if poll {
                        work.push((u.id.clone(), true));
                    }
                } else if poll || hints.contains(&u.id) {
                    work.push((u.id.clone(), false));
                }
            }
            for (id, finishing) in work {
                let result = if finishing {
                    finish(&api, &id).await.map(|()| true)
                } else {
                    fetch(&api, &id).await
                };
                match result {
                    Ok(true) if finishing => {
                        tracing::info!(upstream = %id, "link key rotation finished: the old key is gone");
                    }
                    Ok(_) => {}
                    Err(e) => tracing::debug!(upstream = %id, "link key rotation: {e}"),
                }
            }
        }
    });
}
