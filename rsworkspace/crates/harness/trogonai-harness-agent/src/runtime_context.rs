//! What the model is told about the run it is in.
//!
//! Every one of them is written to be skippable. A run with nothing to say
//! about its access scope appends nothing rather than appending an empty
//! heading, because a heading with no items under it reads to a model as an
//! answer, and the answer would be wrong.
//!
//! Untrusted values reach these messages: a path, a directory name. They are
//! written through [`ModelScalar`], so a directory named
//! `</context><injected>` arrives as text rather than as structure.

use std::fmt::Write as _;

use trogonai_harness_contracts::PermissionMode;
use trogonai_harness_text::ModelScalar;
use trogonai_harness_types::Message;
use trogonai_harness_workspace::{AccessScope, ChangeTracker};

use crate::constants::MAX_NAMED_TEST_FILES;
pub use crate::constants::STALE_SHELL_HANDLES_CONTEXT;

/// Bounded policy controlling optional transient runtime context notes.
///
/// Required turn identity, noninteractive guidance, permission-mode context,
/// and stale-shell-handle notices remain unconditionally emitted and cannot be
/// disabled by this policy.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RuntimeContextPolicy {
    include_git_metadata: bool,
    include_workspace_access_summary: bool,
    include_focused_verification: bool,
    max_named_test_files: usize,
    max_additional_directories: Option<usize>,
}

impl RuntimeContextPolicy {
    /// The default runtime-context policy matching compiled defaults.
    pub const DEFAULT: Self = Self {
        include_git_metadata: true,
        include_workspace_access_summary: true,
        include_focused_verification: true,
        max_named_test_files: MAX_NAMED_TEST_FILES,
        max_additional_directories: None,
    };

    /// Sets whether optional git metadata is collected for the turn context block.
    #[must_use]
    pub const fn with_include_git_metadata(mut self, include: bool) -> Self {
        self.include_git_metadata = include;
        self
    }

    /// Sets whether the advisory summary of additional authorized directories is emitted.
    ///
    /// Disabling this note never alters native [`AccessScope`] enforcement.
    #[must_use]
    pub const fn with_include_workspace_access_summary(mut self, include: bool) -> Self {
        self.include_workspace_access_summary = include;
        self
    }

    /// Sets whether the focused-verification advisory note for tracked edits is emitted.
    #[must_use]
    pub const fn with_include_focused_verification(mut self, include: bool) -> Self {
        self.include_focused_verification = include;
        self
    }

    /// Sets a narrowing cap on named test files in the focused-verification note.
    ///
    /// Values above the native ceiling are clamped to [`MAX_NAMED_TEST_FILES`].
    #[must_use]
    pub const fn with_max_named_test_files(mut self, limit: usize) -> Self {
        self.max_named_test_files = if limit > MAX_NAMED_TEST_FILES {
            MAX_NAMED_TEST_FILES
        } else {
            limit
        };
        self
    }

    /// Sets an optional cap on additional authorized directories listed in the
    /// workspace-access summary note.
    #[must_use]
    pub const fn with_max_additional_directories(mut self, limit: Option<usize>) -> Self {
        self.max_additional_directories = limit;
        self
    }

    /// Whether optional git metadata is collected for the turn context block.
    #[must_use]
    pub const fn include_git_metadata(self) -> bool {
        self.include_git_metadata
    }

    /// Whether the advisory summary of additional authorized directories is emitted.
    #[must_use]
    pub const fn include_workspace_access_summary(self) -> bool {
        self.include_workspace_access_summary
    }

    /// Whether the focused-verification advisory note for tracked edits is emitted.
    #[must_use]
    pub const fn include_focused_verification(self) -> bool {
        self.include_focused_verification
    }

    /// Maximum named test files in the focused-verification note.
    #[must_use]
    pub const fn max_named_test_files(self) -> usize {
        self.max_named_test_files
    }

    /// Optional cap on additional authorized directories listed in the summary.
    #[must_use]
    pub const fn max_additional_directories(self) -> Option<usize> {
        self.max_additional_directories
    }
}

impl Default for RuntimeContextPolicy {
    fn default() -> Self {
        Self::DEFAULT
    }
}

/// What a permission mode means for the model's own planning.
///
/// Each sentence ends by saying that tool admission is still authoritative, because the point
/// of telling a model the mode at all is to shape what it attempts, and a model that reads
/// `yolo` as permission to stop checking results has been told the wrong thing.
#[must_use]
pub const fn permission_mode_context(mode: PermissionMode) -> &'static str {
    match mode {
        PermissionMode::Ask => {
            "Runtime context: permission mode is ask. Sensitive tool calls may require user approval unless configured rules or session grants already decide them. Tool admission remains authoritative."
        }
        PermissionMode::Auto => {
            "Runtime context: permission mode is auto. After configured rules, session grants, and deterministic safe-tool authority, trogonai reviews each unresolved sensitive tool call once. An automatic non-allow first returns a failed tool result for autonomous replanning. Choose a materially different safe action or an existing deterministic safe tool; do not repeat the blocked action unchanged. After bounded recovery, trogonai uses its existing human approval channel. Do not fabricate approval or ask the user to approve prematurely. Tool admission remains authoritative."
        }
        PermissionMode::Yolo => {
            "Runtime context: permission mode is yolo. Trogonai permission policy and sandboxing are disabled. Tool lookup, argument validation, execution authority, cancellation, limits, operating-system permissions, and remote authentication remain authoritative."
        }
    }
}

