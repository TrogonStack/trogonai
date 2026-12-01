pub(super) const MAX_FILE_PICKER_ROWS: u16 = 10;

pub(super) const MINIMUM_TRANSCRIPT_ROWS: u16 = 5;

/// Gap between inline picker label and metadata columns.
pub const INLINE_PICKER_COLUMN_GAP_WIDTH: usize = 4;

pub(super) const TEAM_QUERY_PREFIX: &str = "   Choose a Vercel team · Search: ";

pub(super) const COMPACT_TEAM_QUERY_PREFIX: &str = "Search: ";

pub(super) const ONBOARDING_NOTE: &str = "   ⚠︎ Note: TrogonAI Agent is experimental and defaults to auto mode.";

pub(super) const ONBOARDING_NOTE_LINK: &str = concat!(
    "   ⚠︎ Note: TrogonAI Agent is experimental and defaults to auto mode. ",
    "\x1b]8;id=trogonai-onboarding;https://github.com/TrogonStack/trogonai\x1b\\",
    "\x1b[4mLearn more\x1b[24m\x1b]8;;\x1b\\"
);

pub(super) const PICKER_ANNOTATION_SEPARATOR: &str = " · ";
