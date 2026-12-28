use trogon_team_service::TeamServiceError;

/// Broker account already verified by the trusted Session owner.
///
/// This is the NATS account identity for the Ready launch. It is distinct from
/// the logical tenant ID stored in the assignment and Session binding.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VerifiedBrokerAccount(String);

impl VerifiedBrokerAccount {
    /// Build from an account key the caller has already authenticated.
    pub fn from_verified(account: impl Into<String>) -> Result<Self, TeamServiceError> {
        let account = account.into();
        if account.is_empty() {
            return Err(TeamServiceError::InvalidInput);
        }
        Ok(Self(account))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}
