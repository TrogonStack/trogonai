//! Host-owned RAP terminal result admission, without a listener or HTTP client.
//!
//! The plaintext terminal profile accepts only authenticated, bounded POST JSON.
//! Structured content, display segments, subscriptions, choices and migration
//! are unsupported. Admission persists a result without applying it or waking a model.
//!
//! The wire contract targets the public RAP specification at
//! <https://github.com/hydro-project/infinity/tree/e1a3e4b36e5f6143e03a59a7ad86e1abacfd22e8/docs/docs/rap/spec>.
//! This is original code, with no upstream implementation copied or linked.
//! That specification is distributed under Apache-2.0. Its NOTICE credits
//! Copyright 2026 Hydro Contributors and Copyright 2026 Amazon.com, Inc. or its
//! affiliates, with Amazon Web Services as initial developer of some parts.

mod constants;
pub mod http;
pub mod outbound;

use std::collections::BTreeMap;
use std::fmt;
use std::sync::Arc;

use serde::de::{Error as _, MapAccess, Visitor};
use serde::{Deserialize, Deserializer};
use serde_json::Value;

use trogonai_harness_acp::external_inbox::ExternalInbox;
use trogonai_harness_agent::external_work::{
    DeliveryId, ExternalReceipt, ExternalWorkError, ProducerId, RegisteredOperation,
};
use trogonai_harness_agent::portable_journal::{Journal, JournalToolResult};
use trogonai_harness_host::handoff::HandoffStore;
use trogonai_harness_host::http::Method;
use trogonai_harness_host::journal::JournalId;
use trogonai_harness_types::{PersistedToolStatus, SecretBytes, ToolName};

pub use constants::{MAX_CALLBACK_BODY_BYTES, MAX_CALLBACK_TEXT_BYTES};

/// A credential verifier's bounded refusal, without credential diagnostics.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("callback authentication rejected")]
pub struct AuthenticationRejectedError;

/// Former name of [`AuthenticationRejectedError`]; kept for the type position only.
pub type AuthenticationRejected = AuthenticationRejectedError;

/// Host-injected authentication for a configured producer.
///
/// The public request handler must invoke this verifier for each bounded request
/// before journal access, including requests with missing credentials. The
/// producer argument comes from host configuration, never from callback JSON.
pub trait CallbackVerifier: Send + Sync {
    /// Checks raw authorization credentials against the admitted producer.
    fn verify(
        &self,
        producer: &ProducerId,
        authorization: Option<&SecretBytes>,
    ) -> Result<(), AuthenticationRejectedError>;
}

/// A read-only tool selected by host policy before exposing a callback route.
///
/// Construction records host admission. A wire field cannot construct or widen
/// this capability, and callback intake never executes the tool.
pub struct ReadOnlyTool(ToolName);

impl ReadOnlyTool {
    /// Records the tool name whose read-only behavior the host has admitted.
    #[must_use]
    pub fn admitted(name: ToolName) -> Self {
        Self(name)
    }

    /// The one configured tool name.
    #[must_use]
    pub fn name(&self) -> &ToolName {
        &self.0
    }
}

/// An inbox and producer/session capability installed by the embedding host.
///
/// Construction creates the inbox from the same store, producer and journal
/// used for validation. Wire locators never select a store or create a binding.
pub struct ProducerBinding {
    inbox: ExternalInbox,
    store: Arc<dyn HandoffStore>,
    producer: ProducerId,
    group: JournalId,
    tool: ReadOnlyTool,
    verifier: Arc<dyn CallbackVerifier>,
}

impl ProducerBinding {
    /// Binds a host store to one producer, journal and authentication policy.
    #[must_use]
    pub fn new(
        store: Arc<dyn HandoffStore>,
        producer: ProducerId,
        group: JournalId,
        tool: ReadOnlyTool,
        verifier: Arc<dyn CallbackVerifier>,
    ) -> Self {
        Self {
            inbox: ExternalInbox::new(store.clone(), group.clone(), producer.clone()),
            store,
            producer,
            group,
            tool,
            verifier,
        }
    }
}

