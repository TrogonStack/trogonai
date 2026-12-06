/// Programs that show text already saved somewhere: a file, or another
/// stage's output.
///
/// When one of these is in a command, the model asked to see that text as it
/// is, so no output rewrite applies. A test log read back with `cat` keeps
/// every passing line, because the model may need to check that line.
pub(super) const TEXT_DISPLAY_PROGRAMS: &[&str] = &[
    "awk", "bat", "batcat", "cat", "cut", "grep", "head", "jq", "less", "more", "nl", "od", "rg", "sed", "sort",
    "strings", "tac", "tail", "uniq", "xxd", "zcat",
];

/// Shell operators that start a new command.
pub(super) const COMMAND_SEPARATORS: &[&str] = &[";", "|", "||", "&", "&&", "(", ")", "{", "}"];
