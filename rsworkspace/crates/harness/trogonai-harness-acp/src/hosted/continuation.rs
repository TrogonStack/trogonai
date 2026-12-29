//! The host authorizes provider storage separately for each request. A prior
//! response may replace only the same prefix on the same scoped route.
#![cfg_attr(
    dylint_lib = "trogon_dylint_lints",
    allow(serde_json_macro, reason = "The checkpoint is a dynamic provider response value.")
)]

use std::fmt::Write;
use std::sync::Mutex;

use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use trogonai_harness_host::http::{HttpError, HttpRequest};

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct Permission {
    store: bool,
    expires_at: Option<u64>,
    parent: Option<Parent>,
}

#[derive(Deserialize, Serialize, Clone)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct Parent {
    response_id: String,
    expires_at: u64,
    items: usize,
    prefix: String,
}

#[derive(Default)]
pub(crate) struct Continuation {
    permission: Mutex<Option<Permission>>,
    pending: Mutex<Option<Parent>>,
    confirmed: Mutex<Option<Parent>>,
}

pub(super) struct Candidate {
    scope: String,
    expires_at: u64,
    settings: Value,
    items: Vec<Value>,
}

fn invalid() -> HttpError {
    HttpError::InvalidRequest("hosted Responses continuation rejected".into())
}

fn valid_response_id(id: &str) -> bool {
    id.strip_prefix("resp_").is_some_and(|suffix| {
        (1..=255).contains(&suffix.len())
            && suffix
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'))
    })
}

fn normalize(item: &mut Value) -> Option<()> {
    if item["role"] == "assistant" || item["type"] == "function_call" {
        let fields = item.as_object_mut()?;
        fields.remove("id");
        fields.remove("status");
        if fields.get("phase").is_some_and(Value::is_null) {
            fields.remove("phase");
        }
        if let Some(parts) = fields.get_mut("content").and_then(Value::as_array_mut) {
            for part in parts {
                for key in ["annotations", "logprobs"] {
                    if part[key].as_array().is_some_and(Vec::is_empty) {
                        part.as_object_mut()?.remove(key);
                    }
                }
            }
        }
    }
    item.sort_all_objects();
    Some(())
}

// The gateway replays one text part per message, then the tool calls. A parent
// with a different layout or extra provider state cannot match that prefix.
fn replayable_message(item: &Value) -> Option<()> {
    let [part] = item["content"].as_array()?.as_slice() else {
        return None;
    };
    if let Some(phase) = item.get("phase") {
        super::history::Phase::deserialize(phase).ok()?;
    }
    (item
        .as_object()?
        .keys()
        .all(|key| matches!(key.as_str(), "type" | "role" | "content" | "phase"))
        && part
            .as_object()?
            .keys()
            .all(|key| matches!(key.as_str(), "type" | "text"))
        && part["text"].as_str().is_some_and(|text| !text.is_empty()))
    .then_some(())
}

impl Candidate {
    fn fingerprint(&self, id: &str, count: usize, expires_at: u64) -> Option<String> {
        let prefix = self.items.get(..count)?;
        let material =
            serde_json::to_vec(&("responses-v1", &self.scope, id, expires_at, &self.settings, prefix)).ok()?;
        let mut fingerprint = String::with_capacity(64);
        for byte in Sha256::digest(material) {
            write!(fingerprint, "{byte:02x}").ok()?;
        }
        Some(fingerprint)
    }

    fn confirmed(mut self, response: &Value) -> Option<Parent> {
        if response["store"] != true || response["status"] != "completed" {
            return None;
        }
        let id = response["id"].as_str().filter(|id| valid_response_id(id))?;
        if self.items.iter().any(|item| item["type"] == "reasoning") {
            return None;
        }
        let mut saw_call = false;
        for output in response["output"].as_array()? {
            let mut item = output.clone();
            normalize(&mut item)?;
            match item["type"].as_str()? {
                "message" if !saw_call => replayable_message(&item)?,
                "function_call"
                    if trogonai_harness_gateway::portable_tool_call_id(item["call_id"].as_str()?)
                        && item
                            .as_object()?
                            .keys()
                            .all(|key| matches!(key.as_str(), "type" | "call_id" | "name" | "arguments")) =>
                {
                    saw_call = true;
                }
                _ => return None,
            }
            self.items.push(item);
        }
        let items = self.items.len();
        Some(Parent {
            response_id: id.to_owned(),
            items,
            expires_at: self.expires_at,
            prefix: self.fingerprint(id, items, self.expires_at)?,
        })
    }
}

impl Continuation {
    pub(super) fn approve(&self, value: Option<Value>) -> Option<()> {
        let permission = value.map(serde_json::from_value).transpose().ok()?;
        *self.permission.lock().ok()? = permission;
        Some(())
    }

    pub(super) fn prepare(
        &self,
        request: &mut HttpRequest,
        scope: Option<&String>,
        now: std::time::SystemTime,
    ) -> Result<Option<Candidate>, HttpError> {
        *self.pending.lock().map_err(|_| invalid())? = None;
        *self.confirmed.lock().map_err(|_| invalid())? = None;
        let Some(permission) = self.permission.lock().map_err(|_| invalid())?.take() else {
            return Ok(None);
        };
        let now = now
            .duration_since(std::time::UNIX_EPOCH)
            .map_err(|_| invalid())?
            .as_secs();
        let expires_at = match (permission.store, permission.expires_at) {
            (true, Some(expiry)) if expiry > now => expiry,
            (false, None) => 0,
            _ => return Err(invalid()),
        };
        let mut payload: Value =
            serde_json::from_slice(request.body.as_deref().ok_or_else(invalid)?).map_err(|_| invalid())?;
        let fields = payload.as_object_mut().ok_or_else(invalid)?;
        let Some(Value::Array(mut input)) = fields.remove("input") else {
            return Err(invalid());
        };
        let mut items = input.clone();
        for item in &mut items {
            normalize(item).ok_or_else(invalid)?;
        }
        let candidate = Candidate {
            expires_at,
            scope: scope.ok_or_else(invalid)?.clone(),
            settings: Value::Object(fields.clone()),
            items,
        };
        if let Some(parent) = permission.parent {
            if !valid_response_id(&parent.response_id)
                || parent.expires_at <= now
                || expires_at > parent.expires_at
                || parent.items == 0
                || parent.items >= input.len()
                || candidate
                    .fingerprint(&parent.response_id, parent.items, parent.expires_at)
                    .as_deref()
                    != Some(parent.prefix.as_str())
            {
                return Err(invalid());
            }
            input.drain(..parent.items);
            fields.insert("previous_response_id".into(), Value::String(parent.response_id));
        }
        fields.insert("input".into(), Value::Array(input));
        fields.insert("store".into(), Value::Bool(permission.store));
        request.body = Some(serde_json::to_vec(&payload).map_err(|_| invalid())?.into());
        Ok(permission.store.then_some(candidate))
    }

    pub(super) fn observe(&self, candidate: Option<Candidate>, response: &Value) {
        if let Ok(mut pending) = self.pending.lock() {
            *pending = candidate.and_then(|value| value.confirmed(response));
        }
    }

    pub(crate) fn accepted(&self) {
        if let (Ok(mut pending), Ok(mut confirmed)) = (self.pending.lock(), self.confirmed.lock()) {
            *confirmed = pending.take();
        }
    }

    pub(crate) fn checkpoint(&self) -> Option<Value> {
        serde_json::to_value(self.confirmed.lock().ok()?.as_ref()?).ok()
    }
}
