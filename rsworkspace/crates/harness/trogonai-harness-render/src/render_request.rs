//! Transactional scheduling state for terminal frame rendering.

use thiserror::Error;

use crate::paint_plan::{FrameInvalidationRange, FrameInvalidationReason, FrameInvalidationSet};

/// Why a terminal frame has been requested.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[repr(u8)]
pub enum Reason {
    /// The initial terminal frame.
    FirstFrame,
    /// Transcript content changed.
    Transcript,
    /// Footer content changed.
    Footer,
    /// Modal content changed.
    Modal,
    /// The subagent panel changed.
    SubagentPanel,
    /// An animation frame became due.
    Animation,
    /// Notification presentation changed.
    Notification,
    /// Terminal dimensions changed.
    Resize,
    /// Terminal content was damaged outside the renderer.
    ExternalDamage,
}

/// A compact set of render-request reasons.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct ReasonSet(u16);

impl ReasonSet {
    /// Builds an empty reason set.
    #[must_use]
    pub const fn empty() -> Self {
        Self(0)
    }

    /// Adds a reason.
    pub fn insert(&mut self, reason: Reason) {
        self.0 |= reason_bit(reason);
    }

    /// Removes a reason.
    pub fn remove(&mut self, reason: Reason) {
        self.0 &= !reason_bit(reason);
    }

    /// Returns whether the set contains a reason.
    #[must_use]
    pub const fn contains(self, reason: Reason) -> bool {
        self.0 & reason_bit(reason) != 0
    }

    /// Returns the number of reasons in the set.
    #[must_use]
    pub const fn count(self) -> usize {
        self.0.count_ones() as usize
    }

    fn union_with(&mut self, other: Self) {
        self.0 |= other.0;
    }
}

const fn reason_bit(reason: Reason) -> u16 {
    1 << reason as u8
}

/// One animation phase proposed for a future committed frame.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct AnimationCandidate {
    /// Monotonically wrapping candidate identifier.
    pub generation: u64,
    /// Proposed animation phase.
    pub phase: i16,
}

/// Work captured by one frame attempt.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct AttemptSnapshot {
    /// Reasons captured by the attempt.
    pub reasons: ReasonSet,
    /// Invalidation ranges captured by the attempt.
    pub invalidations: FrameInvalidationSet,
    /// Animation candidate captured by the attempt, if any.
    pub animation_candidate: Option<AnimationCandidate>,
}

/// Failure to begin a frame attempt.
#[derive(Clone, Copy, Debug, Error, Eq, PartialEq)]
pub enum BeginAttemptError {
    /// Another frame attempt is already active.
    #[error("a frame attempt is already in progress")]
    AttemptInProgress,
}

/// A captured frame request that restores unfinished work when dropped.
#[derive(Debug)]
pub struct FrameAttempt<'a> {
    state: &'a mut RenderRequestState,
    /// Work captured when the attempt began.
    pub snapshot: AttemptSnapshot,
    active: bool,
}

impl FrameAttempt<'_> {
    /// Gives frame preparation access to requests raised while painting.
    pub fn state_mut(&mut self) -> &mut RenderRequestState {
        self.state
    }

    /// Restores the captured work and finishes the attempt.
    pub fn restore(mut self) {
        self.restore_if_active();
    }

    /// Commits the captured work and publishes its animation state.
    pub fn commit(mut self, committed_at_ms: i64, interval_ms: i64, animation_visible: bool) {
        assert!(self.active, "frame attempt is no longer active");
        self.state
            .commit_attempt_assume_active(self.snapshot, committed_at_ms, interval_ms, animation_visible);
        self.active = false;
    }

    fn restore_if_active(&mut self) {
        if self.active {
            self.state.restore_attempt_assume_active(self.snapshot);
            self.active = false;
        }
    }
}

impl Drop for FrameAttempt<'_> {
    fn drop(&mut self) {
        self.restore_if_active();
    }
}

mod constants;
use constants::ANIMATION_MAX_PHASE;
pub use constants::{
    ANIMATION_INTERVAL_MS, ANIMATION_PADDING, BLINK_HALF_PERIOD_FRAMES, MAX_CONSECUTIVE_INPUT_PENDING_ABORTS,
};

const fn next_animation_phase(phase: i16) -> i16 {
    let next = phase + 1;
    if next > ANIMATION_MAX_PHASE {
        -ANIMATION_PADDING
    } else {
        next
    }
}

