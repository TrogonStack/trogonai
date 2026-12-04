//! Coordinates an installed background upgrade with the interactive app.
//!
//! The upgrade itself lives in [`crate::AutoUpgrade`]. This module owns the
//! boundary where the app proves that it can stop safely, records a resumable
//! session handoff, and asks the host to relaunch the installed executable.

use std::path::Path;

use trogonai_harness_host::{ExecutablePathError, RunningExecutable};
use trogonai_harness_types::{NoticeTone, SemanticNotice};

use crate::State;

mod constants;
use constants::TOPIC;

/// What happened when the person asked to use an installed upgrade.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ApplyOutcome {
    /// No installed upgrade was ready to apply.
    NotReady,
    /// A ready update needs an explicit second apply action to relaunch.
    ConfirmationRequested,
    /// The app could not safely hand control to the installed upgrade.
    Unavailable,
    /// The app accepted a relaunch request and should now exit.
    RelaunchRequested,
}

/// Interactive state that can make an immediate relaunch unsafe.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct UpgradeReadiness {
    /// A model response is streaming.
    pub response_active: bool,
    /// Prompts are waiting for the current response.
    pub queued_prompt_count: usize,
    /// A question prompt is open.
    pub question_open: bool,
    /// An approval prompt is open.
    pub approval_open: bool,
    /// API key entry is active.
    pub api_key_entry_active: bool,
    /// The subagent view is open.
    pub subagent_view_active: bool,
    /// The session picker is open.
    pub session_picker_active: bool,
    /// The full transcript view is open.
    pub transcript_view_active: bool,
    /// A bracketed paste is in progress.
    pub paste_active: bool,
    /// The prompt composer contains text.
    pub prompt_present: bool,
    /// Images are waiting to be submitted.
    pub pending_image_count: usize,
    /// A terminal key sequence has not finished.
    pub terminal_action_pending: bool,
}

impl UpgradeReadiness {
    fn unavailable_notice(self) -> Option<&'static str> {
        if self.response_active {
            return Some("upgrade is unavailable until the response finishes");
        }
        if self.queued_prompt_count > 0 {
            return Some("upgrade is unavailable while prompts are queued");
        }
        if self.question_open {
            return Some("upgrade is unavailable while a question is open");
        }
        if self.approval_open {
            return Some("upgrade is unavailable while an approval is open");
        }
        if self.api_key_entry_active {
            return Some("upgrade is unavailable during API key entry");
        }
        if self.subagent_view_active {
            return Some("close the subagent view before upgrading");
        }
        if self.session_picker_active {
            return Some("close the session picker before upgrading");
        }
        if self.transcript_view_active {
            return Some("close the transcript view before upgrading");
        }
        if self.paste_active {
            return Some("finish the paste before upgrading");
        }
        if self.prompt_present {
            return Some("submit or clear the current prompt before upgrading");
        }
        if self.pending_image_count > 0 {
            return Some("submit or clear pending images before upgrading");
        }
        if self.terminal_action_pending {
            return Some("finish the key sequence before upgrading");
        }
        None
    }
}

/// A failed app operation with the stable name shown in recovery notices.
pub trait UpgradeActionError {
    /// Stable name included in recovery notices.
    fn error_name(&self) -> &'static str;
}

/// The app capabilities needed to apply a ready background upgrade.
pub trait AppUpgradeRuntime {
    /// An app operation that can fail.
    type Error: UpgradeActionError;

    /// Whether background upgrades are enabled for this app.
    fn auto_upgrade_enabled(&self) -> bool;

    /// How far the background upgrade has progressed.
    fn upgrade_state(&self) -> State;

    /// Whether the upgrade changed since the footer last observed it.
    fn take_upgrade_render_dirty(&self) -> bool;

    /// Captures the app state that can prevent a safe relaunch.
    fn upgrade_readiness(&self) -> UpgradeReadiness;

    /// Validates and settles the persisted session at a resumable boundary.
    ///
    /// # Errors
    ///
    /// Returns the persistence fault that prevents a safe resume.
    fn prepare_resume_handoff(&mut self) -> Result<(), Self::Error>;

