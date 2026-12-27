//! Where each stream lives: one subject per vault, item, grant and attempt
//! under `agent_vault.events`.

use async_nats::jetstream;
use trogon_agent_vault_domain::domain::{AttemptId, GrantId, ItemId, VaultId};
use trogon_decider_nats::{
    StreamStoreError, StreamSubject, StreamSubjectResolver, SubjectScope, SubjectScopeError, SubjectState,
    subject_current_position,
};

use crate::constants::{
    ATTEMPT_SUBJECT_PREFIX, EVENT_SUBJECT_ROOT, GRANT_SUBJECT_PREFIX, ITEM_SUBJECT_PREFIX, VAULT_SUBJECT_PREFIX,
};

#[derive(Debug, Clone)]
pub struct AgentVaultSubjects {
    scope: SubjectScope,
}

#[derive(Debug, thiserror::Error)]
pub enum AgentVaultSubjectError {
    #[error("agent vault subject is invalid: {0}")]
    Subject(#[from] async_nats::subject::SubjectError),
    #[error(transparent)]
    Store(#[from] StreamStoreError),
}

impl AgentVaultSubjects {
    pub fn new() -> Result<Self, SubjectScopeError> {
        Ok(Self {
            scope: SubjectScope::new(EVENT_SUBJECT_ROOT)?,
        })
    }

    pub fn scope(&self) -> &SubjectScope {
        &self.scope
    }
}

macro_rules! resolver {
    ($id:ty, $prefix:expr) => {
        impl StreamSubjectResolver<$id> for AgentVaultSubjects {
            type Error = AgentVaultSubjectError;

            fn subject_scope(&self) -> Option<&SubjectScope> {
                Some(&self.scope)
            }

            async fn resolve_subject_state(
                &self,
                events_stream: &jetstream::stream::Stream,
                stream_id: &$id,
            ) -> Result<SubjectState, Self::Error> {
                let subject = StreamSubject::new(format!("{}{}", $prefix, stream_id.as_str()))?;
                let current_position = subject_current_position(events_stream, &subject).await?;
                Ok(SubjectState {
                    subject,
                    current_position,
                })
            }
        }
    };
}

resolver!(VaultId, VAULT_SUBJECT_PREFIX);
resolver!(ItemId, ITEM_SUBJECT_PREFIX);
resolver!(GrantId, GRANT_SUBJECT_PREFIX);
resolver!(AttemptId, ATTEMPT_SUBJECT_PREFIX);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_scope_covers_every_stream_prefix() {
        let subjects = AgentVaultSubjects::new().unwrap();
        for prefix in [
            VAULT_SUBJECT_PREFIX,
            ITEM_SUBJECT_PREFIX,
            GRANT_SUBJECT_PREFIX,
            ATTEMPT_SUBJECT_PREFIX,
        ] {
            assert!(prefix.starts_with(subjects.scope().as_prefix()));
        }
    }
}
