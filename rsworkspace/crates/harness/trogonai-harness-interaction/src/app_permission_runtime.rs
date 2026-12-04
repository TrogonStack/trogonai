//! Application permission-mode and warning coordination.
//!
//! The concrete application owns its permission engine, prompt queue, settings
//! store, and renderer. [`PermissionRuntimeApp`] is the lower-crate behavior
//! contract that lets this runtime preserve their update order without making
//! `trogonai-harness-interaction` depend on the composition root.

use std::marker::PhantomData;

use async_trait::async_trait;
use trogonai_harness_commands::settings_notice::{RuntimeChange, user_settings_failure_notice};
use trogonai_harness_config::CommitFailure;
use trogonai_harness_contracts::PermissionMode;
use trogonai_harness_host::Clock;
use trogonai_harness_types::SemanticNotice;

use crate::constants::YOLO_WARNING_VISIBLE_MS;

/// Returns host-provided monotonic elapsed time in milliseconds.
///
/// Supplying the clock keeps core logic deterministic and avoids direct
/// platform time access.
#[must_use]
pub fn monotonic_millis(clock: &impl Clock) -> i64 {
    i64::try_from(clock.elapsed().as_millis()).expect("host elapsed time fits in i64 milliseconds")
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct YoloWarning {
    active: bool,
    remaining_visible_ms: i64,
    visible_since_ms: Option<i64>,
}

impl Default for YoloWarning {
    fn default() -> Self {
        Self {
            active: false,
            remaining_visible_ms: YOLO_WARNING_VISIBLE_MS,
            visible_since_ms: None,
        }
    }
}

impl YoloWarning {
    fn arm(&mut self) {
        *self = Self {
            active: true,
            ..Self::default()
        };
    }

    fn clear(&mut self) {
        *self = Self::default();
    }

    fn frame_committed(&mut self, now_ms: i64, included: bool) {
        if !self.active {
            return;
        }
        if included {
            self.visible_since_ms.get_or_insert(now_ms);
            return;
        }
        self.pause(now_ms);
    }

    fn tick(&mut self, now_ms: i64) -> bool {
        if !self.active {
            return false;
        }
        let Some(started) = self.visible_since_ms else {
            return false;
        };
        let elapsed = now_ms.saturating_sub(started).max(0);
        if elapsed < self.remaining_visible_ms {
            return false;
        }
        self.active = false;
        self.remaining_visible_ms = 0;
        self.visible_since_ms = None;
        true
    }

    fn pause(&mut self, now_ms: i64) {
        let Some(started) = self.visible_since_ms else {
            return;
        };
        let elapsed = now_ms.saturating_sub(started).max(0);
        self.remaining_visible_ms = self.remaining_visible_ms.saturating_sub(elapsed).max(0);
        self.visible_since_ms = None;
        if self.remaining_visible_ms == 0 {
            self.active = false;
        }
    }
}

/// Permission state owned by the application interaction runtime.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct State {
    /// Whether the unrestricted-mode warning was persisted as acknowledged.
    pub yolo_acknowledged: bool,
    /// Whether this process already attempted to persist acknowledgment.
    pub yolo_acknowledgment_attempted: bool,
    yolo_warning: YoloWarning,
}

/// Permission authority captured for a queued prompt.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PermissionSnapshot {
    /// Permission mode captured when the prompt is admitted.
    pub mode: PermissionMode,
}

/// Application behavior required by [`Runtime`].
#[async_trait(?Send)]
pub trait PermissionRuntimeApp {
    /// Failure returned while synchronizing or persisting permission state.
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
    /// Synchronizes prompts that have not begun with a lightweight snapshot.
    fn sync_queued_prompt_permission_snapshot(&mut self, snapshot: PermissionSnapshot);
    /// Synchronizes queued prompts after a full permission-state reset.
    fn sync_queued_prompt_permission_state(&mut self, snapshot: PermissionSnapshot) -> Result<(), Self::Error>;
    /// Persists a mode accepted by a host-specific preference surface.
    fn persist_accepted_permission_mode(&mut self, mode: PermissionMode) -> Result<(), Self::Error> {
        debug_assert!(PermissionMode::ALL.contains(&mode));
        Ok(())
    }
    /// Persists the user-facing permission-mode preference.
    async fn persist_permission_mode_preference(&mut self, mode: PermissionMode) -> Result<(), Self::Error>;
    /// Attempts to persist acknowledgment of the unrestricted-mode warning.
    async fn persist_yolo_acknowledgment(&mut self) -> bool;
    /// Requests a footer render.
    fn request_footer_render(&mut self);
}

