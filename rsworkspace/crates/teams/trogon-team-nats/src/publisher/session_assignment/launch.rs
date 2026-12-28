use trogon_team_service::TeamServiceError;

/// Start digest and attempt ID measured for an active Ready launch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReadyAttemptPin {
    attempt_id: String,
    start_digest: [u8; 32],
}

impl ReadyAttemptPin {
    pub fn new(attempt_id: impl Into<String>, start_digest: [u8; 32]) -> Result<Self, TeamServiceError> {
        let attempt_id = attempt_id.into();
        if attempt_id.is_empty() {
            return Err(TeamServiceError::InvalidInput);
        }
        Ok(Self {
            attempt_id,
            start_digest,
        })
    }

    pub fn attempt_id(&self) -> &str {
        &self.attempt_id
    }

    pub fn start_digest(&self) -> &[u8; 32] {
        &self.start_digest
    }
}
