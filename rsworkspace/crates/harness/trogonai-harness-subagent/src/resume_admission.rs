//! Taking a session up again for a prompt somebody typed.
//!
//! The check is asked twice for the same resume. Once before the session is
//! opened, so that a refusal costs nothing and leaves the session where it was,
//! and once on what was actually opened, because a resume aimed at the last
//! session does not know which session that is until it has one. Nothing
//! between the two is trusted: the second ask is what the answer rests on, and
//! the first only spares a session that was never going to be resumed.

use trogonai_harness_session::latest_publish::HeldCommitWait;
use trogonai_harness_session::loaded_writable::LoadedWritableSession;
use trogonai_harness_session::log::SessionOpenError;
use trogonai_harness_session::resume::{LegacyImageRepair, WritableResumeError};
use trogonai_harness_session::store::SessionStore;
use trogonai_harness_session::store_types::{ResumeOptions, ResumeTarget};
use trogonai_harness_session::subagent_control::SubagentControlError;
use trogonai_harness_session::writable::{ExternalPromptOrigin, ResumeViewAdmission, SessionHost};
use trogonai_harness_types::history::HistoryTurn;
use trogonai_harness_types::id::SessionId;

use crate::control_store::{self, LoadError};
use crate::lifecycle::Mode;
use crate::text::RootUserEvidence;

