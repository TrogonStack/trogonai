//! Constants for the `ask::run::offered_tools` module.

/// The tools an `ask` run leaves out unless `--tools` adds them back.
pub(crate) const ON_REQUEST: &[&str] = &[
    "ask_user_question",
    "install_skill",
    "memory",
    "open_file",
    "semantic_search",
    "subagent",
    "web_fetch",
    "web_search",
];
