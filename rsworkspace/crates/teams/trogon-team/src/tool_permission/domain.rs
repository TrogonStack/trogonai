use std::num::NonZeroU64;

use serde::de::Error as _;
use serde::{Deserialize, Deserializer, Serialize};

use super::{
    TOOL_PERMISSION_MAX_LIFETIME_MS, ToolPermissionError,
    constants::{TOOL_PERMISSION_MAX_OPAQUE_ID_LEN, TOOL_PERMISSION_MAX_SCOPE_ID_LEN},
};

macro_rules! opaque_id {
    ($name:ident) => {
        #[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize)]
        pub struct $name(String);

        impl $name {
            pub fn new(value: impl Into<String>) -> Result<Self, ToolPermissionError> {
                let value = value.into();
                validate_opaque_id(&value)?;
                Ok(Self(value))
            }

            pub fn as_str(&self) -> &str {
                &self.0
            }
        }

        impl<'de> Deserialize<'de> for $name {
            fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
                let value = String::deserialize(deserializer)?;
                Self::new(value).map_err(D::Error::custom)
            }
        }
    };
}

opaque_id!(AgentId);
opaque_id!(ManagedSessionId);
opaque_id!(CallerId);
opaque_id!(NativeSessionId);
opaque_id!(AttachmentId);
opaque_id!(ToolCallId);
opaque_id!(PersonId);

/// Instant as Unix milliseconds supplied by the trusted host.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct UnixMillis(u64);

impl UnixMillis {
    pub fn new(value: u64) -> Self {
        Self(value)
    }

    pub fn get(self) -> u64 {
        self.0
    }
}

/// Closed Person decision for one tool call. Never AllowAlways.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ToolPermissionDecision {
    ApproveOnce,
    Deny,
}

/// Tenant through digests that identify one tool-permission stream.
///
/// Construct the fields directly; [`ToolPermissionStreamId::try_from`] validates them.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct ToolPermissionScope {
    pub tenant_id: String,
    pub project_id: String,
    pub team_id: String,
    pub agent_id: AgentId,
    pub agent_revision: NonZeroU64,
    pub managed_session_id: ManagedSessionId,
    pub caller_id: CallerId,
    pub native_session_id: NativeSessionId,
    pub attachment_id: AttachmentId,
    pub reserved_turn: NonZeroU64,
    pub tool_call_id: ToolCallId,
    pub operation_digest: [u8; 32],
    pub arguments_digest: [u8; 32],
}

impl ToolPermissionScope {
    pub(super) fn validate(&self) -> Result<(), ToolPermissionError> {
        for id in [&self.tenant_id, &self.project_id, &self.team_id] {
            validate_scope_id(id)?;
        }
        Ok(())
    }
}

impl<'de> Deserialize<'de> for ToolPermissionScope {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        struct Raw {
            tenant_id: String,
            project_id: String,
            team_id: String,
            agent_id: AgentId,
            agent_revision: NonZeroU64,
            managed_session_id: ManagedSessionId,
            caller_id: CallerId,
            native_session_id: NativeSessionId,
            attachment_id: AttachmentId,
            reserved_turn: NonZeroU64,
            tool_call_id: ToolCallId,
            operation_digest: [u8; 32],
            arguments_digest: [u8; 32],
        }

        let raw = Raw::deserialize(deserializer)?;
        let scope = Self {
            tenant_id: raw.tenant_id,
            project_id: raw.project_id,
            team_id: raw.team_id,
            agent_id: raw.agent_id,
            agent_revision: raw.agent_revision,
            managed_session_id: raw.managed_session_id,
            caller_id: raw.caller_id,
            native_session_id: raw.native_session_id,
            attachment_id: raw.attachment_id,
            reserved_turn: raw.reserved_turn,
            tool_call_id: raw.tool_call_id,
            operation_digest: raw.operation_digest,
            arguments_digest: raw.arguments_digest,
        };
        scope.validate().map_err(D::Error::custom)?;
        Ok(scope)
    }
}

/// Stream key for one human tool-permission decision history.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToolPermissionStreamId {
    scope: ToolPermissionScope,
    key: String,
}

impl ToolPermissionStreamId {
    pub fn scope(&self) -> &ToolPermissionScope {
        &self.scope
    }
}

impl TryFrom<ToolPermissionScope> for ToolPermissionStreamId {
    type Error = ToolPermissionError;

    fn try_from(scope: ToolPermissionScope) -> Result<Self, Self::Error> {
        scope.validate()?;
        let operation = digest_hex(&scope.operation_digest);
        let arguments = digest_hex(&scope.arguments_digest);
        // Length-framed variable fields, then fixed numerics and digests in the
        // colon section, then concatenated values, same shape as role-policy/input.
        let key = format!(
            "tool-permission:{}:{}:{}:{}:{}:{}:{}:{}:{}:{}:{}:{}:{}:{}{}{}{}{}{}{}{}{}",
            scope.tenant_id.len(),
            scope.project_id.len(),
            scope.team_id.len(),
            scope.agent_id.as_str().len(),
            scope.agent_revision,
            scope.managed_session_id.as_str().len(),
            scope.caller_id.as_str().len(),
            scope.native_session_id.as_str().len(),
            scope.attachment_id.as_str().len(),
            scope.reserved_turn,
            scope.tool_call_id.as_str().len(),
            operation,
            arguments,
            scope.tenant_id,
            scope.project_id,
            scope.team_id,
            scope.agent_id.as_str(),
            scope.managed_session_id.as_str(),
            scope.caller_id.as_str(),
            scope.native_session_id.as_str(),
            scope.attachment_id.as_str(),
            scope.tool_call_id.as_str(),
        );
        Ok(Self { scope, key })
    }
}

impl AsRef<str> for ToolPermissionStreamId {
    fn as_ref(&self) -> &str {
        &self.key
    }
}

impl std::fmt::Display for ToolPermissionStreamId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.key)
    }
}

/// Rejects empty or overlong request windows. Expiry is exclusive.
pub(super) fn validate_lifetime(requested_at: UnixMillis, expires_at: UnixMillis) -> Result<(), ToolPermissionError> {
    if expires_at <= requested_at {
        return Err(ToolPermissionError::InvalidExpiry);
    }
    let lifetime = expires_at.get().saturating_sub(requested_at.get());
    if lifetime == 0 || lifetime > TOOL_PERMISSION_MAX_LIFETIME_MS {
        return Err(ToolPermissionError::InvalidExpiry);
    }
    Ok(())
}

pub(super) fn require_agent(scope: &ToolPermissionScope, agent_id: &AgentId) -> Result<(), ToolPermissionError> {
    if agent_id != &scope.agent_id {
        return Err(ToolPermissionError::WrongAgent);
    }
    Ok(())
}

fn validate_opaque_id(value: &str) -> Result<(), ToolPermissionError> {
    if value.trim().is_empty() || value.len() > TOOL_PERMISSION_MAX_OPAQUE_ID_LEN || value.chars().any(char::is_control)
    {
        return Err(ToolPermissionError::InvalidId);
    }
    Ok(())
}

fn validate_scope_id(value: &str) -> Result<(), ToolPermissionError> {
    if value.trim().is_empty()
        || value.trim() != value
        || value.len() > TOOL_PERMISSION_MAX_SCOPE_ID_LEN
        || value.chars().any(char::is_control)
    {
        return Err(ToolPermissionError::InvalidScope);
    }
    Ok(())
}

fn digest_hex(digest: &[u8; 32]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(64);
    for byte in digest {
        out.push(HEX[(byte >> 4) as usize] as char);
        out.push(HEX[(byte & 0xf) as usize] as char);
    }
    out
}