/// Pending render work and the state of the active frame transaction.
#[derive(Debug, Eq, PartialEq)]
pub struct RenderRequestState {
    pending_reasons: ReasonSet,
    pending_invalidations: FrameInvalidationSet,
    attempt_active: bool,
    attempt_has_invalidations: bool,
    attempt_affects_approval: bool,
    frame_admission_block_depth: usize,
    submitted_prompt_transition_pending: bool,
    /// Whether resize geometry still needs to be applied.
    pub resize_dirty: bool,
    /// Earliest time at which deferred resize geometry may be applied.
    pub resize_apply_after_ms: i64,
    /// Whether settled-width reflow still needs a committed frame.
    pub pending_settled_width_reflow: bool,
    committed_animation_phase: i16,
    /// Deadline for the next animation candidate.
    pub animation_next_deadline_ms: i64,
    /// Whether the latest committed frame displayed animation.
    pub animation_visible: bool,
    animation_candidates: [AnimationCandidate; 2],
    animation_candidate_len: u8,
    animation_candidate_in_flight: bool,
    next_animation_generation: u64,
    consecutive_input_pending_aborts: u8,
    observed_compaction_revision: u64,
}

impl Default for RenderRequestState {
    fn default() -> Self {
        Self {
            pending_reasons: ReasonSet::empty(),
            pending_invalidations: FrameInvalidationSet::empty(),
            attempt_active: false,
            attempt_has_invalidations: false,
            attempt_affects_approval: false,
            frame_admission_block_depth: 0,
            submitted_prompt_transition_pending: false,
            resize_dirty: false,
            resize_apply_after_ms: 0,
            pending_settled_width_reflow: false,
            committed_animation_phase: -ANIMATION_PADDING,
            animation_next_deadline_ms: 0,
            animation_visible: false,
            animation_candidates: [AnimationCandidate::default(); 2],
            animation_candidate_len: 0,
            animation_candidate_in_flight: false,
            next_animation_generation: 1,
            consecutive_input_pending_aborts: 0,
            observed_compaction_revision: 0,
        }
    }
}

impl RenderRequestState {
    /// Requests a footer repaint when transcript compaction advances.
    pub fn observe_compaction_revision(&mut self, revision: u64) {
        if self.observed_compaction_revision == revision {
            return;
        }
        self.observed_compaction_revision = revision;
        self.request(Reason::Footer);
    }

    /// Requests a frame for one reason, coalescing duplicates.
    pub fn request(&mut self, reason: Reason) {
        self.pending_reasons.insert(reason);
    }

    /// Records an invalidated row range and requests the matching frame reason.
    pub fn request_invalidation(&mut self, range: FrameInvalidationRange) {
        self.pending_invalidations.append_or_collapse(range);
        self.request(reason_for_invalidation(range.reason));
    }

    /// Returns whether any render work is pending.
    #[must_use]
    pub const fn has_pending(&self) -> bool {
        self.pending_reasons.count() > 0 || !self.pending_invalidations.is_empty() || self.animation_candidate_len > 0
    }

    /// Returns whether a specific reason is pending.
    #[must_use]
    pub const fn has_reason(&self, reason: Reason) -> bool {
        self.pending_reasons.contains(reason)
    }

    /// Clears one pending reason without changing other work.
    pub fn clear_reason(&mut self, reason: Reason) {
        self.pending_reasons.remove(reason);
    }

    /// Returns whether the active attempt captured invalidations.
    #[must_use]
    pub const fn attempt_has_invalidations(&self) -> bool {
        self.attempt_active && self.attempt_has_invalidations
    }

    /// Returns the number of distinct pending reasons.
    #[must_use]
    pub const fn pending_reason_count(&self) -> usize {
        self.pending_reasons.count()
    }

    /// Returns the pending invalidation ranges.
    #[must_use]
    pub const fn pending_invalidations(&self) -> FrameInvalidationSet {
        self.pending_invalidations
    }

    /// Returns whether another input-pending cancellation is allowed.
    #[must_use]
    pub const fn permits_input_pending_abort(&self) -> bool {
        self.consecutive_input_pending_aborts < MAX_CONSECUTIVE_INPUT_PENDING_ABORTS
    }

    /// Records an input-pending cancellation, saturating the counter.
    pub fn note_input_pending_abort(&mut self) {
        self.consecutive_input_pending_aborts = self.consecutive_input_pending_aborts.saturating_add(1);
    }

    /// Clears the input-pending cancellation streak.
    pub fn reset_input_pending_abort_streak(&mut self) {
        self.consecutive_input_pending_aborts = 0;
    }

    /// Returns whether no pending work can affect approval presentation.
    #[must_use]
    pub fn settled_for_approval(&self) -> bool {
        !reasons_affect_approval(self.pending_reasons)
            && self.pending_invalidations.is_empty()
            && !self.attempt_affects_approval
            && !self.resize_lifecycle_pending()
    }

