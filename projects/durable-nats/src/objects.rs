use crate::protocol::{
    response, ObjectCommitData, ObjectCommitResponse, ObjectGetData, ObjectGetResponse,
    ObjectReceipt, ObjectTurnData, ObjectTurnResponse, TurnAction, Value, MAX_OBJECT_VERSION,
};
use crate::store::{
    CompletedObjectWaiter, ObjectTurn, ObjectTurns, ObjectWaiter, OriginState, StoredObject,
};

fn lookup<'a>(origin: &'a OriginState, name: &str, key: &str) -> Option<&'a StoredObject> {
    origin.objects.get(name)?.get(key)
}

// The engine can distinguish envelope formats, but only SDKs authenticate
// the payload. Key rotation changes the alias without changing the format.
pub(crate) fn protected(value: &Value) -> bool {
    value
        .headers
        .as_ref()
        .is_some_and(|h| h.contains_key("durable-nats:key-alias"))
}

pub(crate) fn protection_conflict(kind: &str, corr_id: &str) -> Vec<u8> {
    let code = "state_protection_conflict";
    response(
        kind,
        corr_id,
        409,
        serde_json::json!({"code": code, "message": code}),
    )
}

// The FIFO head reserves the format before its first checkpoint. An ordinary
// turn can already own the key even when there is no state or receipt yet.
fn incompatible(origin: &OriginState, name: &str, key: &str, sealed: bool) -> bool {
    lookup(origin, name, key).is_some_and(|o| protected(&o.state) != sealed)
        || origin
            .actor_inboxes
            .get(name)
            .and_then(|keys| keys.get(key))
            .and_then(|inbox| inbox.pending_protection())
            .is_some_and(|mode| mode != sealed)
}

pub(crate) fn incompatible_actor(
    origin: &OriginState,
    name: &str,
    key: &str,
    sealed: bool,
    now: i64,
) -> bool {
    incompatible(origin, name, key, sealed)
        || (sealed
            && (origin.object_turns.active(name, key, now).is_some()
                || origin
                    .object_turns
                    .queue(name, key)
                    .iter()
                    .any(|w| w.expires_at > now)))
}

pub(crate) fn get(origin: &OriginState, corr_id: &str, data: &ObjectGetData) -> Vec<u8> {
    if incompatible(origin, &data.name, &data.key, false) {
        return protection_conflict("object.get", corr_id);
    }
    let object = lookup(origin, &data.name, &data.key);
    let snapshot = ObjectGetResponse {
        version: object.map_or(0, |o| o.version),
        state: object.map(|o| &o.state),
        receipt: object.and_then(|o| o.receipts.get(data.command_id.as_ref()?)),
    };
    response("object.get", corr_id, 200, snapshot)
}

const WAITER_TTL_MS: i64 = 5_000;
/// Number of command receipts retained per object for idempotent retries.
/// Keeping this bounded prevents command history from growing without limit
/// inside an origin snapshot.
pub(crate) const MAX_OBJECT_RECEIPTS: usize = 128;

impl ObjectTurns {
    pub(crate) fn queue(&self, name: &str, key: &str) -> &[ObjectWaiter] {
        self.queues
            .get(name)
            .and_then(|keys| keys.get(key))
            .map_or(&[], Vec::as_slice)
    }

    fn remove_waiter(&mut self, name: &str, key: &str, index: usize) {
        let keys = self.queues.get_mut(name).expect("queued object");
        let queue = keys.get_mut(key).expect("queued key");
        queue.remove(index);
        if queue.is_empty() {
            keys.remove(key);
            if keys.is_empty() {
                self.queues.remove(name);
            }
        }
    }

    pub(crate) fn active(&self, name: &str, key: &str, now: i64) -> Option<&ObjectTurn> {
        self.leases
            .get(name)?
            .get(key)
            .filter(|lease| lease.expires_at > now)
    }

    fn remove(&mut self, name: &str, key: &str) {
        if let Some(objects) = self.leases.get_mut(name) {
            objects.remove(key);
            if objects.is_empty() {
                self.leases.remove(name);
            }
        }
    }

    fn completed(&self, name: &str, key: &str, waiter_id: &str) -> Option<&CompletedObjectWaiter> {
        self.completed.get(name)?.get(key)?.get(waiter_id)
    }

