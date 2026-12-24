//! Host-admitted outgoing RAP over the existing HTTP capability.
//!
//! This is a single host-admitted plaintext read-only profile. RAP itself does
//! not provide durable acceptance, idempotency or a status endpoint. A separate
//! admitted status service must prove acceptance or absence; uncertainty never
//! permits automatic resend. No upstream implementation is copied here.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;
use std::future::Future;
use std::sync::Arc;
use std::task::Poll;

use async_trait::async_trait;
use futures_util::StreamExt;
use serde::Serialize;
use serde_json::Value;
use trogonai_harness_agent::external_work::{
    ExternalAcceptance, ExternalDispatchAuthority, ExternalLookup, ExternalTransport, ExternalTransportError,
    ProducerId, RegisteredOperation,
};
use trogonai_harness_host::http::{HttpRequest, HttpTransport};
use trogonai_harness_host::journal::JournalId;
use trogonai_harness_types::{ContentHash, Provenance, SecretBytes, ToolName};
use url::Url;

use crate::ReadOnlyTool;

pub use crate::constants::{MAX_INVOCATION_BYTES, MAX_SCHEMA_DEPTH, MAX_TOOLSET_BYTES, MAX_TOOLSET_TOOLS};

/// Exact endpoint pair selected by the embedding host, never by discovery JSON.
pub struct AdmittedRapEndpoint {
    base_url: String,
    invocation_url: String,
}

impl AdmittedRapEndpoint {
    /// Records host admission; the driver must still refuse unsafe URLs.
    #[must_use]
    pub fn admitted(base_url: String, invocation_url: String) -> Self {
        Self {
            base_url,
            invocation_url,
        }
    }

    /// Configured discovery base; append `/.well-known/rap-toolset`.
    #[must_use]
    pub fn base_url(&self) -> &str {
        &self.base_url
    }

    /// The only permitted invocation URL.
    #[must_use]
    pub fn invocation_url(&self) -> &str {
        &self.invocation_url
    }
}

/// A callback destination explicitly installed by the host.
pub struct CallbackDestination(String);

impl CallbackDestination {
    /// Records admission without granting the destination egress authority.
    #[must_use]
    pub fn admitted(url: String) -> Self {
        Self(url)
    }

    /// The destination that must be preserved in the exact invocation body.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// Outgoing authority with actual credentials and one admitted read-only tool.
///
/// All HTTP requests must use `Redirects::Returned`. Discovery cannot widen
/// endpoints, credential origins, the allowlist or the supported media profile.
pub struct OutboundBinding {
    producer: ProducerId,
    group: JournalId,
    endpoint: AdmittedRapEndpoint,
    callback: CallbackDestination,
    tool: ReadOnlyTool,
    authorization: SecretBytes,
}

impl OutboundBinding {
    /// Composes host authority without networking or registering an operation.
    #[must_use]
    pub fn new(
        producer: ProducerId,
        group: JournalId,
        endpoint: AdmittedRapEndpoint,
        callback: CallbackDestination,
        tool: ReadOnlyTool,
        authorization: SecretBytes,
    ) -> Self {
        Self {
            producer,
            group,
            endpoint,
            callback,
            tool,
            authorization,
        }
    }
}

impl fmt::Debug for OutboundBinding {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("OutboundBinding { redacted }")
    }
}

/// Fully validated discovery projected through the host's read-only allowlist.
#[derive(Debug, PartialEq, Eq)]
pub struct DiscoveredToolset {
    /// Only the explicitly configured tool may be exposed.
    pub tools: Vec<ToolName>,
}

/// Fixed outgoing errors never retain HTTP diagnostics, headers or bodies.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum OutboundError {
    /// The RED seam has no outgoing implementation yet.
    #[error("outgoing RAP not implemented")]
    NotImplemented,
    /// Host configuration is unsafe or inconsistent.
    #[error("outgoing RAP configuration refused")]
    InvalidConfiguration,
    /// Discovery failed strict JSON or schema validation.
    #[error("outgoing RAP toolset refused")]
    InvalidToolset,
    /// A byte, tool count or schema depth ceiling was exceeded.
    #[error("outgoing RAP limit exceeded")]
    TooLarge,
    /// The server returned an unsuccessful status, with its body redacted.
    #[error("outgoing RAP HTTP status {0}")]
    HttpStatus(u16),
    /// Host transport failed; its diagnostics are not propagated.
    #[error("outgoing RAP transport failed")]
    Transport,
    /// The requested media or lifecycle capability is outside this profile.
    #[error("outgoing RAP capability unsupported")]
    Unsupported,
}