    /// Drops deferred row ranges without clearing pending reasons.
    pub fn clear_pending_invalidations(&mut self) {
        self.pending_invalidations = FrameInvalidationSet::empty();
    }

    /// Observes a resize signal and extends its debounce deadline.
    pub fn observe_resize_signal(&mut self, now_ms: i64, debounce_ms: i64) {
        self.resize_dirty = true;
        self.resize_apply_after_ms = now_ms + debounce_ms;
        self.request(Reason::Resize);
    }

    /// Marks resize geometry complete and optionally requests settled reflow.
    pub fn complete_resize_geometry(&mut self, requires_settled_replay: bool) {
        self.resize_dirty = false;
        if requires_settled_replay {
            self.pending_settled_width_reflow = true;
        }
    }

    /// Acknowledges the frame that committed settled resize geometry.
    pub fn acknowledge_settled_resize_commit(&mut self) {
        self.pending_settled_width_reflow = false;
    }

    /// Returns whether any resize lifecycle work remains.
    #[must_use]
    pub const fn resize_lifecycle_pending(&self) -> bool {
        self.resize_dirty || self.pending_settled_width_reflow
    }

    /// Returns whether deferred resize geometry may now be applied.
    #[must_use]
    pub const fn should_apply_deferred_resize(&self, now_ms: i64) -> bool {
        self.resize_dirty && now_ms >= self.resize_apply_after_ms
    }

    /// Returns whether a frame attempt is currently inadmissible.
    #[must_use]
    pub const fn blocks_frame_commit(&self) -> bool {
        self.resize_dirty || self.frame_admission_block_depth > 0
    }

    /// Starts a nestable frame-admission block.
    pub fn begin_frame_admission_block(&mut self) {
        self.frame_admission_block_depth += 1;
    }

    /// Ends one frame-admission block.
    ///
    /// # Panics
    ///
    /// Panics when no block is active.
    pub fn end_frame_admission_block(&mut self) {
        assert!(
            self.frame_admission_block_depth > 0,
            "no frame admission block is active"
        );
        self.frame_admission_block_depth -= 1;
    }

    /// Starts the coalescing transition for a submitted prompt.
    pub fn begin_submitted_prompt_transition(&mut self) {
        if self.submitted_prompt_transition_pending {
            return;
        }
        self.submitted_prompt_transition_pending = true;
        self.begin_frame_admission_block();
    }

    /// Finishes the submitted-prompt transition if one is active.
    pub fn finish_submitted_prompt_transition(&mut self) {
        if !self.submitted_prompt_transition_pending {
            return;
        }
        self.submitted_prompt_transition_pending = false;
        self.end_frame_admission_block();
    }

    /// Returns whether a submitted-prompt transition is active.
    #[must_use]
    pub const fn submitted_prompt_transition_pending(&self) -> bool {
        self.submitted_prompt_transition_pending
    }

    /// Requests a due animation frame unless another candidate is queued or in flight.
    pub fn request_animation_due(&mut self, now_ms: i64) -> bool {
        if !self.animation_visible
            || self.animation_next_deadline_ms == 0
            || now_ms < self.animation_next_deadline_ms
            || self.animation_candidate_in_flight
            || self.animation_candidate_len > 0
        {
            return false;
        }

        self.animation_candidates[0] = AnimationCandidate {
            generation: self.next_animation_generation,
            phase: next_animation_phase(self.committed_animation_phase),
        };
        self.animation_candidate_len = 1;
        self.next_animation_generation = self.next_animation_generation.wrapping_add(1);
        self.request(Reason::Animation);
        true
    }

    /// Queues an animation reset, replacing the latest queued candidate.
    pub fn request_animation_reset(&mut self) {
        let candidate = AnimationCandidate {
            generation: self.next_animation_generation,
            phase: -ANIMATION_PADDING,
        };
        self.next_animation_generation = self.next_animation_generation.wrapping_add(1);

        if self.animation_candidate_len > 0 {
            self.animation_candidates[usize::from(self.animation_candidate_len - 1)] = candidate;
        } else {
            self.animation_candidates[0] = candidate;
            self.animation_candidate_len = 1;
        }
        self.request(Reason::Animation);
    }

    /// Returns the phase published by the latest committed frame.
    #[must_use]
    pub const fn visible_animation_phase(&self) -> i16 {
        self.committed_animation_phase
    }