    fn remember_completed(
        &mut self,
        name: &str,
        key: &str,
        waiter_id: String,
        token: String,
        now: i64,
    ) {
        self.completed
            .entry(name.to_owned())
            .or_default()
            .entry(key.to_owned())
            .or_default()
            .insert(
                waiter_id,
                CompletedObjectWaiter {
                    token,
                    expires_at: now.saturating_add(WAITER_TTL_MS),
                },
            );
    }

    pub(crate) fn expire(&mut self, now: i64) {
        self.queues.retain(|_, keys| {
            keys.retain(|_, queue| {
                queue.retain(|waiter| waiter.expires_at > now);
                !queue.is_empty()
            });
            !keys.is_empty()
        });
        self.leases.retain(|_, keys| {
            keys.retain(|_, lease| lease.expires_at > now);
            !keys.is_empty()
        });
        self.completed.retain(|_, keys| {
            keys.retain(|_, waiters| {
                waiters.retain(|_, marker| marker.expires_at > now);
                !waiters.is_empty()
            });
            !keys.is_empty()
        });
    }
}

pub(crate) fn turn(
    origin: &mut OriginState,
    corr_id: &str,
    data: ObjectTurnData,
    now: i64,
) -> Vec<u8> {
    let (last_sequence, pending) = crate::invocations::barrier(origin, &data.name, &data.key, now);
    if !matches!(data.action, TurnAction::Release | TurnAction::Withdraw)
        && incompatible(origin, &data.name, &data.key, false)
    {
        return protection_conflict("object.turn", corr_id);
    }
    let turns = &mut origin.object_turns;
    let reply = |granted, turn_token, position| {
        response(
            "object.turn",
            corr_id,
            200,
            ObjectTurnResponse {
                granted,
                turn_token,
                position,
            },
        )
    };
    turns.expire(now);
    let name = &data.name;
    let key = &data.key;
    let current = turns.active(name, key, now);
    let queue = turns.queue(name, key);
    let mut from_queue = false;
    let renewed = match data.action {
        TurnAction::Acquire => {
            if current.is_some() || !queue.is_empty() || pending.is_some() {
                return reply(false, None, None);
            }
            None
        }
        TurnAction::Renew | TurnAction::Release => {
            let Some(owner) =
                current.filter(|lease| Some(&lease.token) == data.turn_token.as_ref())
            else {
                return reply(false, None, None);
            };
            if matches!(data.action, TurnAction::Release) {
                turns.remove(name, key);
                return reply(true, None, None);
            }
            Some(owner)
        }
        TurnAction::Enqueue | TurnAction::Poll | TurnAction::Withdraw => {
            let id = data.waiter_id.as_ref().expect("validated waiter");
            let index = queue.iter().position(|w| w.waiter_id == *id);
            if matches!(data.action, TurnAction::Withdraw) {
                if let Some(index) = index {
                    turns.remove_waiter(name, key, index);
                }
                return reply(index.is_some(), None, None);
            }
            if matches!(data.action, TurnAction::Enqueue) {
                if let Some(marker) = turns.completed(name, key, id) {
                    let active = turns.active(name, key, now);
                    if active.is_some_and(|lease| {
                        lease.token == marker.token && lease.waiter_id.as_ref() == Some(id)
                    }) {
                        return reply(true, Some(marker.token.clone()), None);
                    }
                }
            }
            if current.is_some_and(|owner| owner.waiter_id.as_ref() == Some(id)) {
                // A grant may have succeeded even when its response was lost.
                current
            } else if index.is_none() && matches!(data.action, TurnAction::Poll) {
                return reply(false, None, None);
            } else if current.is_some()
                || (!queue.is_empty() && index != Some(0))
                || pending.is_some_and(|seq| {
                    seq <= index.map_or(last_sequence, |i| queue[i].after_sequence)
                })
            {
                let queue = turns
                    .queues
                    .entry(data.name)
                    .or_default()
                    .entry(data.key)
                    .or_default();
                let expires_at = now.saturating_add(WAITER_TTL_MS);
                let position = match index {
                    Some(i) => {
                        // Leave ordinary polls read-only between liveness refreshes.
                        if queue[i].expires_at <= now.saturating_add(WAITER_TTL_MS / 2) {
                            queue[i].expires_at = expires_at;
                        }
                        i + 1
                    }
                    None => {
                        queue.push(ObjectWaiter {
                            after_sequence: last_sequence,
                            waiter_id: id.clone(),
                            expires_at,
                        });
                        queue.len()
                    }
                };
                return reply(
                    false,
                    None,
                    Some(u32::try_from(position).expect("bounded by origin size")),
                );
            } else {
                from_queue = index.is_some();
                None
            }
        }
    };
    let was_renewal = renewed.is_some();
    let (token, waiter_id) = if let Some(owner) = renewed {
        (owner.token.clone(), owner.waiter_id.clone())
    } else {
        let Some(next) = turns.last_token.checked_add(1) else {
            return response("object.turn", corr_id, 409, "turn tokens exhausted");
        };
        if from_queue {
            turns.remove_waiter(name, key, 0);
        }
        turns.last_token = next;
        (next.to_string(), data.waiter_id)
    };
    let duration = data.lease_ms.expect("validated acquisition or renewal");
    turns.leases.entry(name.to_owned()).or_default().insert(
        key.to_owned(),
        ObjectTurn {
            token: token.clone(),
            waiter_id: waiter_id.clone(),
            expires_at: now.saturating_add(i64::from(duration)),
        },
    );
    if !was_renewal {
        if let Some(waiter_id) = waiter_id.clone() {
            turns.remember_completed(name, key, waiter_id, token.clone(), now);
        }
    }
    reply(true, Some(token), None)
}

