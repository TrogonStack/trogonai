//! Removing a session that was used, and the subagents it owns.

use crate::constants::CHILDREN_FILE;
use crate::constants::COMMITTED_DELETE_TRACE_SCOPE as TRACE_SCOPE;
use crate::constants::MAX_CHILDREN;
use crate::constants::MAX_CHILDREN_BYTES;
use crate::constants::MAX_OWNER_BYTES;
use crate::constants::OWNER_FILE;
use serde_json::Value;
use trogonai_harness_host::private_state::LeafName;
use trogonai_harness_host::trace::Tracer;
use trogonai_harness_host::trace_log;
use trogonai_harness_types::SessionId;

use crate::child_store::{ChildStoreError, ManagedChildKind, ManagedName, SessionChildCapability};
use crate::latest_publish::HeldCommitWait;
use crate::loaded_writable::LoadedWritableSession;
use crate::log::SessionOpenError;
use crate::log_markers::OpenMode;
use crate::pristine::PristineDiscardDisposition;
use crate::resume::{LegacyImageRepair, WritableResumeError};
use crate::store::SessionStore;
use crate::store_types::ResumeOptions;
use crate::subagent_control::SubagentControlError;
use crate::writable::SessionHost;

/// Why owned subagent children could not be walked.
#[derive(Debug, thiserror::Error)]
enum SubagentChildrenError {
    #[error(transparent)]
    ChildStore(#[from] ChildStoreError),
    #[error(transparent)]
    Control(#[from] SubagentControlError),
    #[error("what names the subagent children is not what trogonai writes")]
    InvalidSubagentState,
}

impl SessionStore {
    /// Removes a session that has already been used, and the subagents it owns.
    ///
    /// Takes the session by value. Policy checks such as whether a terminal
    /// one-off may be removed stay with the caller that owns them.
    pub async fn delete_committed_session(
        &self,
        session: LoadedWritableSession,
        images: &dyn LegacyImageRepair,
        wait: &HeldCommitWait,
        host: &SessionHost<'_>,
        tracer: &Tracer,
    ) -> PristineDiscardDisposition {
        self.delete_writer_owned_session(session, "committed_session_delete", true, images, wait, host, tracer)
            .await
    }

    #[allow(clippy::too_many_arguments)]
    async fn delete_writer_owned_session(
        &self,
        session: LoadedWritableSession,
        event_name: &'static str,
        cascade_children: bool,
        images: &dyn LegacyImageRepair,
        wait: &HeldCommitWait,
        host: &SessionHost<'_>,
        tracer: &Tracer,
    ) -> PristineDiscardDisposition {
        let session_id = session.active_id().clone();
        if !writer_owned_guards_pass(self, &session) {
            trace_log!(
                tracer,
                TRACE_SCOPE,
                "event={event_name} disposition=retained reason=guard_failed"
            );
            return PristineDiscardDisposition::Retained;
        }

        if cascade_children
            && !self
                .delete_owned_subagent_children(&session_id, event_name, images, wait, host, tracer)
                .await
        {
            return PristineDiscardDisposition::Indeterminate;
        }

        purge_writer_owned_session(self, &session_id, event_name, tracer).await
    }

    async fn delete_owned_subagent_children(
        &self,
        parent_id: &SessionId,
        event_name: &'static str,
        images: &dyn LegacyImageRepair,
        wait: &HeldCommitWait,
        host: &SessionHost<'_>,
        tracer: &Tracer,
    ) -> bool {
        let children = match self.load_owned_subagent_child_ids(parent_id).await {
            Ok(children) => children,
            Err(error) => {
                let error = match error {
                    SubagentChildrenError::ChildStore(error) => error.name(),
                    SubagentChildrenError::Control(error) => control_error_name(error),
                    SubagentChildrenError::InvalidSubagentState => "InvalidSubagentState",
                };
                trace_log!(
                    tracer,
                    TRACE_SCOPE,
                    "event={event_name} disposition=indeterminate stage=child_index err={error}"
                );
                return false;
            }
        };

        for child_id in children {
            if !self
                .child_owner_matches(&child_id, parent_id)
                .await
                .unwrap_or_else(|error| {
                    let error = match error {
                        SubagentChildrenError::ChildStore(error) => error.name(),
                        SubagentChildrenError::Control(error) => control_error_name(error),
                        SubagentChildrenError::InvalidSubagentState => "InvalidSubagentState",
                    };
                    trace_log!(
                        tracer,
                        TRACE_SCOPE,
                        "event={event_name} disposition=indeterminate stage=child_owner child_id={} err={error}",
                        child_id.as_str()
                    );
                    false
                })
            {
                trace_log!(
                    tracer,
                    TRACE_SCOPE,
                    "event={event_name} disposition=indeterminate stage=child_owner child_id={} err=OwnerMismatch",
                    child_id.as_str()
                );
                return false;
            }

            let child = match self
                .resume_for_write(&child_id, &ResumeOptions::default(), images, wait, host)
                .await
            {
                Ok(child) => child,
                Err(WritableResumeError::Open(SessionOpenError::NotFound)) => {
                    continue;
                }
                Err(error) => {
                    trace_log!(
                        tracer,
                        TRACE_SCOPE,
                        "event={event_name} disposition=indeterminate stage=child_resume child_id={} err={}",
                        child_id.as_str(),
                        error.name()
                    );
                    return false;
                }
            };

            if !writer_owned_guards_pass(self, &child) {
                trace_log!(
                    tracer,
                    TRACE_SCOPE,
                    "event={event_name} disposition=retained reason=guard_failed"
                );
                return false;
            }
            if purge_writer_owned_session(self, child.active_id(), event_name, tracer).await
                != PristineDiscardDisposition::Discarded
            {
                return false;
            }
        }
        true
    }

    async fn load_owned_subagent_child_ids(
        &self,
        parent_id: &SessionId,
    ) -> Result<Vec<SessionId>, SubagentChildrenError> {
        let mut capability = self
            .open_subagent_control_read_only(parent_id)
            .await
            .map_err(SubagentChildrenError::Control)?;
        read_owned_child_ids(&mut capability, parent_id).await
    }

    async fn child_owner_matches(
        &self,
        child_id: &SessionId,
        parent_id: &SessionId,
    ) -> Result<bool, SubagentChildrenError> {
        let mut capability = match self.open_subagent_control_read_only(child_id).await {
            Ok(capability) => capability,
            Err(SubagentControlError::Open(SessionOpenError::NotFound)) => return Ok(true),
            Err(error) => return Err(SubagentChildrenError::Control(error)),
        };
        read_child_owner(&mut capability, parent_id).await
    }
}

fn writer_owned_guards_pass(store: &SessionStore, session: &LoadedWritableSession) -> bool {
    matches!(store.root().mode(), OpenMode::Writable)
        && store.workspace_root() == &session.state().workspace_root
        && session.stands_in(store.root().display_root())
}

async fn purge_writer_owned_session(
    store: &SessionStore,
    session_id: &SessionId,
    event_name: &'static str,
    tracer: &Tracer,
) -> PristineDiscardDisposition {
    let Some(sessions) = store.root().sessions() else {
        trace_log!(
            tracer,
            TRACE_SCOPE,
            "event={event_name} disposition=indeterminate stage=sessions_root"
        );
        return PristineDiscardDisposition::Indeterminate;
    };
    let Ok(name) = LeafName::new(session_id.as_str()) else {
        trace_log!(
            tracer,
            TRACE_SCOPE,
            "event={event_name} disposition=retained reason=guard_failed"
        );
        return PristineDiscardDisposition::Retained;
    };
    if let Err(failure) = sessions.handle().remove_child_tree(&name).await {
        let failure = failure.name();
        trace_log!(
            tracer,
            TRACE_SCOPE,
            "event={event_name} disposition=indeterminate stage=delete err={failure}"
        );
        return PristineDiscardDisposition::Indeterminate;
    }
    if let Err(error) = sessions.sync().await {
        let error = error.name();
        trace_log!(
            tracer,
            TRACE_SCOPE,
            "event={event_name} disposition=indeterminate stage=sync err={error}"
        );
        return PristineDiscardDisposition::Indeterminate;
    }
    trace_log!(tracer, TRACE_SCOPE, "event={event_name} disposition=discarded");
    PristineDiscardDisposition::Discarded
}

fn control_error_name(error: SubagentControlError) -> &'static str {
    match error {
        SubagentControlError::Open(error) => error.name(),
        SubagentControlError::Candidate(_) => "SessionCandidateUnreadable",
        SubagentControlError::ChildStore(error) => error.name(),
        SubagentControlError::StoreUnavailable => "SessionStoreReadOnly",
    }
}

async fn read_owned_child_ids(
    capability: &mut SessionChildCapability,
    parent_id: &SessionId,
) -> Result<Vec<SessionId>, SubagentChildrenError> {
    let name = ManagedName::new(CHILDREN_FILE).map_err(|_| SubagentChildrenError::InvalidSubagentState)?;
    let file = match capability
        .open_file_read_only(ManagedChildKind::SubagentControl, &name)
        .await
    {
        Ok(file) => file,
        Err(ChildStoreError::NotFound) => return Ok(Vec::new()),
        Err(error) => return Err(SubagentChildrenError::ChildStore(error)),
    };
    let bytes = file
        .read_to_end(MAX_CHILDREN_BYTES)
        .await
        .map_err(SubagentChildrenError::ChildStore)?;
    parse_owned_child_ids(&bytes, parent_id)
}

fn parse_owned_child_ids(bytes: &[u8], parent_id: &SessionId) -> Result<Vec<SessionId>, SubagentChildrenError> {
    let value: Value = serde_json::from_slice(bytes).map_err(|_| SubagentChildrenError::InvalidSubagentState)?;
    let Some(object) = value.as_object() else {
        return Err(SubagentChildrenError::InvalidSubagentState);
    };
    let Some(stored_parent) = object.get("parent_id").and_then(Value::as_str) else {
        return Err(SubagentChildrenError::InvalidSubagentState);
    };
    let Some(children) = object.get("children").and_then(Value::as_array) else {
        return Err(SubagentChildrenError::InvalidSubagentState);
    };
    if stored_parent != parent_id.as_str() || children.len() > MAX_CHILDREN {
        return Err(SubagentChildrenError::InvalidSubagentState);
    }
    children
        .iter()
        .map(|item| {
            let Some(object) = item.as_object() else {
                return Err(SubagentChildrenError::InvalidSubagentState);
            };
            let Some(id) = object.get("id").and_then(Value::as_str) else {
                return Err(SubagentChildrenError::InvalidSubagentState);
            };
            SessionId::new(id).map_err(|_| SubagentChildrenError::InvalidSubagentState)
        })
        .collect()
}

async fn read_child_owner(
    capability: &mut SessionChildCapability,
    parent_id: &SessionId,
) -> Result<bool, SubagentChildrenError> {
    let name = ManagedName::new(OWNER_FILE).map_err(|_| SubagentChildrenError::InvalidSubagentState)?;
    let file = capability
        .open_file_read_only(ManagedChildKind::SubagentControl, &name)
        .await
        .map_err(SubagentChildrenError::ChildStore)?;
    let bytes = file
        .read_to_end(MAX_OWNER_BYTES)
        .await
        .map_err(SubagentChildrenError::ChildStore)?;
    let value: Value = serde_json::from_slice(&bytes).map_err(|_| SubagentChildrenError::InvalidSubagentState)?;
    let Some(object) = value.as_object() else {
        return Ok(false);
    };
    Ok(object
        .get("parent_id")
        .and_then(Value::as_str)
        .is_some_and(|stored| stored == parent_id.as_str()))
}

#[cfg(test)]
#[path = "committed_delete_tests.rs"]
mod tests;
