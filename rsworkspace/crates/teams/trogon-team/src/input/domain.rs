use serde::de::Error as _;
use serde::{Deserialize, Deserializer, Serialize};

use super::{INPUT_MAX_LIFETIME_MS, InputError};

macro_rules! opaque_id {
    ($name:ident) => {
        #[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize)]
        pub struct $name(String);

        impl $name {
            pub fn new(value: impl Into<String>) -> Result<Self, InputError> {
                let value = value.into();
                if value.is_empty() {
                    return Err(InputError::InvalidId);
                }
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
opaque_id!(AttachmentId);
opaque_id!(PeerMessageId);
opaque_id!(RequestId);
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

/// Fixed review choices for the first safe user-facing question.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReviewChoice {
    Correctness,
    Security,
    Performance,
}

impl ReviewChoice {
    pub const ALL: [Self; 3] = [Self::Correctness, Self::Security, Self::Performance];
}

/// Closed Person decision: one review choice or an explicit decline.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SessionInputDecision {
    Correctness,
    Security,
    Performance,
    Decline,
}

impl SessionInputDecision {
    pub fn choice(self) -> Option<ReviewChoice> {
        match self {
            Self::Correctness => Some(ReviewChoice::Correctness),
            Self::Security => Some(ReviewChoice::Security),
            Self::Performance => Some(ReviewChoice::Performance),
            Self::Decline => None,
        }
    }
}

impl From<ReviewChoice> for SessionInputDecision {
    fn from(choice: ReviewChoice) -> Self {
        match choice {
            ReviewChoice::Correctness => Self::Correctness,
            ReviewChoice::Security => Self::Security,
            ReviewChoice::Performance => Self::Performance,
        }
    }
}

/// Tenant through peer-message binding that identifies one input stream.
///
/// Construct the fields directly; [`InputStreamId::try_from`] validates them.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct InputScope {
    pub tenant_id: String,
    pub project_id: String,
    pub team_id: String,
    pub agent_id: AgentId,
    pub managed_session_id: ManagedSessionId,
    pub caller_id: CallerId,
    pub attachment_id: AttachmentId,
    pub peer_message_id: PeerMessageId,
    pub request_id: RequestId,
}

impl InputScope {
    pub(super) fn validate(&self) -> Result<(), InputError> {
        if self.tenant_id.is_empty() || self.project_id.is_empty() || self.team_id.is_empty() {
            return Err(InputError::InvalidScope);
        }
        for id in [
            self.agent_id.as_str(),
            self.managed_session_id.as_str(),
            self.caller_id.as_str(),
            self.attachment_id.as_str(),
            self.peer_message_id.as_str(),
            self.request_id.as_str(),
        ] {
            if id.is_empty() {
                return Err(InputError::InvalidScope);
            }
        }
        Ok(())
    }
}

impl<'de> Deserialize<'de> for InputScope {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        #[serde(deny_unknown_fields)]
        struct Raw {
            tenant_id: String,
            project_id: String,
            team_id: String,
            agent_id: AgentId,
            managed_session_id: ManagedSessionId,
            caller_id: CallerId,
            attachment_id: AttachmentId,
            peer_message_id: PeerMessageId,
            request_id: RequestId,
        }

        let raw = Raw::deserialize(deserializer)?;
        let scope = Self {
            tenant_id: raw.tenant_id,
            project_id: raw.project_id,
            team_id: raw.team_id,
            agent_id: raw.agent_id,
            managed_session_id: raw.managed_session_id,
            caller_id: raw.caller_id,
            attachment_id: raw.attachment_id,
            peer_message_id: raw.peer_message_id,
            request_id: raw.request_id,
        };
        scope.validate().map_err(D::Error::custom)?;
        Ok(scope)
    }
}

/// Stream key for one Session input request history.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InputStreamId {
    scope: InputScope,
    key: String,
}

impl InputStreamId {
    pub fn scope(&self) -> &InputScope {
        &self.scope
    }
}

impl TryFrom<InputScope> for InputStreamId {
    type Error = InputError;

    fn try_from(scope: InputScope) -> Result<Self, Self::Error> {
        scope.validate()?;
        let key = format!(
            "input:{}:{}:{}:{}:{}:{}:{}:{}:{}:{}{}{}{}{}{}{}{}{}",
            scope.tenant_id.len(),
            scope.project_id.len(),
            scope.team_id.len(),
            scope.agent_id.as_str().len(),
            scope.managed_session_id.as_str().len(),
            scope.caller_id.as_str().len(),
            scope.attachment_id.as_str().len(),
            scope.peer_message_id.as_str().len(),
            scope.request_id.as_str().len(),
            scope.tenant_id,
            scope.project_id,
            scope.team_id,
            scope.agent_id.as_str(),
            scope.managed_session_id.as_str(),
            scope.caller_id.as_str(),
            scope.attachment_id.as_str(),
            scope.peer_message_id.as_str(),
            scope.request_id.as_str(),
        );
        Ok(Self { scope, key })
    }
}

impl AsRef<str> for InputStreamId {
    fn as_ref(&self) -> &str {
        &self.key
    }
}

impl std::fmt::Display for InputStreamId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.key)
    }
}

/// Rejects empty or overlong request windows. Expiry is exclusive.
pub(super) fn validate_lifetime(requested_at: UnixMillis, expires_at: UnixMillis) -> Result<(), InputError> {
    if expires_at <= requested_at {
        return Err(InputError::InvalidExpiry);
    }
    let lifetime = expires_at.get().saturating_sub(requested_at.get());
    if lifetime == 0 || lifetime > INPUT_MAX_LIFETIME_MS {
        return Err(InputError::InvalidExpiry);
    }
    Ok(())
}