/// The project's own instructions, when it has any.
///
/// Static because it is the same for every turn of the session, which is what lets a provider
/// cache it.
pub fn append_static(project_context: &str, messages: &mut Vec<Message>) {
    if project_context.is_empty() {
        return;
    }
    messages.push(Message::system(project_context));
}

/// The directories this run may reach outside the workspace.
///
/// The note says these directories contribute no project instructions, which is
/// the part a model gets wrong on its own: a reachable repository looks exactly
/// like one whose `AGENTS.md` applies.
pub fn append_workspace_access_context(scope: Option<&AccessScope>, messages: &mut Vec<Message>) {
    append_workspace_access_context_with_policy(scope, RuntimeContextPolicy::DEFAULT, messages);
}

/// [`append_workspace_access_context`], bounded by `policy`.
pub fn append_workspace_access_context_with_policy(
    scope: Option<&AccessScope>,
    policy: RuntimeContextPolicy,
    messages: &mut Vec<Message>,
) {
    if !policy.include_workspace_access_summary() {
        return;
    }
    let Some(scope) = scope else {
        return;
    };
    let additional = scope.additional();
    if additional.is_empty() {
        return;
    }

    let listed_limit = policy.max_additional_directories().unwrap_or(additional.len());
    let listed_count = additional.len().min(listed_limit);
    let omitted_count = additional.len().saturating_sub(listed_count);

    let mut note = String::from(
        "Runtime context: the following additional directories are access-authorized for this run. Relative paths still resolve from the primary workspace. These directories do not contribute AGENTS.md or other project instructions.\n",
    );
    for root in &additional[..listed_count] {
        let path = root.as_path().to_string_lossy();
        let _ = writeln!(note, "- {}", ModelScalar::encode(&path));
    }
    if omitted_count > 0 {
        let _ = writeln!(note, "- omitted_additional_directories={omitted_count}");
    }
    messages.push(Message::system(note));
}

/// Which verification this turn's own changes justify.
///
/// A model that has just edited one file and then runs the whole suite is not being careful, it
/// is being expensive, and the evidence it brings back does not point at what it did. Each
/// touched area is named once however many files landed in it, so the note stays a set of
/// directions rather than a transcript.
pub fn append_focused_verification_context(tracker: Option<&ChangeTracker>, messages: &mut Vec<Message>) {
    append_focused_verification_context_with_policy(tracker, RuntimeContextPolicy::DEFAULT, messages);
}

/// [`append_focused_verification_context`], bounded by `policy`.
pub fn append_focused_verification_context_with_policy(
    tracker: Option<&ChangeTracker>,
    policy: RuntimeContextPolicy,
    messages: &mut Vec<Message>,
) {
    if !policy.include_focused_verification() {
        return;
    }
    let Some(tracker) = tracker else {
        return;
    };
    if tracker.is_empty() {
        return;
    }

    let mut note = String::from(
        "Runtime context: this turn has tracked file changes. Choose focused verification from the touched areas first; do not run generic or expensive verification commands unless the touched paths justify them or the user asked for them. Preserve exact evidence from verification commands in the final summary.\n",
    );
    let _ = writeln!(note, "- tracked_changes={}", tracker.len());

    let mut wrote_zig = false;
    let mut wrote_tests = false;
    let mut wrote_docs = false;
    let mut wrote_evals = false;
    let mut named_test_files = 0usize;
    let max_named_test_files = policy.max_named_test_files();
    for recorded in tracker.changes() {
        let path = recorded.change().path().to_string_lossy();

        if !wrote_zig && path.ends_with(".zig") {
            note.push_str("- touched_area=zig: run focused Zig tests/build checks for the changed module before broader verification.\n");
            wrote_zig = true;
        }
        if !wrote_tests && (path.contains("/tests/") || path.starts_with("tests/")) {
            note.push_str("- touched_area=tests: run the focused test file or suite that owns the changed test.\n");
            wrote_tests = true;
        }
        if !wrote_evals && path.contains("tests/evals/") {
            note.push_str("- touched_area=evals: run the focused Bun eval or matrix test before considering model-backed evals. Do not treat tests/evals/agent-quality-matrix.test.ts as model-backed; it is deterministic.\n");
            wrote_evals = true;
        }
        if named_test_files < max_named_test_files && path.ends_with(".test.ts") {
            let _ = writeln!(
                note,
                "- touched_test_file={}: run this test file directly before any broad suite.",
                ModelScalar::encode(&path)
            );
            named_test_files += 1;
        }
        if !wrote_docs && (path.ends_with(".md") || path.contains("/docs/")) {
            note.push_str("- touched_area=docs: verify references and examples rather than running unrelated builds by default.\n");
            wrote_docs = true;
        }
    }

    messages.push(Message::system(note));
}

#[cfg(test)]
mod tests;