    /// Records the executable that should be launched after teardown.
    ///
    /// # Errors
    ///
    /// Returns the fault that prevents recording the relaunch.
    fn request_upgrade_relaunch(&mut self, executable_path: &Path) -> Result<(), Self::Error>;

    /// Marks the eventual session handoff as an upgrade handoff.
    fn request_upgrade_resume_handoff(&mut self);

    /// Writes a semantic notice and persists it with the conversation.
    ///
    /// # Errors
    ///
    /// Returns the app fault that prevented the notice from being written.
    fn write_upgrade_notice(&mut self, notice: SemanticNotice) -> Result<(), Self::Error>;

    /// Requests a footer redraw.
    fn request_footer_render(&mut self);

    /// Requests clean app shutdown after the handoff has been prepared.
    fn request_exit(&mut self);
}

/// Consumes a pending upgrade-state redraw and invalidates the footer.
pub fn collect_upgrade_facts(app: &mut impl AppUpgradeRuntime) {
    if app.auto_upgrade_enabled() && app.take_upgrade_render_dirty() {
        app.request_footer_render();
    }
}

/// Applies an installed upgrade using the executable reported by `executable`.
///
/// # Errors
///
/// Returns only an error writing a notice. Resume validation, executable lookup,
/// and relaunch preparation faults are reported to the conversation and produce
/// [`ApplyOutcome::Unavailable`].
pub fn apply_ready_upgrade<A: AppUpgradeRuntime>(
    app: &mut A,
    executable: &dyn RunningExecutable,
) -> Result<ApplyOutcome, A::Error> {
    if let Some(body) = app.upgrade_readiness().unavailable_notice() {
        write_notice(app, NoticeTone::Neutral, body)?;
        return Ok(ApplyOutcome::Unavailable);
    }

    if !app.auto_upgrade_enabled() {
        write_notice(app, NoticeTone::Neutral, "auto-upgrade is disabled")?;
        return Ok(ApplyOutcome::NotReady);
    }

    if app.upgrade_state() != State::Ready {
        write_notice(app, NoticeTone::Neutral, "no installed upgrade is ready")?;
        return Ok(ApplyOutcome::NotReady);
    }

    if let Err(error) = app.prepare_resume_handoff() {
        let error_name = error.error_name();
        let body = format!(
            "upgrade paused because this conversation is not safely resumable: {error_name}; run `trogonai-agent doctor` for recovery guidance"
        );
        write_notice(app, NoticeTone::Error, body)?;
        return Ok(ApplyOutcome::Unavailable);
    }

    let executable_path = match executable.path() {
        Ok(path) => path,
        Err(error) => {
            let error_name = executable_path_error_name(error);
            let body = format!(
                "upgrade installed, but the executable path could not be resolved: {error_name}; restart trogonai manually"
            );
            write_notice(app, NoticeTone::Error, body)?;
            return Ok(ApplyOutcome::Unavailable);
        }
    };

    if let Err(error) = app.request_upgrade_relaunch(&executable_path) {
        let error_name = error.error_name();
        let body =
            format!("upgrade installed, but relaunch could not be prepared: {error_name}; restart trogonai manually");
        write_notice(app, NoticeTone::Error, body)?;
        return Ok(ApplyOutcome::Unavailable);
    }

    app.request_upgrade_resume_handoff();
    app.request_exit();
    Ok(ApplyOutcome::RelaunchRequested)
}

const fn executable_path_error_name(error: ExecutablePathError) -> &'static str {
    match error {
        ExecutablePathError::NotFound => "SelfExeNotFound",
        ExecutablePathError::TooLong => "PathTooLong",
    }
}

fn write_notice<A: AppUpgradeRuntime>(app: &mut A, tone: NoticeTone, body: impl Into<String>) -> Result<(), A::Error> {
    app.write_upgrade_notice(SemanticNotice::new(TOPIC, tone, body))?;
    app.request_footer_render();
    Ok(())
}

#[cfg(test)]
mod tests;
