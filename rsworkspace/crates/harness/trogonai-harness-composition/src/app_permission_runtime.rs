//! Application composition for permission state and durable preferences.
//!
//! The interaction crate owns the synchronous authority transitions. This
//! module binds those transitions to the async settings store and to the
//! application effects that live only at the composition root.

use async_trait::async_trait;
use trogonai_harness_config::{CommitAttempt, CommitOutcome, Store, UserSettingsPatch};
use trogonai_harness_contracts::PermissionMode;
use trogonai_harness_host::{Tracer, trace_log};
use trogonai_harness_interaction::app_permission_runtime::{
    PermissionRuntimeApp, PermissionSnapshot, State, permission_settings_failure_notice,
};
use trogonai_harness_types::SemanticNotice;

/// Application effects used by [`Bindings`].
pub trait PermissionApplication {
    /// Failure returned by an application-owned effect.
    type Error;

    /// Returns runtime-owned permission state.
    fn permission_state(&self) -> &State;
    /// Returns mutable runtime-owned permission state.
    fn permission_state_mut(&mut self) -> &mut State;
    /// Returns the live permission mode.
    fn permission_mode(&self) -> PermissionMode;
    /// Replaces the live permission mode.
    fn set_permission_mode(&mut self, mode: PermissionMode);
    /// Clears all session permission grants.
    fn clear_permission_grants(&mut self);
    /// Synchronizes prompts that have not begun with current authority.
    fn sync_queued_prompt_permission_snapshot(&mut self, snapshot: PermissionSnapshot);
    /// Synchronizes queued prompts after a full permission reset.
    fn sync_queued_prompt_permission_state(&mut self, snapshot: PermissionSnapshot) -> Result<(), Self::Error>;
    /// Persists a mode accepted by the host-specific preference surface.
    fn persist_accepted_permission_mode(&mut self, mode: PermissionMode) -> Result<(), Self::Error>;
    /// Writes an interactive semantic notice.
    fn write_permission_notice(&mut self, notice: SemanticNotice) -> Result<(), Self::Error>;
    /// Requests a footer render.
    fn request_footer_render(&mut self);
}

/// Binds one application to its writable user-settings store.
pub struct Bindings<'state, App> {
    app: &'state mut App,
    settings: &'state mut Store,
    tracer: Tracer,
}

impl<'state, App> Bindings<'state, App> {
    /// Creates permission composition over application and settings state.
    pub const fn new(app: &'state mut App, settings: &'state mut Store, tracer: Tracer) -> Self {
        Self { app, settings, tracer }
    }

    /// Returns the bound application.
    pub fn application(&self) -> &App {
        self.app
    }
}

#[async_trait(?Send)]
impl<App: PermissionApplication> PermissionRuntimeApp for Bindings<'_, App> {
    type Error = App::Error;

    fn permission_state(&self) -> &State {
        self.app.permission_state()
    }

    fn permission_state_mut(&mut self) -> &mut State {
        self.app.permission_state_mut()
    }

    fn permission_mode(&self) -> PermissionMode {
        self.app.permission_mode()
    }

    fn set_permission_mode(&mut self, mode: PermissionMode) {
        self.app.set_permission_mode(mode);
    }

    fn clear_permission_grants(&mut self) {
        self.app.clear_permission_grants();
    }

    fn sync_queued_prompt_permission_snapshot(&mut self, snapshot: PermissionSnapshot) {
        self.app.sync_queued_prompt_permission_snapshot(snapshot);
    }

    fn sync_queued_prompt_permission_state(&mut self, snapshot: PermissionSnapshot) -> Result<(), Self::Error> {
        self.app.sync_queued_prompt_permission_state(snapshot)
    }

    fn persist_accepted_permission_mode(&mut self, mode: PermissionMode) -> Result<(), Self::Error> {
        self.app.persist_accepted_permission_mode(mode)
    }

    async fn persist_permission_mode_preference(&mut self, mode: PermissionMode) -> Result<(), Self::Error> {
        let attempt = self
            .settings
            .attempt_user_patch(UserSettingsPatch {
                permission_mode: Some(mode),
                ..UserSettingsPatch::default()
            })
            .await;
        match attempt {
            CommitAttempt::Answered(outcome) => {
                let outcome = commit_outcome_label(&outcome);
                trace_log!(
                    self.tracer,
                    "permission",
                    "interactive_permission_mode_persisted mode={} outcome={outcome}",
                    mode.label()
                );
            }
            CommitAttempt::Failed(failure) => {
                let error = failure.error.name();
                trace_log!(
                    self.tracer,
                    "permission",
                    "interactive_permission_mode_persist_failed mode={} err={error}",
                    mode.label()
                );
                self.app
                    .write_permission_notice(permission_settings_failure_notice("permission-mode", &failure))?;
            }
        }
        Ok(())
    }

    async fn persist_yolo_acknowledgment(&mut self) -> bool {
        let attempt = self
            .settings
            .attempt_user_patch(UserSettingsPatch {
                yolo_acknowledged: Some(true),
                ..UserSettingsPatch::default()
            })
            .await;
        match attempt {
            CommitAttempt::Answered(outcome) => {
                let outcome = commit_outcome_label(&outcome);
                trace_log!(
                    self.tracer,
                    "permission",
                    "interactive_yolo_acknowledgment_persisted outcome={outcome}"
                );
                true
            }
            CommitAttempt::Failed(failure) => {
                let error = failure.error.name();
                trace_log!(
                    self.tracer,
                    "permission",
                    "interactive_yolo_acknowledgment_persist_failed err={error}"
                );
                if self
                    .app
                    .write_permission_notice(permission_settings_failure_notice("yolo-acknowledgment", &failure))
                    .is_err()
                {
                    trace_log!(
                        self.tracer,
                        "permission",
                        "interactive_yolo_acknowledgment_failure_notice_failed"
                    );
                }
                false
            }
        }
    }

    fn request_footer_render(&mut self) {
        trace_log!(
            self.tracer,
            "permission",
            "interactive_permission_mode_selected mode={}",
            self.app.permission_mode().label()
        );
        self.app.request_footer_render();
    }
}

const fn commit_outcome_label(outcome: &CommitOutcome) -> &'static str {
    match outcome {
        CommitOutcome::Unchanged => "unchanged",
        CommitOutcome::Committed(_) => "committed",
    }
}

#[cfg(test)]
#[path = "app_permission_runtime_tests.rs"]
mod tests;
