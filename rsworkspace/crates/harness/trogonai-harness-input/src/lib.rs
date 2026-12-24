#![cfg_attr(test, allow(clippy::expect_used, clippy::panic, clippy::unwrap_used))]

//! What a keystroke means, before anything is drawn.

#![forbid(unsafe_code)]

pub mod action;
pub mod binding;
pub mod clipboard_selection;
pub mod composer_stash;
mod constants;
pub mod continuation;
pub mod cutting;
pub mod deletion;
pub mod editor;
pub mod entities;
pub mod file_completion_state;
pub mod framing;
pub mod gesture;
pub mod history;
pub mod horizontal;
pub mod kill_ring;
pub mod model_query;
pub mod paste;
pub mod picker;
pub mod prompt_history;
pub mod rejection;
pub mod replacement;
pub mod reset;
pub mod rewrite;
pub mod scalar;
pub mod selection;
mod selection_discard;
pub mod undo;
pub mod vertical;

pub use action::{
    Action, Modifiers, MousePointer, MousePointerKind, MouseWheel, MoveIntent, MoveKind, ShortcutAction,
    TerminalDecodeContext,
};
pub use clipboard_selection::{ClipboardResult, copy_selection, cut_selection};
pub use composer_stash::{ComposerStash, ComposerView};
pub use cutting::CutKind;
pub use deletion::DeletionKind;
pub use editor::{Editor, PickerPolicy};
pub use entities::{
    Entity, EntityKind, RegisteredEntities, ReplacedRangeNotInText, ReplacedRangeNotInTextError, SkillToken,
    image_token_is_placed_in, skill_token_inserted_len,
};
pub use file_completion_state::{
    CAPACITY as FILE_COMPLETION_CAPACITY, CandidateKind, FileCompletionState, IndexState,
    MAX_PATH_LEN as FILE_COMPLETION_MAX_PATH_LEN, MatchSpan, ReadableRevision, Receipt, Rows, RowsCopyError,
    SearchResult, SearchResultRef, Status as FileCompletionStatus, View as FileCompletionView,
};
pub use framing::{
    Boundary, BracketedPaste, Destination, DroppedSuffixBytes, FinalizeFailure, Finish, InputLimits, ResetReason,
    Settlement,
};
pub use gesture::{CTRL_C_EXIT_WINDOW, Cleared, ESCAPE_CLEAR_WINDOW, ESCAPE_INTERRUPT_WINDOW, Gestures, Press};
pub use history::{CursorSpan, Edit, EditHistory, MAX_ENTRIES, MAX_RETAINED_BYTES};
pub use kill_ring::{KillError, KillRing, LineBounds, Yank, Yanking};
pub use paste::{
    LARGE_PASTE_CHARACTER_THRESHOLD, PasteId, PastedBlock, PastedBlocks, PlaceholderSpan, count_lines,
    should_use_placeholder,
};
pub use picker::{
    FilePickerQuery, Highlight, InlinePickerKind, InlineSkillQuery, InlineSlashQuery, LOGIN_PREFIX,
    MODEL_PICKER_FAST_OPTIONS, ModelPickerQuery, ModelPickerStage, PROVIDER_PICKER_PREFIXES, PROVIDER_PREFIX, Pickers,
    ProviderPickerQuery, ProviderPickerStage, filter_annotated_labels, is_bare_model_command_at_cursor,
    is_file_picker_terminator, matching_labels,
};
pub use prompt_history::{Direction, Entry, NavigationSnapshot, PromptHistory, Recall, RecallError, Recalling};
pub use rejection::RejectionNotice;
pub use replacement::{ImageBlocks, WriteOutcome};
pub use reset::{Resetting, discard_pending_scalar, discard_selection};
pub use scalar::{DropReason, Dropped, Owner, Pending, Scalar, ScalarStream, Step};
pub use vertical::{PreferredColumn, VerticalNavigation};
