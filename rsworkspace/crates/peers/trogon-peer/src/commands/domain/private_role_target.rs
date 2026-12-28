use super::peer_value_error::{self, PeerValueError};
use trogonai_proto::peers::v1alpha1 as proto;

/// Validated private-role send selector persisted on outbox entries.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PrivateRoleTarget {
    role_id: String,
    budget: u64,
    required_capabilities: Vec<String>,
}

impl PrivateRoleTarget {
    pub fn role_id(&self) -> &str {
        &self.role_id
    }

    pub fn budget(&self) -> u64 {
        self.budget
    }

    pub fn required_capabilities(&self) -> &[String] {
        &self.required_capabilities
    }

    pub(crate) fn to_proto(&self) -> proto::PrivateRoleTarget {
        proto::PrivateRoleTarget {
            role_id: Some(self.role_id.clone()),
            budget: Some(self.budget),
            required_capabilities: self.required_capabilities.clone(),
        }
    }
}

impl TryFrom<proto::PrivateRoleTarget> for PrivateRoleTarget {
    type Error = PeerValueError;

    fn try_from(value: proto::PrivateRoleTarget) -> Result<Self, Self::Error> {
        fn identifier(value: String) -> Result<String, PeerValueError> {
            if value.trim() != value {
                return Err(PeerValueError::InvalidCharacter);
            }
            peer_value_error::parse_text(value, 128)
        }
        let role_id = identifier(value.role_id.ok_or(PeerValueError::Empty)?)?;
        let budget = value.budget.filter(|n| *n > 0).ok_or(PeerValueError::InvalidBudget)?;
        if value.required_capabilities.len() > 16 {
            return Err(PeerValueError::TooManyCapabilities);
        }
        if value.required_capabilities.windows(2).any(|pair| pair[0] >= pair[1]) {
            return Err(PeerValueError::UnorderedCapabilities);
        }
        let required_capabilities = value
            .required_capabilities
            .into_iter()
            .map(identifier)
            .collect::<Result<_, _>>()?;
        Ok(Self {
            role_id,
            budget,
            required_capabilities,
        })
    }
}