/// Why a session could not be taken up for a prompt somebody typed.
#[derive(Debug, thiserror::Error)]
pub enum ExternalPromptError {
    /// The session is a child that answers one prompt and is then done.
    #[error("a one-off child cannot be resumed for a prompt somebody typed")]
    OneOffSessionNotResumable,
    /// What the session's manager writes beside it could not be reached.
    #[error(transparent)]
    Control(#[from] SubagentControlError),
    /// The record beside the session would not be read back.
    #[error(transparent)]
    Record(#[from] LoadError),
    /// The session itself would not be opened for writing.
    #[error(transparent)]
    Resume(#[from] WritableResumeError),
}

/// Which of the two asks about the same session this is.
///
/// The two are not the same question: before the resume, a session that cannot be reached at
/// all is the writable resume's to answer for, and after it, everything that comes back has
/// already been opened once and a refusal is the answer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Ask {
    /// Asked of a name, before anything has been opened.
    BeforeWritableResume,
    /// Asked of the session that was opened.
    OfTheOpenedSession,
}

/// Takes a session up for writing for a prompt somebody typed.
///
/// # Errors
///
/// [`ExternalPromptError::OneOffSessionNotResumable`] when the session is a
/// canonical one-off child, and otherwise see [`ExternalPromptError`].
pub async fn resume_for_external_prompt(
    sessions: &SessionStore,
    target: &ResumeTarget,
    resume: &ResumeOptions,
    images: &dyn LegacyImageRepair,
    wait: &HeldCommitWait,
    host: &SessionHost<'_>,
) -> Result<LoadedWritableSession, ExternalPromptError> {
    if let ResumeTarget::Id(session_id) = target {
        ensure_external_prompt_allowed(sessions, session_id, Ask::BeforeWritableResume).await?;
    }
    let mut session = sessions
        .resume_target_for_write(target, resume, images, wait, host)
        .await?;
    let opened = session.active_id().clone();
    ensure_external_prompt_allowed(sessions, &opened, Ask::OfTheOpenedSession).await?;
    install_external_prompt_authority(sessions, &mut session).await?;
    Ok(session)
}

/// Holds whichever session a prompt somebody typed is aimed at.
///
/// `Ok(None)` when the prompt is for the last session and this project has
/// never had one.
///
/// # Errors
///
/// See [`ExternalPromptError`].
pub async fn admit_resume_view_for_external_prompt(
    sessions: &SessionStore,
    target: &ResumeTarget,
    host: &SessionHost<'_>,
) -> Result<Option<ResumeViewAdmission>, ExternalPromptError> {
    let Some(admission) = sessions.admit_resume_view(target, host).await? else {
        return Ok(None);
    };
    ensure_external_prompt_allowed(sessions, admission.session_id(), Ask::BeforeWritableResume).await?;
    Ok(Some(admission))
}

/// Takes up, for a prompt somebody typed, a session this run already holds.
///
/// # Errors
///
/// See [`ExternalPromptError`].
pub async fn resume_admitted_for_external_prompt(
    sessions: &SessionStore,
    admission: ResumeViewAdmission,
    expected: &SessionId,
    resume: &ResumeOptions,
    images: &dyn LegacyImageRepair,
    wait: &HeldCommitWait,
    host: &SessionHost<'_>,
) -> Result<LoadedWritableSession, ExternalPromptError> {
    ensure_external_prompt_allowed(sessions, expected, Ask::BeforeWritableResume).await?;
    let mut session = sessions
        .resume_admitted_for_write(admission, expected, resume, images, wait, host)
        .await?;
    let opened = session.active_id().clone();
    ensure_external_prompt_allowed(sessions, &opened, Ask::OfTheOpenedSession).await?;
    install_external_prompt_authority(sessions, &mut session).await?;
    Ok(session)
}

/// Keeps a committed prompt as part of what the person at the top of the tree said.
///
/// Missing historical evidence cannot be repaired by a newer prompt: a resumed
/// child whose evidence was never complete stays incomplete until a canonical
/// queue record supplies the whole root-user lane on a later resume.
pub fn retain_external_root_user_turn(session: &mut LoadedWritableSession, turn: &HistoryTurn) {
    let external = session.external_prompt();
    if external.origin != ExternalPromptOrigin::PersistentChild || !external.evidence_complete {
        return;
    }
    let Some(user) = turn.user() else {
        return;
    };
    let mut retained = external.root_user_messages.clone();
    retained.push(user.text.clone());
    let Some(evidence) = RootUserEvidence::new(retained) else {
        clear_external_root_user_evidence(session);
        return;
    };
    session.external_prompt_mut().root_user_messages = evidence.messages().to_vec();
}

/// Lets go of what was retained, because it is no longer all of what was said.
fn clear_external_root_user_evidence(session: &mut LoadedWritableSession) {
    let external = session.external_prompt_mut();
    external.root_user_messages.clear();
    external.evidence_complete = false;
}

/// Says what a resumed session's prompt is answering for, from its own record.
async fn install_external_prompt_authority(
    sessions: &SessionStore,
    session: &mut LoadedWritableSession,
) -> Result<(), ExternalPromptError> {
    let child_id = session.active_id().clone();
    let mut capability = sessions.open_subagent_control_read_only(&child_id).await?;
    let mut controls = control_store::Store::new(&mut capability, child_id);
    let Some(record) = controls.load_optional().await? else {
        return Ok(());
    };
    if record.mode == Mode::OneOff {
        return Err(ExternalPromptError::OneOffSessionNotResumable);
    }
    let external = session.external_prompt_mut();
    external.origin = ExternalPromptOrigin::PersistentChild;
    let Some(evidence) = record
        .queue
        .last()
        .and_then(|latest| latest.root_user_evidence.as_ref())
    else {
        return Ok(());
    };
    external.root_user_messages = evidence.messages().to_vec();
    external.evidence_complete = true;
    Ok(())
}

/// Refuses a session that answers one prompt and is then done.
async fn ensure_external_prompt_allowed(
    sessions: &SessionStore,
    session_id: &SessionId,
    ask: Ask,
) -> Result<(), ExternalPromptError> {
    let mut capability = match sessions.open_subagent_control_read_only(session_id).await {
        Ok(capability) => capability,
        Err(error) => {
            if ask == Ask::BeforeWritableResume && writable_resume_answers_for(&error) {
                return Ok(());
            }
            return Err(error.into());
        }
    };
    let mut controls = control_store::Store::new(&mut capability, session_id.clone());
    if let Some(record) = controls.load_optional().await?
        && record.mode == Mode::OneOff
    {
        return Err(ExternalPromptError::OneOffSessionNotResumable);
    }
    Ok(())
}

/// Whether the writable resume is the one that answers for this refusal.
///
/// A session nothing is stored for, and a session whose directory will not read as one yet, are
/// both the writable resume's to report: it owns authority repair and the detailed storage
/// errors, and anything it does hand back is asked about again before it reaches a caller.
///
/// Those two are the ones kept here.
const fn writable_resume_answers_for(error: &SubagentControlError) -> bool {
    match error {
        SubagentControlError::Open(SessionOpenError::PathUnsafe) | SubagentControlError::ChildStore(_) => false,
        SubagentControlError::Open(_) | SubagentControlError::Candidate(_) | SubagentControlError::StoreUnavailable => {
            true
        }
    }
}

#[cfg(test)]
mod tests;
