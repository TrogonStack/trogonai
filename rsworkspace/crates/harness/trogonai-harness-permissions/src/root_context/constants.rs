/// How much of a conversation the classifier is ever shown.
pub const MAX_ROOT_USER_BYTES: usize = 1024;

/// How much of that may be permission feedback carried from earlier turns.
pub(super) const MAX_PERSISTED_PERMISSION_FEEDBACK_BYTES: usize = 320;

/// How much may be permission feedback from the turn now running.
pub(super) const MAX_SAME_TURN_PERMISSION_FEEDBACK_BYTES: usize = 384;

pub(super) const CURRENT_LABEL: &str = "current_request: ";

pub(super) const FIRST_ROOT_USER_LABEL: &str = "first_root_user_request: ";

pub(super) const RECENT_ROOT_USER_LABEL: &str = "recent_root_user_request: ";

pub(super) const OMITTED_ROOT_USER_LABEL: &str = "omitted_proven_root_user_turns: ";

pub(super) const TRUSTED_FEEDBACK_LABEL: &str = "trusted_user_permission_feedback: ";

pub(super) const OMITTED_FEEDBACK_LABEL: &str = "omitted_trusted_user_permission_feedback: ";

pub(super) const CONTENT_OMISSION_MARKER: &str = " [... omitted ...] ";

/// Room kept back for an omission count that is only written at the end.
pub(super) const COUNT_MARKER_RESERVE: usize = 64;
