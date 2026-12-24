pub(super) const DIFF_METADATA_PREFIXES: &[&[u8]] = &[
    b"diff ",
    b"index ",
    b"new file",
    b"deleted file",
    b"similarity",
    b"rename ",
];

/// Shell operator bytes, `*` included so globs read as syntax.
pub(super) const SHELL_OPERATORS: &[u8] = b"&|;<>*";

/// Control keywords after which the next word is again a command.
pub(super) const SHELL_COMMAND_PREFIXES: &[&[u8]] = &[b"if", b"then", b"elif", b"else", b"while", b"until", b"do"];