/// Raw request metadata and bounded bytes from the embedding HTTP listener.
///
/// A listener must also cap streaming collection at [`MAX_CALLBACK_BODY_BYTES`]
/// before allocating this slice. There is no preauthenticated boolean.
pub struct CallbackRequest<'a> {
    /// Actual request method.
    pub method: Method,
    /// Actual Content-Type header, absent when the sender omitted it.
    pub content_type: Option<&'a str>,
    /// Raw Authorization header held in the existing secret value type.
    pub authorization: Option<&'a SecretBytes>,
    /// Untrusted UTF-8 JSON bytes; never include these in diagnostics.
    pub body: &'a [u8],
}

impl fmt::Debug for CallbackRequest<'_> {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("CallbackRequest")
            .field("method", &self.method)
            .field("body_bytes", &self.body.len())
            .finish_non_exhaustive()
    }
}

/// Successful callback acknowledgement backed by an existing durable receipt.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CallbackAck {
    /// HTTP 200 for an accepted terminal result or its exact retry.
    pub status: u16,
    /// Stable journal acceptance identity, without execution authority.
    pub receipt: ExternalReceipt,
}

/// A sanitized refusal from the RAP request boundary.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum RapError {
    /// The request did not authenticate as the configured producer.
    #[error("callback unauthorized")]
    Unauthorized,
    /// RAP callbacks require POST.
    #[error("callback method refused")]
    MethodNotAllowed,
    /// RAP callbacks require application/json.
    #[error("callback media type refused")]
    UnsupportedMediaType,
    /// The request did not satisfy the declared JSON schema.
    #[error("invalid callback payload")]
    InvalidPayload,
    /// Encoded or decoded input exceeded a hard limit.
    #[error("callback too large")]
    TooLarge,
    /// An authenticated locator does not match host-owned scope or call identity.
    #[error("callback scope mismatch")]
    ScopeMismatch,
    /// The host has not registered this operation for this producer.
    #[error("callback operation unknown")]
    UnknownOperation,
    /// A stable result identity was reused with different completion content.
    #[error("callback result conflict")]
    Conflict,
    /// This pilot does not support the requested callback capability or media.
    #[error("callback capability unsupported")]
    Unsupported,
    /// Persistence did not acknowledge the result. Retry only the same identity.
    #[error("callback persistence unacknowledged")]
    PersistenceUnacknowledged,
}

/// One host-configured terminal-result route for a registered read-only call.
///
/// RAP `id` must equal the host operation ID. RAP `call_id` must preserve the
/// registered provider call ID. A single terminal result uses the invocation ID
/// as its stable delivery ID within the producer/operation scope. Subscription
/// events have no such identity and are explicitly unsupported.
pub struct RapHost {
    binding: ProducerBinding,
    operation: RegisteredOperation,
}

impl RapHost {
    /// Composes existing host capabilities without opening a network listener.
    ///
    /// The embedding worker first registers `operation` under its current claim
    /// through an inbox with the binding's store, producer and journal. Handling
    /// still verifies that exact retained registration. This constructor grants
    /// no permission to register, dispatch, apply, or execute a call.
    #[must_use]
    pub fn new(binding: ProducerBinding, operation: RegisteredOperation) -> Self {
        Self { binding, operation }
    }

