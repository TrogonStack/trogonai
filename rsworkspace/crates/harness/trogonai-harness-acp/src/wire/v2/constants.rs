//! Module constants.

/// The `_meta` key a tool call's extension metadata rides under.
pub(super) const TOOL_CALL_META: &str = "trogonai/toolCall";

/// The `_meta` key a finished command's structured record rides under.
pub(super) const COMMAND_RESULT_META: &str = "trogonai/commandResult";

/// The `_meta` key model recovery rides under on a session's info.
pub(super) const MODEL_RECOVERY_META: &str = "trogonai/modelResponseRecovery";

/// The `_meta` key a turn's provider usage rides under when it goes idle.
pub(super) const USAGE_META: &str = "trogonai/usage";

/// The `_meta` key a mode choice names its permission policy under.
pub(super) const PERMISSION_MODE_META: &str = "trogonai/permissionMode";
