use board_domain::slack_inbound::SLACK_INBOUND_STREAM_PREFIX;
use trogon_decider_nats::{
    StreamStoreError, StreamSubject, StreamSubjectResolver, SubjectScope, SubjectScopeError, SubjectState,
    subject_current_position,
};

/// Maps one Board thread's inbound queue stream id onto its own subject, so
/// every append touches exactly one subject.
#[derive(Clone)]
pub(super) struct InboundResolver {
    board: String,
    scope: SubjectScope,
}

impl InboundResolver {
    pub(super) fn new(board: &str) -> Result<Self, SubjectScopeError> {
        Ok(Self {
            board: board.to_owned(),
            scope: SubjectScope::new(format!("trogonai.board.v1.events.{board}.slack_inbound"))?,
        })
    }
}

#[derive(Debug, thiserror::Error)]
pub(super) enum InboundResolveError {
    #[error("invalid Slack inbound stream id")]
    InvalidId,
    #[error(transparent)]
    Subject(#[from] async_nats::SubjectError),
    #[error(transparent)]
    Store(#[from] StreamStoreError),
}

impl StreamSubjectResolver<str> for InboundResolver {
    type Error = InboundResolveError;

    fn subject_scope(&self) -> Option<&SubjectScope> {
        Some(&self.scope)
    }

    async fn resolve_subject_state(
        &self,
        stream: &async_nats::jetstream::stream::Stream,
        id: &str,
    ) -> Result<SubjectState, Self::Error> {
        let thread = id
            .strip_prefix(SLACK_INBOUND_STREAM_PREFIX)
            .and_then(|rest| rest.strip_prefix('.'))
            .and_then(|rest| rest.strip_prefix(self.board.as_str()))
            .and_then(|rest| rest.strip_prefix('.'))
            .filter(|thread| crate::valid_id(thread, "thr-"))
            .ok_or(InboundResolveError::InvalidId)?;
        let subject = StreamSubject::new(format!(
            "trogonai.board.v1.events.{}.slack_inbound.{thread}",
            self.board
        ))?;
        let current_position = subject_current_position(stream, &subject).await?;
        Ok(SubjectState {
            subject,
            current_position,
        })
    }
}