    /// Authenticates and validates one request before durable inbox admission.
    ///
    /// Success is permitted only after `ExternalInbox::accept` acknowledges the
    /// exact completion. This boundary never applies a result or starts a model.
    /// Every request within the encoded body bound reaches the verifier before
    /// parsing, method/media validation or journal access. Only the bare
    /// `application/json` media type is admitted in this profile. JSON nesting
    /// is limited by the decoder's default recursion limit of 128.
    pub async fn handle_request(&self, request: CallbackRequest<'_>) -> Result<CallbackAck, RapError> {
        if request.body.len() > MAX_CALLBACK_BODY_BYTES {
            return Err(RapError::TooLarge);
        }
        let binding = &self.binding;
        binding
            .verifier
            .verify(&binding.producer, request.authorization)
            .map_err(|_| RapError::Unauthorized)?;
        if request.method != Method::Post {
            return Err(RapError::MethodNotAllowed);
        }
        if !request
            .content_type
            .is_some_and(|media| media.eq_ignore_ascii_case("application/json"))
        {
            return Err(RapError::UnsupportedMediaType);
        }
        let StrictObject(fields) = serde_json::from_slice(request.body).map_err(|_| RapError::InvalidPayload)?;
        if string(&fields, "type")? != "tool_result" {
            return Err(RapError::Unsupported);
        }
        if fields.keys().any(|key| {
            !matches!(
                key.as_str(),
                "type" | "group_id" | "id" | "call_id" | "text" | "content" | "display_as" | "subscription"
            )
        }) {
            return Err(RapError::InvalidPayload);
        }
        if ["content", "display_as", "subscription"]
            .iter()
            .any(|key| fields.contains_key(*key))
        {
            return Err(RapError::Unsupported);
        }
        let text = string(&fields, "text")?;
        if text.len() > MAX_CALLBACK_TEXT_BYTES {
            return Err(RapError::TooLarge);
        }
        let call_id = match fields.get("call_id") {
            None | Some(Value::Null) => None,
            Some(Value::String(value)) => Some(value.as_str()),
            Some(_) => return Err(RapError::InvalidPayload),
        };
        if string(&fields, "group_id")? != binding.group.as_str()
            || string(&fields, "id")? != self.operation.id.as_str()
            || call_id != Some(self.operation.call.id.as_str())
            || binding.tool.name() != &self.operation.call.name
        {
            return Err(RapError::ScopeMismatch);
        }
        let journal = Journal::open(binding.store.clone(), binding.group.clone())
            .await
            .map_err(|_| RapError::PersistenceUnacknowledged)?;
        let registered = journal
            .state()
            .external_operations()
            .iter()
            .find(|registered| {
                registered.producer() == &binding.producer && registered.registration().id == self.operation.id
            })
            .ok_or(RapError::UnknownOperation)?;
        if registered.registration() != &self.operation {
            return Err(RapError::ScopeMismatch);
        }
        let delivery = DeliveryId::new(self.operation.id.as_str()).map_err(|_| RapError::ScopeMismatch)?;
        let result = JournalToolResult::new(
            self.operation.call.id.clone(),
            self.operation.call.name.clone(),
            PersistedToolStatus::Success,
            text.to_owned(),
            Vec::new(),
        );
        let receipt = binding
            .inbox
            .accept(&self.operation.id, delivery, result)
            .await
            .map_err(map_admission_error)?;
        Ok(CallbackAck { status: 200, receipt })
    }
}

fn map_admission_error(error: ExternalWorkError) -> RapError {
    match error {
        ExternalWorkError::UnknownOperation => RapError::UnknownOperation,
        ExternalWorkError::Conflict => RapError::Conflict,
        ExternalWorkError::TooLarge => RapError::TooLarge,
        ExternalWorkError::Unsupported => RapError::Unsupported,
        ExternalWorkError::Invalid | ExternalWorkError::Authority(_) => RapError::ScopeMismatch,
        ExternalWorkError::Indeterminate(_)
        | ExternalWorkError::Journal(_)
        | ExternalWorkError::NeedsReconciliation => RapError::PersistenceUnacknowledged,
    }
}

fn string<'a>(fields: &'a BTreeMap<String, Value>, key: &str) -> Result<&'a str, RapError> {
    fields.get(key).and_then(Value::as_str).ok_or(RapError::InvalidPayload)
}

struct StrictObject(BTreeMap<String, Value>);

impl<'de> Deserialize<'de> for StrictObject {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct ObjectVisitor;

        impl<'de> Visitor<'de> for ObjectVisitor {
            type Value = StrictObject;

            fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                formatter.write_str("a callback object with unique fields")
            }

            fn visit_map<M: MapAccess<'de>>(self, mut map: M) -> Result<Self::Value, M::Error> {
                let mut fields = BTreeMap::new();
                while let Some(key) = map.next_key::<String>()? {
                    if fields.contains_key(&key) {
                        return Err(M::Error::custom("duplicate callback field"));
                    }
                    fields.insert(key, map.next_value()?);
                }
                Ok(StrictObject(fields))
            }
        }

        deserializer.deserialize_map(ObjectVisitor)
    }
}
