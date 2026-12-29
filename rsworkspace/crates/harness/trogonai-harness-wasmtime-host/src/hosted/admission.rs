//! One model request per approval, judged from the frames themselves.
//!
//! The guest asks its client before each model call and honours the answer.
//! The host does not take its word for it: it watches both directions of the
//! connection and sends a request only after the client answered a checkpoint
//! of the turn it is still running.

use std::sync::{Mutex, PoisonError};

use serde::Deserialize;
use serde::de::IgnoredAny;
use serde_json::Value;

use super::constants::{MAX_FRAME_BYTES, MAX_WAITING_PROMPTS, MODEL_CHECKPOINT};

/// What the client has been asked and has approved.
#[derive(Default)]
pub(super) struct Admission(Mutex<State>);

#[derive(Default)]
struct State {
    turn: Turn,
    /// Whether the guest agreed to ACP v2, where a client can close a session.
    version_two: bool,
    /// The highest ID the guest has used. The harness numbers its requests
    /// upward, so an ID that does not exceed it could match an answer to
    /// something else.
    highest: Option<i64>,
    grant: Grant,
    /// The guest sent something the host could not read. Its client might
    /// have, so nothing it is answered can be trusted from then on.
    unreadable: bool,
}

/// A hosted connection runs one prompt. A refused one leaves the turn
/// available; anything sent after one starts is a replay or is refused.
enum Turn {
    /// Prompts the guest has not settled, oldest first, which is the order it
    /// takes them in. At most [`MAX_WAITING_PROMPTS`].
    Waiting(Vec<Prompt>),
    Running(Prompt),
    Over,
}

impl Default for Turn {
    fn default() -> Self {
        Self::Waiting(Vec::new())
    }
}

/// A cancelled prompt makes no further model calls.
struct Prompt {
    id: Value,
    session: Value,
    cancelled: bool,
}

#[derive(Default)]
enum Grant {
    #[default]
    None,
    Asked(i64),
    Approved,
}

// Derived structs refuse a repeated key, so a frame cannot read one way here
// and another way at the client.
#[derive(Deserialize)]
struct Frame {
    id: Option<Value>,
    method: Option<String>,
    #[serde(default)]
    params: Option<Params>,
    result: Option<Value>,
    error: Option<IgnoredAny>,
}

#[derive(Default, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Params {
    session_id: Option<Value>,
    request_id: Option<Value>,
    update: Option<Value>,
}

/// The only close the guest acts on. It refuses one with other parameters.
#[derive(Deserialize)]
struct Close {
    params: CloseParams,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct CloseParams {
    session_id: Value,
}

impl Admission {
    /// Notes a line the guest sent its client.
    pub(super) fn guest_sent(&self, line: &[u8]) {
        let mut state = self.state();
        let frame = match serde_json::from_slice::<Frame>(line) {
            Ok(frame) => frame,
            Err(_) => {
                state.unreadable |= !line.trim_ascii().is_empty();
                return;
            }
        };
        let params = frame.params.unwrap_or_default();
        match (frame.id, frame.method) {
            (Some(id), Some(method)) => state.guest_asked(&id, &method, &params),
            (Some(id), None) => state.guest_answered(&id, frame.result.as_ref(), frame.error.is_some()),
            (None, Some(method)) if method == "session/update" => state.guest_reported(&params),
            _ => {}
        }
    }

    /// Notes a guest line too long to read.
    pub(super) fn guest_sent_unreadable(&self) {
        self.state().unreadable = true;
    }

    /// Notes a line the client sent the guest. The guest refuses a line that
    /// does not parse, so it settles nothing here either.
    pub(super) fn client_sent(&self, line: &[u8]) {
        let Ok(frame) = serde_json::from_slice::<Frame>(line) else {
            return;
        };
        let mut state = self.state();
        let params = frame.params.unwrap_or_default();
        match (frame.method.as_deref(), frame.id) {
            (Some("session/prompt"), Some(id)) => {
                if let Turn::Waiting(prompts) = &mut state.turn
                    && let Some(session) = params.session_id
                    && prompts.len() < MAX_WAITING_PROMPTS
                {
                    prompts.push(Prompt {
                        id,
                        session,
                        cancelled: false,
                    });
                }
            }
            (Some("session/cancel"), _) => {
                state.cancel(|prompt| params.session_id.as_ref() == Some(&prompt.session));
            }
            (Some("$/cancel_request"), _) => {
                state.cancel(|prompt| params.request_id.as_ref() == Some(&prompt.id));
            }
            (Some("session/close"), Some(_)) if state.version_two => {
                if let Ok(close) = serde_json::from_slice::<Close>(line) {
                    state.cancel(|prompt| close.params.session_id == prompt.session);
                }
            }
            (None, Some(id)) => {
                if matches!(state.grant, Grant::Asked(asked) if id.as_i64() == Some(asked)) {
                    state.grant = if frame.error.is_none() && frame.result.as_ref().is_some_and(approves) {
                        Grant::Approved
                    } else {
                        Grant::None
                    };
                }
            }
            _ => {}
        }
    }

