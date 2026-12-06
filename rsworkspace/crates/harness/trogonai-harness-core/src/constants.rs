//! Every constant the crate names, in one place, so a limit or a marker is changed where it is read.

use std::time::Duration;

use trogonai_harness_skills::RootPolicy;

pub(crate) const LAUNCH_DOCUMENT_RESUME: &str = "resume";

pub(crate) const LAUNCH_DOCUMENT_MODEL: &str = "model";

pub(crate) const LAUNCH_DOCUMENT_PERMISSION_MODE: &str = "permissionMode";

pub(crate) const LAUNCH_DOCUMENT_RESUME_ID: &str = "id";

pub(crate) const LAUNCH_DOCUMENT_UPGRADE_RELAUNCH: &str = "upgradeRelaunch";

pub(crate) const LAUNCH_DOCUMENT_RECORD: &str = "record";

pub(crate) const LAUNCH_DOCUMENT_ADDITIONAL_DIRECTORIES: &str = "additionalDirectories";

pub(crate) const LAUNCH_DOCUMENT_SAVED_DIRECTORIES_SUPPRESSED: &str = "savedDirectoriesSuppressed";

/// Maximum file-completion rows retained by the input runtime.
pub const FILE_PICKER_COMPLETION_CAP: usize =
    trogonai_harness_interaction::input_completion_runtime::FILE_PICKER_COMPLETION_CAP;

/// Control byte used by the ready-upgrade shortcut.
pub const CTRL_G_UPGRADE_BYTE: u8 = 7;

/// Rows reserved below the transcript by the interactive surface.
pub const FOOTER_ROWS: u16 = 4;

/// Poll interval while the native application is active.
pub const ACTIVE_POLL_TIMEOUT: Duration = Duration::from_millis(8);

/// Maximum transcript storage retained by the application.
pub const MAX_TRANSCRIPT_BYTES: usize = 256 * 1024;

/// Delay used to distinguish an escape key from an escape sequence.
pub const INPUT_ESCAPE_TIMEOUT: Duration = Duration::from_millis(30);

/// Maximum number of prompts retained by the composer history.
pub const MAX_PROMPT_HISTORY: usize = 100;

/// Skill roots used by a WebAssembly application.
///
/// A hosted application has neither native workspace roots nor a managed
/// installation directory. Its embedder supplies any skills it exposes.
pub const WASM_SKILL_ROOT_POLICY: RootPolicy<'static> = RootPolicy {
    workspace_roots: &[],
    managed_root_source: None,
    global_roots: &[],
};

pub(crate) const CTRL_U_BYTE: u8 = 21;

/// The variable naming the tmux session a terminal runs in.
pub(crate) const TMUX_ENV: &str = "TMUX";