pub(crate) fn commit(
    origin: &mut OriginState,
    kind: &str,
    corr_id: &str,
    data: ObjectCommitData,
    now: i64,
) -> Vec<u8> {
    let reply = |result: ObjectCommitResponse<&ObjectReceipt>| response(kind, corr_id, 200, result);
    let conflict = |code: &str| {
        response(
            kind,
            corr_id,
            409,
            serde_json::json!({ "code": code, "message": code }),
        )
    };
    let (_, pending) = crate::invocations::barrier(origin, &data.name, &data.key, now);
    if protected(&data.state) || incompatible(origin, &data.name, &data.key, false) {
        return protection_conflict(kind, corr_id);
    }
    let current = lookup(origin, &data.name, &data.key);

    // A lost reply may be retried after later commands have advanced the version.
    if let Some(receipt) = current.and_then(|o| o.receipts.get(data.command_id.as_ref()?)) {
        if data.fingerprint.as_ref() != Some(&receipt.fingerprint) {
            return conflict("command_conflict");
        }
        return reply(ObjectCommitResponse {
            version: receipt.version,
            committed: true,
            duplicate: true,
            receipt: Some(receipt),
        });
    }
    let active = origin.object_turns.active(&data.name, &data.key, now);
    match (&data.turn_token, active) {
        (None, Some(_)) => return conflict("turn_busy"),
        (None, None) if pending.is_some() => return conflict("turn_busy"),
        (Some(token), Some(lease)) if token == &lease.token => (),
        (Some(_), _) => return conflict("turn_lost"),
        (None, None)
            if origin
                .object_turns
                .queue(&data.name, &data.key)
                .iter()
                .any(|w| w.expires_at > now) =>
        {
            return conflict("turn_busy");
        }
        (None, None) => (),
    }
    let version = current.map_or(0, |o| o.version);
    if version != data.expected_version {
        return reply(ObjectCommitResponse {
            version,
            committed: false,
            duplicate: false,
            receipt: None,
        });
    }
    if version >= MAX_OBJECT_VERSION {
        return conflict("version_exhausted");
    }

    // Release and advance the version in the same origin CAS.
    origin.object_turns.remove(&data.name, &data.key);
    let object = origin
        .objects
        .entry(data.name)
        .or_default()
        .entry(data.key)
        .or_default();
    object.version = version + 1;
    object.state = data.state;
    let receipt = match data.command_id.zip(data.fingerprint) {
        Some((id, fingerprint)) => Some(
            object
                .receipts
                .entry(id)
                .or_insert(ObjectReceipt {
                    version: object.version,
                    fingerprint,
                    result: data.result,
                })
                .clone(),
        ),
        None => None,
    };
    while object.receipts.len() > MAX_OBJECT_RECEIPTS {
        let oldest = object
            .receipts
            .iter()
            .min_by_key(|(_, receipt)| receipt.version)
            .map(|(id, _)| id.clone())
            .expect("receipt map is non-empty while over its bound");
        object.receipts.remove(&oldest);
    }
    reply(ObjectCommitResponse {
        version: object.version,
        committed: true,
        duplicate: false,
        receipt: receipt.as_ref(),
    })
}