/// Exact identity presented to a separately admitted controlled status service.
///
/// This is an injected host contract, not a RAP wire status schema. A 404 from
/// an arbitrary RAP URL cannot establish `ExternalLookup::Absent`.
pub struct ControlledStatusQuery<'a> {
    /// Configured service producer.
    pub producer: &'a ProducerId,
    /// Original conversation group.
    pub group: &'a JournalId,
    /// Exact original registration, including provider call ID and digest.
    pub operation: &'a RegisteredOperation,
    /// Host-admitted endpoint whose effect is being reconciled.
    pub endpoint: &'a AdmittedRapEndpoint,
    /// Original callback destination.
    pub callback: &'a CallbackDestination,
}

/// Independently admitted service evidence for this controlled pilot only.
#[async_trait(?Send)]
pub trait ControlledStatusService: Send + Sync {
    /// Looks up the same identity without creating an effect or resending POST.
    async fn lookup(&self, query: ControlledStatusQuery<'_>) -> Result<ExternalLookup, ExternalTransportError>;
}

/// Host HTTP adapter driven through the existing claimed external inbox API.
///
/// The request digest is SHA-256 of the invocation URL, one LF byte, then the
/// exact serialized invocation body. Credentials are excluded. The body order
/// is operation, arguments, id, call_id, callback_url, group_id; arguments use
/// canonical JSON object key order. No custom RAP wire fields are invented.
///
/// Worker effects must use `ExternalInbox` and the claimed transport entrypoints.
/// Direct discovery and unclaimed calls retain explicit embedding-host admission;
/// they do not provide worker takeover fencing or durable dispatch ordering.
pub struct RapOutbound {
    binding: OutboundBinding,
    http: Arc<dyn HttpTransport>,
    status: Option<Arc<dyn ControlledStatusService>>,
}

impl RapOutbound {
    /// Composes existing capabilities without a listener or concrete HTTP client.
    #[must_use]
    pub fn new(
        binding: OutboundBinding,
        http: Arc<dyn HttpTransport>,
        status: Option<Arc<dyn ControlledStatusService>>,
    ) -> Self {
        Self { binding, http, status }
    }

    /// Fetches and completely validates bounded discovery before exposing tools.
    ///
    /// Dispatch must validate discovery before POST, even if this method has not
    /// been called. Images, subscriptions, choices and migration remain outside
    /// the host's admitted plaintext terminal profile.
    pub async fn discover(&self) -> Result<DiscoveredToolset, OutboundError> {
        let discovered = self.load_discovery(None).await?;
        Ok(DiscoveredToolset {
            tools: vec![discovered.name],
        })
    }

    fn validate_binding(&self) -> Result<(), OutboundError> {
        let base = secure_url(self.binding.endpoint.base_url(), true)?;
        let invocation = secure_url(self.binding.endpoint.invocation_url(), false)?;
        secure_url(self.binding.callback.as_str(), false)?;
        if base.origin() != invocation.origin() || base.query().is_some() {
            return Err(OutboundError::InvalidConfiguration);
        }
        let credential = self.binding.authorization.expose();
        if credential.is_empty()
            || credential.len() > 8192
            || !credential.iter().all(|byte| (b' '..=b'~').contains(byte))
        {
            return Err(OutboundError::InvalidConfiguration);
        }
        Ok(())
    }

    async fn load_discovery(
        &self,
        authority: Option<&dyn ExternalDispatchAuthority>,
    ) -> Result<AdmittedTool, OutboundError> {
        self.validate_binding()?;
        let url = format!(
            "{}/.well-known/rap-toolset",
            self.binding.endpoint.base_url().trim_end_matches('/')
        );
        let request = HttpRequest::get(url)
            .header("authorization", self.binding.authorization.expose_text())
            .header("accept", "application/json")
            .unredirected();
        let mut response = guarded(authority, self.http.send(request))
            .await
            .map_err(|_| OutboundError::Transport)?
            .map_err(|_| OutboundError::Transport)?;
        if response.status != 200 {
            return Err(OutboundError::HttpStatus(response.status));
        }
        let mut body = Vec::new();
        while let Some(chunk) = guarded(authority, response.body.next())
            .await
            .map_err(|_| OutboundError::Transport)?
        {
            let chunk = chunk.map_err(|_| OutboundError::Transport)?;
            if chunk.len() > MAX_TOOLSET_BYTES.saturating_sub(body.len()) {
                return Err(OutboundError::TooLarge);
            }
            body.extend_from_slice(&chunk);
        }
        self.parse_toolset(&body)
    }

