//! Where each stream lives: one subject per project under
//! `project_membership.events.project.`, named by the hex of the project id.

use async_nats::jetstream;
use trogon_decider_nats::{
    StreamStoreError, StreamSubject, StreamSubjectResolver, SubjectScope, SubjectScopeError, SubjectState,
    subject_current_position,
};
use trogon_project_membership_domain::ProjectId;

use crate::constants::{EVENT_SUBJECT_ROOT, PROJECT_SUBJECT_PREFIX};

/// Lowercase hex of the UTF-8 bytes, the token form of an id in a subject or a
/// bucket key.
pub fn hex(value: &str) -> String {
    use std::fmt::Write as _;
    value
        .bytes()
        .fold(String::with_capacity(value.len() * 2), |mut out, byte| {
            let _ = write!(out, "{byte:02x}");
            out
        })
}

#[derive(Debug, Clone)]
pub struct MembershipSubjects {
    scope: SubjectScope,
}

#[derive(Debug, thiserror::Error)]
pub enum MembershipSubjectError {
    #[error("project membership subject is invalid: {0}")]
    Subject(#[from] async_nats::subject::SubjectError),
    #[error(transparent)]
    Store(#[from] StreamStoreError),
}

impl MembershipSubjects {
    pub fn new() -> Result<Self, SubjectScopeError> {
        Ok(Self {
            scope: SubjectScope::new(EVENT_SUBJECT_ROOT)?,
        })
    }

    pub fn scope(&self) -> &SubjectScope {
        &self.scope
    }
}

impl StreamSubjectResolver<ProjectId> for MembershipSubjects {
    type Error = MembershipSubjectError;

    fn subject_scope(&self) -> Option<&SubjectScope> {
        Some(&self.scope)
    }

    async fn resolve_subject_state(
        &self,
        events_stream: &jetstream::stream::Stream,
        stream_id: &ProjectId,
    ) -> Result<SubjectState, Self::Error> {
        let subject = StreamSubject::new(format!("{PROJECT_SUBJECT_PREFIX}{}", hex(stream_id.as_str())))?;
        let current_position = subject_current_position(events_stream, &subject).await?;
        Ok(SubjectState {
            subject,
            current_position,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_scope_covers_the_project_prefix() {
        let subjects = MembershipSubjects::new().unwrap();
        assert!(PROJECT_SUBJECT_PREFIX.starts_with(subjects.scope().as_prefix()));
    }

    #[test]
    fn hex_is_lowercase_utf8_bytes() {
        assert_eq!(hex("a.>"), "612e3e");
        assert_eq!(hex("é"), "c3a9");
    }
}
