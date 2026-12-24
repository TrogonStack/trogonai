//! Skill-catalog refresh composition at the application root.
//!
//! Background discovery remains in the skills runtime unit; this module keeps the generation
//! bookkeeping the pending prompt path depends on.

use thiserror::Error;
use trogonai_harness_interaction::input_submit_runtime::{PendingSkillRefresh, PendingSubmission};
use trogonai_harness_skills::RootPolicy;

/// Why a pending skill refresh could not finish.
#[derive(Debug, Error, PartialEq, Eq)]
pub enum SkillRefreshError {
    /// The catalog refresh failed before the pending prompt could queue.
    #[error("skill catalog refresh failed")]
    CatalogRefreshFailed,
}

/// Whether one refresh generation is still outstanding.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GenerationStatus {
    /// The generation is still refreshing.
    Pending,
    /// The generation is current.
    Current,
    /// The generation failed.
    Failed,
}

/// What one background refresh poll produced.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RefreshCompletion {
    /// No terminal state yet.
    None,
    /// The catalog changed and was adopted.
    Adopted,
    /// The catalog was already current.
    Unchanged,
    /// The refresh failed.
    Failed,
}

/// Application-owned skill refresh state.
pub trait SkillsRefreshApplication {
    /// Whether this host runs background skill refresh.
    fn skills_refresh_enabled(&self) -> bool;

    /// Starts or joins one catalog refresh and returns its generation.
    fn request_skills_refresh(
        &mut self,
        workspace_root: &str,
        home: Option<&str>,
        policy: RootPolicy<'_>,
    ) -> Result<u64, SkillRefreshError>;

    /// Returns the status of one refresh generation.
    fn skills_generation_status(&self, generation: u64) -> GenerationStatus;

    /// Polls one in-flight refresh and adopts the result when ready.
    fn poll_skills_refresh(
        &mut self,
        workspace_root: &str,
        policy: RootPolicy<'_>,
    ) -> Result<RefreshCompletion, SkillRefreshError>;
}

/// Skill refresh composition at the application root.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Runtime;

impl Runtime {
    /// Requests one skill-catalog refresh and returns its generation.
    pub fn request_skills_refresh<A: SkillsRefreshApplication>(
        app: &mut A,
        workspace_root: &str,
        home: Option<&str>,
        policy: RootPolicy<'_>,
    ) -> Result<u64, SkillRefreshError> {
        app.request_skills_refresh(workspace_root, home, policy)
    }

    /// Waits for the skill catalog generation observed at install time.
    pub fn collect_pending_skill_refresh<A: SkillsRefreshApplication>(
        app: &mut A,
        pending: &mut PendingSubmission,
        workspace_root: &str,
        home: Option<&str>,
        policy: RootPolicy<'_>,
    ) -> Result<PendingSkillRefresh, SkillRefreshError> {
        if !app.skills_refresh_enabled() {
            return Ok(PendingSkillRefresh::Current);
        }
        let generation = match pending.skill_refresh_generation {
            Some(generation) => generation,
            None => {
                let generation = app.request_skills_refresh(workspace_root, home, policy)?;
                pending.skill_refresh_generation = Some(generation);
                generation
            }
        };
        match app.skills_generation_status(generation) {
            GenerationStatus::Pending => Ok(PendingSkillRefresh::Pending),
            GenerationStatus::Current => Ok(PendingSkillRefresh::Current),
            GenerationStatus::Failed => Err(SkillRefreshError::CatalogRefreshFailed),
        }
    }

    /// Polls one refresh task during the interactive loop.
    pub fn poll_skills_refresh<A: SkillsRefreshApplication>(
        app: &mut A,
        workspace_root: &str,
        policy: RootPolicy<'_>,
    ) -> Result<RefreshCompletion, SkillRefreshError> {
        app.poll_skills_refresh(workspace_root, policy)
    }
}