    fn parse_toolset(&self, bytes: &[u8]) -> Result<AdmittedTool, OutboundError> {
        let value = strict_json(bytes)?;
        let fields = object(&value)?;
        fields_only(fields, &["name", "endpoint", "tools", "needsMigration"])?;
        trogonai_harness_host::journal::JournalId::new(text(fields, "name")?)
            .map_err(|_| OutboundError::InvalidToolset)?;
        let endpoint = text(fields, "endpoint")?;
        secure_url(endpoint, false)?;
        if endpoint != self.binding.endpoint.invocation_url() {
            return Err(OutboundError::InvalidConfiguration);
        }
        if let Some(migration) = fields.get("needsMigration") {
            match migration.as_bool() {
                Some(false) => {}
                Some(true) => return Err(OutboundError::Unsupported),
                None => return Err(OutboundError::InvalidToolset),
            }
        }
        let tools = fields
            .get("tools")
            .and_then(Value::as_array)
            .ok_or(OutboundError::InvalidToolset)?;
        if tools.len() > MAX_TOOLSET_TOOLS {
            return Err(OutboundError::TooLarge);
        }
        let mut names = BTreeSet::new();
        let mut admitted = None;
        for tool in tools {
            let fields = object(tool)?;
            fields_only(fields, &["name", "description", "inputSchema", "annotations"])?;
            let name = ToolName::new(text(fields, "name")?).map_err(|_| OutboundError::InvalidToolset)?;
            if !names.insert(name.clone()) {
                return Err(OutboundError::InvalidToolset);
            }
            text(fields, "description")?;
            if fields
                .get("annotations")
                .is_some_and(|annotations| !annotations.is_object())
            {
                return Err(OutboundError::InvalidToolset);
            }
            let schema = ArgumentSchema::parse(fields.get("inputSchema").ok_or(OutboundError::InvalidToolset)?, 1)?;
            if !matches!(schema, ArgumentSchema::Object { .. }) {
                return Err(OutboundError::InvalidToolset);
            }
            if &name == self.binding.tool.name() {
                admitted = Some(AdmittedTool { name, schema });
            }
        }
        admitted.ok_or(OutboundError::Unsupported)
    }

    fn invocation(&self, operation: &RegisteredOperation) -> Result<(Vec<u8>, Value), ExternalTransportError> {
        self.validate_binding().map_err(|_| ExternalTransportError::Conflict)?;
        if &operation.call.name != self.binding.tool.name()
            || operation.call.provisional_id.is_some()
            || !matches!(operation.call.provenance, Provenance::Local)
        {
            return Err(ExternalTransportError::Conflict);
        }
        if operation.call.arguments_json.len() > MAX_INVOCATION_BYTES {
            return Err(ExternalTransportError::Conflict);
        }
        let arguments = canonical_json(
            strict_json(operation.call.arguments_json.as_bytes()).map_err(|_| ExternalTransportError::Conflict)?,
        );
        if !arguments.is_object() {
            return Err(ExternalTransportError::Conflict);
        }
        let body = serde_json::to_vec(&Invocation {
            operation: operation.call.name.as_str(),
            arguments: &arguments,
            id: operation.id.as_str(),
            call_id: operation.call.id.as_str(),
            callback_url: self.binding.callback.as_str(),
            group_id: self.binding.group.as_str(),
        })
        .map_err(|_| ExternalTransportError::Conflict)?;
        if body.len() > MAX_INVOCATION_BYTES {
            return Err(ExternalTransportError::Conflict);
        }
        let mut bound = self.binding.endpoint.invocation_url().as_bytes().to_vec();
        bound.push(b'\n');
        bound.extend_from_slice(&body);
        if ContentHash::of(&bound) != operation.request_digest {
            return Err(ExternalTransportError::Conflict);
        }
        Ok((body, arguments))
    }

    async fn controlled_lookup(
        &self,
        operation: &RegisteredOperation,
        authority: Option<&dyn ExternalDispatchAuthority>,
    ) -> Result<ExternalLookup, ExternalTransportError> {
        let Some(status) = &self.status else {
            return Ok(ExternalLookup::Unknown);
        };
        let evidence = guarded(
            authority,
            status.lookup(ControlledStatusQuery {
                producer: &self.binding.producer,
                group: &self.binding.group,
                operation,
                endpoint: &self.binding.endpoint,
                callback: &self.binding.callback,
            }),
        )
        .await??;
        if let ExternalLookup::Accepted(acceptance) = &evidence
            && (acceptance.producer != self.binding.producer
                || acceptance.operation != operation.id
                || acceptance.request_digest != operation.request_digest)
        {
            return Err(ExternalTransportError::Conflict);
        }
        Ok(evidence)
    }
}

impl fmt::Debug for RapOutbound {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("RapOutbound { redacted }")
    }
}