/// Permission runtime operations for one application implementation.
pub struct Runtime<App>(PhantomData<fn() -> App>);

impl<App: PermissionRuntimeApp> Runtime<App> {
    /// Applies a session-scoped mode and synchronizes queued prompts.
    pub fn set_mode(app: &mut App, mode: PermissionMode) {
        app.set_permission_mode(mode);
        Self::update_yolo_warning_for_mode(app);
        let snapshot = Self::live_permission_snapshot(app);
        app.sync_queued_prompt_permission_snapshot(snapshot);
    }

    /// Returns whether the unrestricted-mode warning remains active.
    #[must_use]
    pub fn yolo_warning_active(app: &App) -> bool {
        app.permission_state().yolo_warning.active
    }

    /// Advances warning visibility and requests a footer when it expires.
    pub fn tick(app: &mut App, now_ms: i64) {
        if app.permission_state_mut().yolo_warning.tick(now_ms) {
            app.request_footer_render();
        }
    }

    /// Records whether a committed frame included the warning.
    pub async fn note_frame_committed(app: &mut App, now_ms: i64, warning_included: bool) {
        let was_active = app.permission_state().yolo_warning.active;
        app.permission_state_mut()
            .yolo_warning
            .frame_committed(now_ms, warning_included);
        if !was_active || !warning_included {
            return;
        }
        let state = app.permission_state();
        if state.yolo_acknowledged || state.yolo_acknowledgment_attempted {
            return;
        }
        app.permission_state_mut().yolo_acknowledgment_attempted = true;
        if app.persist_yolo_acknowledgment().await {
            app.permission_state_mut().yolo_acknowledged = true;
        }
    }

    /// Returns the live permission mode captured for a queued prompt.
    #[must_use]
    pub fn live_permission_snapshot(app: &App) -> PermissionSnapshot {
        PermissionSnapshot {
            mode: app.permission_mode(),
        }
    }

    /// Selects and persists a permission mode.
    pub async fn select_mode(app: &mut App, mode: PermissionMode) -> Result<(), App::Error> {
        Self::set_mode(app, mode);
        app.persist_accepted_permission_mode(mode)?;
        Self::finalize_mode_preference(app).await
    }

    /// Cycles ask to auto to yolo to ask, persisting the selection.
    pub async fn toggle_mode(app: &mut App) -> Result<(), App::Error> {
        let next = match app.permission_mode() {
            PermissionMode::Ask => PermissionMode::Auto,
            PermissionMode::Auto => PermissionMode::Yolo,
            PermissionMode::Yolo => PermissionMode::Ask,
        };
        Self::select_mode(app, next).await
    }

    /// Resets mode and grants before synchronizing and persisting permission state.
    pub async fn reset(app: &mut App) -> Result<(), App::Error> {
        app.set_permission_mode(PermissionMode::Ask);
        Self::update_yolo_warning_for_mode(app);
        app.clear_permission_grants();
        let snapshot = Self::live_permission_snapshot(app);
        app.sync_queued_prompt_permission_state(snapshot)?;
        Self::finalize_mode_preference(app).await
    }

    fn update_yolo_warning_for_mode(app: &mut App) {
        let should_arm = app.permission_mode() == PermissionMode::Yolo && !app.permission_state().yolo_acknowledged;
        if should_arm {
            app.permission_state_mut().yolo_warning.arm();
        } else {
            app.permission_state_mut().yolo_warning.clear();
        }
    }

    async fn finalize_mode_preference(app: &mut App) -> Result<(), App::Error> {
        let mode = app.permission_mode();
        app.persist_permission_mode_preference(mode).await?;
        app.request_footer_render();
        Ok(())
    }
}

/// Builds the notice emitted when a runtime-first permission preference fails
/// to reach user settings.
#[must_use]
pub fn permission_settings_failure_notice(label: &str, failure: &CommitFailure) -> SemanticNotice {
    user_settings_failure_notice(label, failure, RuntimeChange::Applied)
}

#[cfg(test)]
mod tests;
