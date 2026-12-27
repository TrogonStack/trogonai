//! Versioned application state, independent of workflow runs.
//!
//! Optimistic handlers may run again on contention. Exclusive handlers can await
//! work under a renewable lease. A command ID retains the original committed result.

mod actor;
pub use actor::{
    ActorAddress, ActorClient, ActorContext, ActorInspection, ActorInspectionEntry,
    ActorInstruction, ActorInvocation, ActorMessage, ActorStatus, ActorWorker,
    OBJECT_COORDINATION_CAPABILITY, OBJECT_INVOKE_CAPABILITY,
};
mod turn;
pub use turn::{ObjectTurnOptions, OBJECT_TURN_CAPABILITY, OBJECT_TURN_FIFO_CAPABILITY};

use std::marker::PhantomData;
use std::sync::Arc;

use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use serde::{de::DeserializeOwned, Deserialize, Serialize};
use serde_json::{json, Value as Json};
use sha2::{Digest, Sha256};

use crate::canonical::{canonical_encode, MAX_SAFE_INTEGER};
use crate::error::{malformed_reply, ClientError, Result};
use crate::network::Transport;
use crate::wire::Value;

pub const OBJECT_STATE_CAPABILITY: &str = "object.state.v1";
const COMMIT_ATTEMPTS: usize = 8;

/// Shared name and initial state for a family of keyed objects.
pub struct ObjectDefinition<S> {
    name: String,
    initial_state: S,
}

impl<S> ObjectDefinition<S> {
    pub fn new(name: impl Into<String>, initial_state: S) -> Result<Self> {
        let name = name.into();
        identifier(&name, "name")?;
        Ok(Self {
            name,
            initial_state,
        })
    }
}

/// A mutable snapshot for an optimistic attempt or an exclusive turn.
pub struct ObjectContext<'a, S> {
    pub key: &'a str,
    pub state: &'a mut S,
}

/// A fresh snapshot that the SDK never commits.
pub struct ObjectViewContext<'a, S> {
    pub key: &'a str,
    pub state: &'a S,
}

/// An object bound to one client origin, name and key by [`crate::Client::object`].
pub struct ObjectHandle<S> {
    transport: Arc<Transport>,
    name: String,
    key: String,
    initial: Value,
    turn_options: ObjectTurnOptions,
    state: PhantomData<fn() -> S>,
}

fn validate_transport(transport: &Transport) -> Result<()> {
    #[cfg(feature = "payload-protection")]
    if transport.codec().is_protected() {
        return Err(invalid("durable objects do not support protected codecs"));
    }
    identifier(transport.origin(), "origin")?;
    if transport
        .network()
        .routing_origin()
        .is_some_and(|origin| origin != transport.origin())
    {
        return Err(invalid("object origin must match the network origin"));
    }
    Ok(())
}

impl<S: Serialize + DeserializeOwned> ObjectHandle<S> {
    pub(crate) fn bind(
        transport: Arc<Transport>,
        definition: &ObjectDefinition<S>,
        key: String,
    ) -> Result<Self> {
        validate_transport(&transport)?;
        identifier(&key, "key")?;
        Ok(Self {
            transport,
            name: definition.name.clone(),
            key,
            initial: encode(&definition.initial_state)?,
            turn_options: ObjectTurnOptions::default(),
            state: PhantomData,
        })
    }

    pub fn key(&self) -> &str {
        &self.key
    }