#[async_trait(?Send)]
impl ExternalTransport for RapOutbound {
    fn producer(&self) -> &ProducerId {
        &self.binding.producer
    }

    async fn dispatch(&self, operation: &RegisteredOperation) -> Result<ExternalAcceptance, ExternalTransportError> {
        self.dispatch_with_authority(operation, None).await
    }

    async fn lookup(&self, operation: &RegisteredOperation) -> Result<ExternalLookup, ExternalTransportError> {
        self.invocation(operation)?;
        self.controlled_lookup(operation, None).await
    }

    async fn dispatch_claimed(
        &self,
        operation: &RegisteredOperation,
        authority: &dyn ExternalDispatchAuthority,
    ) -> Result<ExternalAcceptance, ExternalTransportError> {
        self.dispatch_with_authority(operation, Some(authority)).await
    }

    async fn lookup_claimed(
        &self,
        operation: &RegisteredOperation,
        authority: &dyn ExternalDispatchAuthority,
    ) -> Result<ExternalLookup, ExternalTransportError> {
        check_authority(Some(authority))?;
        self.invocation(operation)?;
        self.controlled_lookup(operation, Some(authority)).await
    }
}

#[derive(Serialize)]
struct Invocation<'a> {
    operation: &'a str,
    arguments: &'a Value,
    id: &'a str,
    call_id: &'a str,
    callback_url: &'a str,
    group_id: &'a str,
}

struct AdmittedTool {
    name: ToolName,
    schema: ArgumentSchema,
}

enum ArgumentSchema {
    Object {
        properties: BTreeMap<String, Self>,
        required: BTreeSet<String>,
        additional: bool,
    },
    String,
}

impl ArgumentSchema {
    fn parse(value: &Value, depth: usize) -> Result<Self, OutboundError> {
        if depth > MAX_SCHEMA_DEPTH {
            return Err(OutboundError::TooLarge);
        }
        let fields = object(value)?;
        match text(fields, "type")? {
            "object" => {
                fields_only(
                    fields,
                    &[
                        "type",
                        "properties",
                        "required",
                        "additionalProperties",
                        "description",
                        "title",
                    ],
                )?;
                let mut properties = BTreeMap::new();
                if let Some(value) = fields.get("properties") {
                    for (name, schema) in object(value)? {
                        properties.insert(name.clone(), Self::parse(schema, depth + 1)?);
                    }
                }
                let mut required = BTreeSet::new();
                if let Some(value) = fields.get("required") {
                    for name in value.as_array().ok_or(OutboundError::InvalidToolset)? {
                        let name = name.as_str().ok_or(OutboundError::InvalidToolset)?;
                        if !properties.contains_key(name) || !required.insert(name.to_owned()) {
                            return Err(OutboundError::InvalidToolset);
                        }
                    }
                }
                let additional = match fields.get("additionalProperties") {
                    None => true,
                    Some(value) => value.as_bool().ok_or(OutboundError::InvalidToolset)?,
                };
                for key in ["description", "title"] {
                    if fields.get(key).is_some_and(|value| !value.is_string()) {
                        return Err(OutboundError::InvalidToolset);
                    }
                }
                Ok(Self::Object {
                    properties,
                    required,
                    additional,
                })
            }
            "string" => {
                fields_only(fields, &["type", "description", "title"])?;
                for key in ["description", "title"] {
                    if fields.get(key).is_some_and(|value| !value.is_string()) {
                        return Err(OutboundError::InvalidToolset);
                    }
                }
                Ok(Self::String)
            }
            _ => Err(OutboundError::InvalidToolset),
        }
    }

    fn accepts(&self, value: &Value) -> bool {
        match self {
            Self::String => value.is_string(),
            Self::Object {
                properties,
                required,
                additional,
            } => {
                let Some(values) = value.as_object() else {
                    return false;
                };
                required.iter().all(|name| values.contains_key(name))
                    && values
                        .iter()
                        .all(|(name, value)| properties.get(name).map_or(*additional, |schema| schema.accepts(value)))
            }
        }
    }
}

