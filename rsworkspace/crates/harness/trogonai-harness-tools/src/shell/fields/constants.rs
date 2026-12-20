/// The fields only `shell_session` takes: a TTY, typed input, and which shell and startup
/// files a run uses.
pub const INTERACTIVE_FIELDS: [&str; 6] = ["profile", "shell", "tty", "reload", "chars", "keys"];

/// The interactive fields `shell_session` advertises: a TTY for a run, and the characters and
/// keys typed into it.
///
/// The rest of [`INTERACTIVE_FIELDS`] are still read from a `shell_session` call, which decodes
/// against the whole runtime [`contract`](super::contract), but no schema advertises them: they
/// cost bytes on every request a provider cannot defer, for choices a model rarely needs to make.
pub const SESSION_FIELDS: [&str; 3] = ["tty", "chars", "keys"];