    /// Captures all currently pending work for one frame transaction.
    pub fn begin_attempt(&mut self) -> Result<Option<FrameAttempt<'_>>, BeginAttemptError> {
        if self.attempt_active {
            return Err(BeginAttemptError::AttemptInProgress);
        }
        if self.blocks_frame_commit() || !self.has_pending() {
            return Ok(None);
        }

        self.attempt_active = true;
        let mut snapshot = AttemptSnapshot {
            reasons: self.pending_reasons,
            invalidations: self.pending_invalidations,
            animation_candidate: None,
        };
        self.attempt_has_invalidations = !snapshot.invalidations.is_empty();
        self.attempt_affects_approval = reasons_affect_approval(snapshot.reasons) || self.attempt_has_invalidations;
        self.pending_reasons = ReasonSet::empty();
        self.pending_invalidations = FrameInvalidationSet::empty();

        if self.animation_candidate_len > 0 {
            snapshot.animation_candidate = Some(self.animation_candidates[0]);
            self.remove_first_animation_candidate();
            snapshot.reasons.insert(Reason::Animation);
            self.animation_candidate_in_flight = true;
        }
        if self.animation_candidate_len > 0 {
            self.pending_reasons.insert(Reason::Animation);
        }

        Ok(Some(FrameAttempt {
            state: self,
            snapshot,
            active: true,
        }))
    }

    fn commit_attempt_assume_active(
        &mut self,
        snapshot: AttemptSnapshot,
        committed_at_ms: i64,
        interval_ms: i64,
        animation_visible: bool,
    ) {
        assert!(self.attempt_active, "no frame attempt is active");
        let was_visible = self.animation_visible;

        if let Some(candidate) = snapshot.animation_candidate {
            self.committed_animation_phase = candidate.phase;
        }
        self.animation_visible = animation_visible;
        if !animation_visible {
            self.committed_animation_phase = -ANIMATION_PADDING;
            self.animation_next_deadline_ms = 0;
        } else if snapshot.animation_candidate.is_some() || !was_visible || self.animation_next_deadline_ms == 0 {
            self.animation_next_deadline_ms = committed_at_ms + interval_ms;
        }

        self.animation_candidate_in_flight = false;
        self.attempt_has_invalidations = false;
        self.attempt_affects_approval = false;
        self.attempt_active = false;
        self.reset_input_pending_abort_streak();
    }

    fn restore_attempt_assume_active(&mut self, snapshot: AttemptSnapshot) {
        assert!(self.attempt_active, "no frame attempt is active");
        self.pending_reasons.union_with(snapshot.reasons);
        for range in snapshot.invalidations.ranges() {
            self.pending_invalidations.append_or_collapse(*range);
        }
        if let Some(candidate) = snapshot.animation_candidate {
            assert!(
                usize::from(self.animation_candidate_len) < self.animation_candidates.len(),
                "animation candidate queue is full"
            );
            for index in (1..=usize::from(self.animation_candidate_len)).rev() {
                self.animation_candidates[index] = self.animation_candidates[index - 1];
            }
            self.animation_candidates[0] = candidate;
            self.animation_candidate_len += 1;
            self.pending_reasons.insert(Reason::Animation);
        }

        self.animation_candidate_in_flight = false;
        self.attempt_has_invalidations = false;
        self.attempt_affects_approval = false;
        self.attempt_active = false;
    }

    fn remove_first_animation_candidate(&mut self) {
        if self.animation_candidate_len == 0 {
            return;
        }
        for index in 1..usize::from(self.animation_candidate_len) {
            self.animation_candidates[index - 1] = self.animation_candidates[index];
        }
        self.animation_candidate_len -= 1;
    }
}

const fn reason_for_invalidation(reason: FrameInvalidationReason) -> Reason {
    match reason {
        FrameInvalidationReason::Resize => Reason::Resize,
        FrameInvalidationReason::OwnedBandChange
        | FrameInvalidationReason::ViewportReanchor
        | FrameInvalidationReason::TerminalScroll
        | FrameInvalidationReason::ExternalClear
        | FrameInvalidationReason::ToggleCommandOutput
        | FrameInvalidationReason::PartialWrite
        | FrameInvalidationReason::ShadowFeedFailure
        | FrameInvalidationReason::DiagnosticWipe
        | FrameInvalidationReason::ReservedGapClear => Reason::ExternalDamage,
    }
}

fn reasons_affect_approval(reasons: ReasonSet) -> bool {
    reasons.contains(Reason::Modal)
        || reasons.contains(Reason::Resize)
        || reasons.contains(Reason::ExternalDamage)
        || reasons.contains(Reason::FirstFrame)
}

#[cfg(test)]
mod tests;