    /// Read the latest snapshot. A missing object uses the initial state without creating a record.
    pub async fn view<R: Serialize>(
        &self,
        view: impl FnOnce(ObjectViewContext<'_, S>) -> R,
    ) -> Result<R> {
        let snapshot = self.get(None).await?;
        let state = self.state(&snapshot)?;
        Ok(view(ObjectViewContext {
            key: &self.key,
            state: &state,
        }))
    }

    /// Compute and commit a replacement state. Reuse the command ID after a lost
    /// reply to recover the recorded result. Only explicit stale writes are retried.
    pub async fn call<I, R>(
        &self,
        method: &str,
        input: I,
        command_id: Option<&str>,
        handler: impl Fn(ObjectContext<'_, S>, I) -> Result<R>,
    ) -> Result<R>
    where
        I: Serialize + DeserializeOwned,
        R: Serialize + DeserializeOwned,
    {
        let input = serde_json::to_value(input)?;
        self.update(method, Some(&input), command_id, |ctx| {
            handler(ctx, serde_json::from_value(input.clone())?)
        })
        .await
    }

    /// Invoke a method without an argument. Its identity differs from an explicit JSON null.
    pub async fn call_no_input<R: Serialize + DeserializeOwned>(
        &self,
        method: &str,
        command_id: Option<&str>,
        handler: impl Fn(ObjectContext<'_, S>) -> Result<R>,
    ) -> Result<R> {
        self.update(method, None, command_id, handler).await
    }

    async fn update<R: Serialize + DeserializeOwned>(
        &self,
        method: &str,
        input: Option<&Json>,
        command_id: Option<&str>,
        handler: impl Fn(ObjectContext<'_, S>) -> Result<R>,
    ) -> Result<R> {
        let hash = self.command_hash(method, input, command_id)?;
        for _ in 0..COMMIT_ATTEMPTS {
            let snapshot = self.get(command_id).await?;
            if let Some(receipt) = snapshot.receipt.as_ref() {
                return receipt.recall(hash.as_deref(), snapshot.version);
            }
            let mut state = self.state(&snapshot)?;
            let result = handler(ObjectContext {
                key: &self.key,
                state: &mut state,
            })?;
            match self
                .commit(
                    snapshot.version,
                    &state,
                    result,
                    command_id,
                    hash.as_deref(),
                    None,
                )
                .await?
            {
                Outcome::Stale => continue,
                Outcome::Applied(value) | Outcome::Duplicate(value) => return Ok(value),
            }
        }
        Err(ClientError::ObjectContention)
    }

    fn command_hash(
        &self,
        method: &str,
        input: Option<&Json>,
        command_id: Option<&str>,
    ) -> Result<Option<String>> {
        identifier(method, "method")?;
        command_id
            .map(|id| {
                identifier(id, "commandId")?;
                fingerprint(&self.name, &self.key, method, input)
            })
            .transpose()
    }

    async fn commit<R: Serialize + DeserializeOwned>(
        &self,
        version: u64,
        state: &S,
        result: R,
        command_id: Option<&str>,
        hash: Option<&str>,
        turn_token: Option<&str>,
    ) -> Result<Outcome<R>> {
        let request = CommitRequest {
            name: &self.name,
            key: &self.key,
            expected_version: version,
            state: encode(state)?,
            command_id,
            fingerprint: hash,
            result: command_id.map(|_| encode(&result)).transpose()?,
            turn_token,
        };
        let kind = if turn_token.is_some() {
            "object.turn.commit"
        } else {
            "object.commit"
        };
        let reply = self.transport.send(kind, request).await?;
        let outcome: CommitResponse =
            serde_json::from_value(reply.data).map_err(ClientError::MalformedReply)?;
        if outcome.version > MAX_SAFE_INTEGER || outcome.version == 0 {
            return Err(malformed_reply("invalid object commit version"));
        }
        if !outcome.committed {
            if !outcome.duplicate && outcome.receipt.is_none() && outcome.version > version {
                return Ok(Outcome::Stale);
            }
            return Err(malformed_reply("invalid stale object response"));
        }
        if (!outcome.duplicate && outcome.version != version + 1)
            || (outcome.duplicate && hash.is_none())
        {
            return Err(malformed_reply("invalid object commit response"));
        }
        let value = match (&outcome.receipt, hash) {
            (Some(receipt), Some(_)) if receipt.version == outcome.version => {
                receipt.recall(hash, outcome.version)?
            }
            (None, None) => result,
            _ => return Err(malformed_reply("invalid object command receipt")),
        };
        Ok(if outcome.duplicate {
            Outcome::Duplicate(value)
        } else {
            Outcome::Applied(value)
        })
    }

    async fn get(&self, command_id: Option<&str>) -> Result<Snapshot> {
        let mut request = json!({"name":self.name,"key":self.key});
        if let Some(id) = command_id {
            request["commandId"] = id.into();
        }
        let reply = self.transport.send("object.get", request).await?;
        let snapshot: Snapshot =
            serde_json::from_value(reply.data).map_err(ClientError::MalformedReply)?;
        if (command_id.is_none() && snapshot.receipt.is_some())
            || snapshot.version > MAX_SAFE_INTEGER
            || (snapshot.version == 0) != snapshot.state.is_none()
        {
            return Err(malformed_reply("invalid object snapshot"));
        }
        Ok(snapshot)
    }

    fn state(&self, snapshot: &Snapshot) -> Result<S> {
        decode(snapshot.state.as_ref().unwrap_or(&self.initial))
    }
}

enum Outcome<R> {
    Stale,
    Applied(R),
    Duplicate(R),
}

#[derive(Deserialize)]
struct Snapshot {
    version: u64,
    state: Option<Value>,
    receipt: Option<Receipt>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct CommitRequest<'a> {
    name: &'a str,
    key: &'a str,
    expected_version: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    turn_token: Option<&'a str>,
    state: Value,
    #[serde(skip_serializing_if = "Option::is_none")]
    command_id: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    fingerprint: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    result: Option<Value>,
}

#[derive(Deserialize)]
struct CommitResponse {
    version: u64,
    committed: bool,
    duplicate: bool,
    receipt: Option<Receipt>,
}

#[derive(Deserialize)]
struct Receipt {
    version: u64,
    fingerprint: String,
    result: Option<Value>,
}

impl Receipt {
    fn recall<R: DeserializeOwned>(&self, hash: Option<&str>, version: u64) -> Result<R> {
        if self.version == 0
            || self.version > version
            || hash.is_none()
            || !valid_fingerprint(&self.fingerprint)
        {
            return Err(malformed_reply("unexpected object command receipt"));
        }
        if Some(self.fingerprint.as_str()) != hash {
            return Err(ClientError::ObjectCommandConflict);
        }
        match &self.result {
            Some(value) => decode(value),
            None => Ok(serde_json::from_value(Json::Null)?),
        }
    }
}

fn invalid(message: impl Into<String>) -> ClientError {
    ClientError::InvalidRequest {
        operation: "object".into(),
        message: message.into(),
    }
}

fn identifier(value: &str, field: &str) -> Result<()> {
    if value.is_empty() || value.contains('\0') {
        return Err(invalid(format!(
            "{field} must be nonempty and contain no NUL bytes"
        )));
    }
    Ok(())
}

pub(crate) fn valid_fingerprint(hash: &str) -> bool {
    hash.len() == 64
        && hash
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

fn fingerprint(name: &str, key: &str, method: &str, input: Option<&Json>) -> Result<String> {
    let mut command = vec![json!(name), json!(key), json!(method)];
    command.extend(input.cloned());
    let bytes = canonical_encode(&Json::Array(command)).map_err(|e| invalid(e.to_string()))?;
    Ok(format!("{:x}", Sha256::digest(bytes)))
}

// The shared object wire format always uses unpadded base64url, including JSON null.
fn encode<T: Serialize + DeserializeOwned>(value: &T) -> Result<Value> {
    let json = serde_json::to_value(value)?;
    canonical_encode(&json).map_err(|e| invalid(e.to_string()))?;
    let bytes = serde_json::to_vec(&json)?;
    // Serde can encode non-finite numbers as null. Verify the next read before committing.
    let _: T = serde_json::from_slice(&bytes)?;
    Ok(Value {
        headers: None,
        data: Some(URL_SAFE_NO_PAD.encode(bytes)),
    })
}

fn decode<T: DeserializeOwned>(value: &Value) -> Result<T> {
    let data = value
        .data
        .as_ref()
        .ok_or_else(|| malformed_reply("missing object data"))?;
    let bytes = URL_SAFE_NO_PAD
        .decode(data)
        .map_err(ClientError::Base64Error)?;
    let logical: Json = serde_json::from_slice(&bytes).map_err(ClientError::MalformedReply)?;
    canonical_encode(&logical).map_err(|e| malformed_reply(e.to_string()))?;
    Ok(serde_json::from_value(logical)?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shared_object_command_vectors() {
        let vectors: Vec<Json> = serde_json::from_str(include_str!(
            "../../../../conformance/object_fingerprints.json"
        ))
        .unwrap();
        assert!(!vectors.is_empty());
        for v in vectors {
            let digest = fingerprint(
                v["name"].as_str().unwrap(),
                v["key"].as_str().unwrap(),
                v["method"].as_str().unwrap(),
                v.get("input"),
            )
            .unwrap();
            assert_eq!(digest, v["fingerprint"]);
        }
    }
}