    /// Spends the approval, if there is one.
    pub(super) fn spend(&self) -> bool {
        let mut state = self.state();
        if !matches!(state.grant, Grant::Approved) {
            return false;
        }
        state.grant = Grant::None;
        !state.unreadable
    }

    fn state(&self) -> std::sync::MutexGuard<'_, State> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl State {
    fn guest_asked(&mut self, id: &Value, method: &str, params: &Params) {
        let Some(id) = id.as_i64() else { return };
        let fresh = self.highest.is_none_or(|highest| id > highest);
        self.highest = self.highest.max(Some(id));
        let checkpoint = method == MODEL_CHECKPOINT;
        // A newer checkpoint replaces an older one, a reused ID makes the
        // answer ambiguous, and an approval is for the very next thing the
        // guest does.
        if checkpoint || !fresh || matches!(self.grant, Grant::Approved) {
            self.grant = Grant::None;
        }
        if !checkpoint || !fresh {
            return;
        }
        // Only a running prompt asks, so a waiting one that does has started.
        self.start_first();
        if let Turn::Running(prompt) = &self.turn
            && !prompt.cancelled
            && params.session_id.as_ref() == Some(&prompt.session)
        {
            self.grant = Grant::Asked(id);
        }
    }

    fn guest_answered(&mut self, id: &Value, result: Option<&Value>, failed: bool) {
        let field = |name| result.and_then(|result| result.get(name));
        if field("protocolVersion").is_some_and(|version| version == 2) {
            self.version_two = true;
        }
        match &mut self.turn {
            Turn::Waiting(prompts) => {
                let Some(position) = prompts.iter().position(|prompt| prompt.id == *id) else {
                    return;
                };
                if failed {
                    prompts.remove(position);
                } else if field("stopReason").is_some() {
                    self.finish();
                } else {
                    // ACP v2 accepts the prompt here and reports its end later.
                    prompts.drain(..position);
                    self.start_first();
                }
            }
            // ACP v1 ends the turn with its answer. Another prompt's answer is
            // a refusal or, in v2, the acceptance this one already got.
            Turn::Running(prompt) if prompt.id == *id => {
                if failed || field("stopReason").is_some() {
                    self.finish();
                }
            }
            Turn::Running(_) | Turn::Over => {}
        }
    }

    /// ACP v2 ends the turn with an idle state that says why. A resumed
    /// session is idle too, without a reason.
    fn guest_reported(&mut self, params: &Params) {
        if let Turn::Running(prompt) = &self.turn
            && params.session_id.as_ref() == Some(&prompt.session)
            && params
                .update
                .as_ref()
                .is_some_and(|update| update["state"] == "idle" && update.get("stopReason").is_some())
        {
            self.finish();
        }
    }

    fn start_first(&mut self) {
        if let Turn::Waiting(prompts) = &mut self.turn
            && !prompts.is_empty()
        {
            self.turn = Turn::Running(prompts.swap_remove(0));
        }
    }

    fn finish(&mut self) {
        self.turn = Turn::Over;
        self.grant = Grant::None;
    }

    fn cancel(&mut self, named: impl Fn(&Prompt) -> bool) {
        match &mut self.turn {
            Turn::Waiting(prompts) => {
                for prompt in prompts.iter_mut().filter(|prompt| named(prompt)) {
                    prompt.cancelled = true;
                }
            }
            Turn::Running(prompt) if named(prompt) => {
                prompt.cancelled = true;
                self.grant = Grant::None;
            }
            Turn::Running(_) | Turn::Over => {}
        }
    }
}

/// Whether the guest would take this answer as leave to continue.
fn approves(result: &Value) -> bool {
    let Some(answer) = result.as_object() else {
        return false;
    };
    answer
        .keys()
        .all(|key| matches!(key.as_str(), "messages" | "responses"))
        && answer
            .get("messages")
            .and_then(Value::as_array)
            .is_some_and(|messages| {
                messages.iter().all(|message| {
                    message
                        .as_str()
                        .or_else(|| message["text"].as_str())
                        .is_some_and(|text| !text.trim().is_empty())
                })
            })
}

/// Reassembles lines from however the bytes were split.
#[derive(Default)]
pub(super) struct Lines {
    partial: Vec<u8>,
    overlong: bool,
}

impl Lines {
    /// Hands each finished line to `line`, or `None` for one over the limit.
    pub(super) fn feed(&mut self, bytes: &[u8], mut line: impl FnMut(Option<&[u8]>)) {
        let mut pieces = bytes.split(|byte| *byte == b'\n');
        let last = pieces.next_back().unwrap_or_default();
        for piece in pieces {
            self.extend(piece);
            line((!self.overlong).then_some(&self.partial));
            self.partial.clear();
            self.overlong = false;
        }
        self.extend(last);
    }

    fn extend(&mut self, piece: &[u8]) {
        if self.overlong || self.partial.len() + piece.len() > MAX_FRAME_BYTES {
            self.overlong = true;
            self.partial = Vec::new();
        } else {
            self.partial.extend_from_slice(piece);
        }
    }
}

#[cfg(test)]
mod tests;