fn secure_url(raw: &str, base: bool) -> Result<Url, OutboundError> {
    if raw.len() > 8192 || !raw.bytes().all(|byte| byte > b' ' && byte < 0x7f) || raw.contains('\\') {
        return Err(OutboundError::InvalidConfiguration);
    }
    let url = Url::parse(raw).map_err(|_| OutboundError::InvalidConfiguration)?;
    let authority = raw
        .strip_prefix("https://")
        .and_then(|rest| rest.split('/').next())
        .ok_or(OutboundError::InvalidConfiguration)?;
    if url.scheme() != "https"
        || url.host_str().is_none()
        || !url.username().is_empty()
        || url.password().is_some()
        || authority.contains('@')
        || url.fragment().is_some()
        || (url.as_str() != raw && !(base && url.as_str() == format!("{raw}/")))
    {
        return Err(OutboundError::InvalidConfiguration);
    }
    Ok(url)
}

fn strict_json(bytes: &[u8]) -> Result<Value, OutboundError> {
    let text = std::str::from_utf8(bytes).map_err(|_| OutboundError::InvalidToolset)?;
    if !trogonai_harness_types::json::is_strict_document(text) {
        return Err(OutboundError::InvalidToolset);
    }
    serde_json::from_str(text).map_err(|_| OutboundError::InvalidToolset)
}

fn object(value: &Value) -> Result<&serde_json::Map<String, Value>, OutboundError> {
    value.as_object().ok_or(OutboundError::InvalidToolset)
}

fn text<'a>(fields: &'a serde_json::Map<String, Value>, key: &str) -> Result<&'a str, OutboundError> {
    fields
        .get(key)
        .and_then(Value::as_str)
        .ok_or(OutboundError::InvalidToolset)
}

fn fields_only(fields: &serde_json::Map<String, Value>, allowed: &[&str]) -> Result<(), OutboundError> {
    if fields.keys().any(|key| !allowed.contains(&key.as_str())) {
        return Err(OutboundError::InvalidToolset);
    }
    Ok(())
}

fn canonical_json(value: Value) -> Value {
    match value {
        Value::Object(fields) => Value::Object(
            fields
                .into_iter()
                .map(|(key, value)| (key, canonical_json(value)))
                .collect::<BTreeMap<_, _>>()
                .into_iter()
                .collect(),
        ),
        Value::Array(items) => Value::Array(items.into_iter().map(canonical_json).collect()),
        scalar => scalar,
    }
}

impl RapOutbound {
    async fn dispatch_with_authority(
        &self,
        operation: &RegisteredOperation,
        authority: Option<&dyn ExternalDispatchAuthority>,
    ) -> Result<ExternalAcceptance, ExternalTransportError> {
        check_authority(authority)?;
        let (body, arguments) = self.invocation(operation)?;
        let tool = self
            .load_discovery(authority)
            .await
            .map_err(|_| ExternalTransportError::Indeterminate)?;
        if !tool.schema.accepts(&arguments) {
            return Err(ExternalTransportError::Conflict);
        }
        let request = HttpRequest::post_json(self.binding.endpoint.invocation_url(), body)
            .header("authorization", self.binding.authorization.expose_text())
            .header("accept", "application/json")
            .unredirected();
        check_authority(authority)?;
        let response = guarded(authority, self.http.send(request))
            .await?
            .map_err(|_| ExternalTransportError::Indeterminate)?;
        if response.status != 200 {
            return Err(ExternalTransportError::Indeterminate);
        }
        match self.controlled_lookup(operation, authority).await? {
            ExternalLookup::Accepted(acceptance) => Ok(acceptance),
            ExternalLookup::Absent | ExternalLookup::Unknown => Err(ExternalTransportError::Indeterminate),
        }
    }
}

fn check_authority(authority: Option<&dyn ExternalDispatchAuthority>) -> Result<(), ExternalTransportError> {
    if let Some(authority) = authority {
        authority.check().map_err(|_| ExternalTransportError::Indeterminate)?;
    }
    Ok(())
}

async fn guarded<T>(
    authority: Option<&dyn ExternalDispatchAuthority>,
    future: impl Future<Output = T>,
) -> Result<T, ExternalTransportError> {
    let mut future = std::pin::pin!(future);
    futures_util::future::poll_fn(|cx| {
        if let Err(error) = check_authority(authority) {
            return Poll::Ready(Err(error));
        }
        let result = future.as_mut().poll(cx);
        if let Err(error) = check_authority(authority) {
            return Poll::Ready(Err(error));
        }
        result.map(Ok)
    })
    .await
}
