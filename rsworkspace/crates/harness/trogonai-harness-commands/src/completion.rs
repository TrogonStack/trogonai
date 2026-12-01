//! What the completion bar offers as a command is being typed.

use crate::spec::{SlashPresentationCategory, SlashRegistry, SlashSpec, nth_slash_command_completion_match};
use trogonai_harness_text::menu_query::{Field, Query, filter_floor};

mod constants;
use constants::{ALLOWLIST_ACTIONS, ALLOWLIST_VIEWS, ARG_COMPLETION_COMMANDS, BLANKS};

/// A command whose arguments complete from a fixed list.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ArgCompletionCommand {
    /// `/sandbox`.
    Sandbox,
    /// `/statusline`.
    Statusline,
    /// `/sound`.
    Notifications,
    /// `/permissions`.
    Permissions,
    /// `/appearance`.
    Appearance,
    /// `/input`.
    Input,
    /// `/maxxing`.
    Maxxing,
    /// `/workspace`.
    Workspace,
}

impl ArgCompletionCommand {
    /// The token this command is typed as.
    #[must_use]
    pub const fn token(self) -> &'static str {
        match self {
            Self::Sandbox => "/sandbox",
            Self::Statusline => "/statusline",
            Self::Notifications => "/sound",
            Self::Permissions => "/permissions",
            Self::Appearance => "/appearance",
            Self::Input => "/input",
            Self::Maxxing => "/maxxing",
            Self::Workspace => "/workspace",
        }
    }

    /// Every whole call this command completes to.
    #[must_use]
    pub const fn completions(self) -> &'static [&'static str] {
        match self {
            Self::Sandbox => &["/sandbox os", "/sandbox none"],
            Self::Statusline => &[
                "/statusline sandbox",
                "/statusline context",
                "/statusline session",
                "/statusline plan",
            ],
            Self::Notifications => &["/sound on", "/sound off", "/sound max"],
            Self::Permissions => &[
                "/permissions ask",
                "/permissions auto",
                "/permissions remember",
                "/permissions revoke",
                "/permissions yolo",
                "/permissions reset",
            ],
            Self::Appearance => &[
                "/appearance input lines",
                "/appearance input tint",
                "/appearance presentation normal",
                "/appearance presentation minimal",
            ],
            Self::Input => &["/input lines", "/input tint"],
            Self::Maxxing => &["/maxxing minimal", "/maxxing legacy"],
            Self::Workspace => &[
                "/workspace list",
                "/workspace add",
                "/workspace remove",
                "/workspace clear",
            ],
        }
    }

    /// Where the argument begins inside a whole call.
    const fn label_offset(self) -> usize {
        self.token().len() + 1
    }
}

/// The argument typed so far after one particular command, if that is what
/// `prefix` is.
///
/// Both ends are trimmed, so a trailing space does not narrow the list to
/// nothing.
#[must_use]
pub fn arg_completion_query(prefix: &str, command: ArgCompletionCommand) -> Option<&str> {
    Some(argument_of(prefix, command.token())?.trim_matches(BLANKS))
}

/// The argument typed so far after `/allowlist`, if that is what `prefix` is.
///
/// Unlike every other command, only the start is trimmed: `/allowlist add ` and
/// `/allowlist add` are different points in the grammar, and the trailing space
/// is what tells them apart.
#[must_use]
pub fn allowlist_arg_completion_query(prefix: &str) -> Option<&str> {
    Some(argument_of(prefix, "/allowlist")?.trim_start_matches(BLANKS))
}

/// Everything after `command` in `prefix`, when a blank separates the two.
fn argument_of<'prefix>(prefix: &'prefix str, command: &str) -> Option<&'prefix str> {
    let rest = prefix.strip_prefix(command)?;
    if rest.starts_with(BLANKS) { Some(rest) } else { None }
}

/// The command whose arguments `prefix` is typing, and how much is typed.
fn matched_arg_command(prefix: &str) -> Option<(ArgCompletionCommand, &str)> {
    ARG_COMPLETION_COMMANDS
        .iter()
        .find_map(|command| Some((*command, arg_completion_query(prefix, *command)?)))
}

/// The first command a typed prefix could grow into.
///
/// Used for the inline suggestion drawn past the cursor, which is why it wants
/// a strictly longer command: a prefix that already is a whole command has
/// nothing left to suggest.
#[must_use]
pub fn first_slash_completion(registry: SlashRegistry<'_>, prefix: &str) -> Option<&'static str> {
    if !prefix.starts_with('/') {
        return None;
    }
    for spec in registry.commands() {
        if spec.catalog.is_none() {
            continue;
        }
        if spec.command.starts_with(prefix) && spec.command.len() > prefix.len() {
            return Some(spec.command);
        }
        if spec.show_aliases_in_completion
            && let Some(alias) = spec
                .aliases
                .iter()
                .copied()
                .find(|alias| alias.starts_with(prefix) && alias.len() > prefix.len())
        {
            return Some(alias);
        }
    }
    None
}

/// The part of a typed line the completion bar is completing.
///
/// A line that is not a slash command completes nothing, and neither does a
/// command that takes no arguments once its name is complete: there the rest of
/// the line is prose, not an argument.
#[must_use]
pub fn slash_completion_prefix<'input>(registry: SlashRegistry<'_>, input: &'input str) -> Option<&'input str> {
    let prefix = input.trim_start_matches([' ', '\t', '\r', '\n']);
    if !prefix.starts_with('/') {
        return None;
    }
    let Some(command_end) = prefix.find([' ', '\t', '\r', '\n']) else {
        return Some(prefix);
    };
    let Some(spec) = registry.lookup(&prefix[..command_end]) else {
        return Some(prefix);
    };
    if spec.has_args { Some(prefix) } else { None }
}

/// How many completions a typed prefix has.
#[must_use]
pub fn slash_completion_count(registry: SlashRegistry<'_>, prefix: &str) -> usize {
    if let Some(query) = allowlist_arg_completion_query(prefix) {
        let state = allowlist_arg_completion_state(query);
        return state.matching().count();
    }
    if let Some((command, query)) = matched_arg_command(prefix) {
        return matching_args(command.completions(), command.label_offset(), query).count();
    }
    if !prefix.starts_with('/') {
        return 0;
    }
    slash_listed_completion_count(registry, prefix)
}

/// The nth completion, as the whole call it would leave behind.
#[must_use]
pub fn nth_slash_completion(registry: SlashRegistry<'_>, prefix: &str, n: usize) -> Option<&'static str> {
    if let Some(query) = allowlist_arg_completion_query(prefix) {
        return allowlist_arg_completion_state(query).matching().nth(n);
    }
    if let Some((command, query)) = matched_arg_command(prefix) {
        return matching_args(command.completions(), command.label_offset(), query).nth(n);
    }
    if !prefix.starts_with('/') {
        return None;
    }
    nth_slash_command_completion_match(registry, prefix, n).map(|matched| matched.command)
}

/// The nth completion, as the completion bar shows it.
///
/// An argument completion shows only the argument, because the command it
/// belongs to is already on the line in front of the bar.
#[must_use]
pub fn nth_slash_completion_label(registry: SlashRegistry<'_>, prefix: &str, n: usize) -> Option<&'static str> {
    if let Some(query) = allowlist_arg_completion_query(prefix) {
        let state = allowlist_arg_completion_state(query);
        return state.matching().nth(n).map(|full| &full[state.label_offset..]);
    }
    if let Some((command, query)) = matched_arg_command(prefix) {
        let offset = command.label_offset();
        return matching_args(command.completions(), offset, query)
            .nth(n)
            .map(|full| &full[offset..]);
    }
    nth_slash_completion(registry, prefix, n)
}

/// What the nth completion does, in one line.
///
/// Argument completions have no description of their own: the command's
/// description is already on screen.
#[must_use]
pub fn nth_slash_completion_description(registry: SlashRegistry<'_>, prefix: &str, n: usize) -> Option<&'static str> {
    if arg_completion_anchor(prefix).is_some() || !prefix.starts_with('/') {
        return None;
    }
    nth_slash_command_completion_match(registry, prefix, n)
        .and_then(|matched| matched.spec.catalog)
        .map(|catalog| catalog.completion_description)
}

/// The heading the nth completion is filed under.
#[must_use]
pub fn nth_slash_completion_category(
    registry: SlashRegistry<'_>,
    prefix: &str,
    n: usize,
) -> Option<SlashPresentationCategory> {
    if arg_completion_anchor(prefix).is_some() || !prefix.starts_with('/') {
        return None;
    }
    nth_slash_command_completion_match(registry, prefix, n)
        .and_then(|matched| matched.spec.catalog)
        .map(|catalog| catalog.category)
}

/// Where the argument begins in a line whose arguments are being completed.
///
/// `None` when the line is not completing arguments at all.
#[must_use]
pub fn arg_completion_anchor(prefix: &str) -> Option<usize> {
    if let Some((command, _)) = matched_arg_command(prefix) {
        return Some(command.label_offset());
    }
    allowlist_arg_completion_anchor(prefix)
}

/// Whether a completed command still expects something after it.
///
/// What decides whether accepting a completion leaves the bar open for the next
/// word or closes it.
#[must_use]
pub fn slash_completion_has_args(registry: SlashRegistry<'_>, command: &str) -> bool {
    if allowlist_completion_has_args(command) {
        return true;
    }
    if command == "/workspace add" || command == "/workspace remove" {
        return true;
    }
    registry
        .commands()
        .iter()
        .find(|spec| names(spec).any(|name| name == command))
        .is_some_and(|spec| spec.has_args)
}

/// Where a label sits among the argument completions a prefix leaves.
///
/// What keeps the highlighted row on the same argument when the query changes
/// under it.
#[must_use]
pub fn arg_completion_index_for_label(prefix: &str, label: &str) -> Option<usize> {
    if let Some(query) = allowlist_arg_completion_query(prefix) {
        let state = allowlist_arg_completion_state(query);
        return state.matching().position(|full| &full[state.label_offset..] == label);
    }
    let (command, query) = matched_arg_command(prefix)?;
    let offset = command.label_offset();
    matching_args(command.completions(), offset, query).position(|full| &full[offset..] == label)
}

/// How many listed slash commands match a typed prefix.
fn slash_listed_completion_count(registry: SlashRegistry<'_>, prefix: &str) -> usize {
    (0..)
        .take_while(|index| nth_slash_command_completion_match(registry, prefix, *index).is_some())
        .count()
}

/// The whole calls from `completions` whose argument starts with `query`.
fn matching_args(
    completions: &'static [&'static str],
    label_offset: usize,
    query: &str,
) -> impl Iterator<Item = &'static str> {
    let query = Query::new(query);
    let floor = filter_floor(
        completions
            .iter()
            .map(|completion| query.rank(&[Field::name(&completion[label_offset..])])),
    );
    completions.iter().copied().filter(move |completion| {
        query
            .rank(&[Field::name(&completion[label_offset..])])
            .is_some_and(|(tier, _)| tier >= floor)
    })
}

/// Every token that reaches one command.
fn names(spec: &SlashSpec) -> impl Iterator<Item = &'static str> {
    std::iter::once(spec.command).chain(spec.aliases.iter().copied())
}

/// Whether a completed `/allowlist` call still expects something after it.
fn allowlist_completion_has_args(command: &str) -> bool {
    let Some(rest) = command.strip_prefix("/allowlist ") else {
        return false;
    };
    if matches!(rest, "view" | "local" | "user") {
        return true;
    }
    let rest = rest
        .strip_prefix("local ")
        .or_else(|| rest.strip_prefix("user "))
        .unwrap_or(rest);
    matches!(rest, "add" | "remove" | "reset")
        || matches!(
            rest,
            "add command"
                | "add tool"
                | "add url"
                | "add web-fetch-domain"
                | "remove command"
                | "remove tool"
                | "remove url"
                | "remove web-fetch-domain"
        )
}

/// Which side of the allowlist a scoped call is editing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum AllowlistScope {
    /// This workspace only.
    Local,
    /// Every workspace.
    User,
}

impl AllowlistScope {
    /// The call this scope is typed as, with its trailing blank.
    const fn base(self) -> &'static str {
        match self {
            Self::Local => "/allowlist local ",
            Self::User => "/allowlist user ",
        }
    }
}

/// What `/allowlist` completes to at one point in its grammar.
struct AllowlistArgCompletionState<'query> {
    completions: &'static [&'static str],
    label_offset: usize,
    query: &'query str,
}

impl AllowlistArgCompletionState<'_> {
    /// The whole calls this point completes to.
    fn matching(&self) -> impl Iterator<Item = &'static str> {
        matching_args(self.completions, self.label_offset, self.query)
    }
}

macro_rules! allowlist_kinds {
    ($base:literal) => {
        &[
            concat!($base, "command"),
            concat!($base, "tool"),
            concat!($base, "url"),
            concat!($base, "web-fetch-domain"),
        ]
    };
}

macro_rules! allowlist_tools {
    ($base:literal) => {
        &[
            concat!($base, "read_file"),
            concat!($base, "write_file"),
            concat!($base, "edit_file"),
            concat!($base, "list_files"),
            concat!($base, "glob_files"),
            concat!($base, "grep_files"),
            concat!($base, "open_file"),
            concat!($base, "create_folder"),
            concat!($base, "rename_file"),
            concat!($base, "copy_file"),
            concat!($base, "skill"),
            concat!($base, "install_skill"),
            concat!($base, "subagent"),
        ]
    };
}

macro_rules! allowlist_reset_scopes {
    ($base:literal) => {
        &[
            concat!($base, "commands"),
            concat!($base, "tools"),
            concat!($base, "urls"),
            concat!($base, "web-fetch-domains"),
            concat!($base, "all"),
        ]
    };
}

macro_rules! allowlist_scoped_actions {
    ($base:literal) => {
        &[concat!($base, "add"), concat!($base, "remove"), concat!($base, "reset")]
    };
}

/// The state `/allowlist` is in, given everything typed after it.
fn allowlist_arg_completion_state(query: &str) -> AllowlistArgCompletionState<'_> {
    let Some((word, rest)) = split_allowlist_arg_query(query) else {
        return AllowlistArgCompletionState {
            completions: ALLOWLIST_ACTIONS,
            label_offset: "/allowlist ".len(),
            query: query.trim_start_matches(BLANKS),
        };
    };
    if word.eq_ignore_ascii_case("view") {
        return AllowlistArgCompletionState {
            completions: ALLOWLIST_VIEWS,
            label_offset: "/allowlist view ".len(),
            query: rest,
        };
    }
    if word.eq_ignore_ascii_case("local") {
        return scoped_allowlist_arg_completion_state(AllowlistScope::Local, rest);
    }
    if word.eq_ignore_ascii_case("user") {
        return scoped_allowlist_arg_completion_state(AllowlistScope::User, rest);
    }
    if word.eq_ignore_ascii_case("add") {
        if let Some(tool_query) = allowlist_tool_arg_query(rest) {
            return AllowlistArgCompletionState {
                completions: allowlist_tools!("/allowlist add tool "),
                label_offset: "/allowlist add tool ".len(),
                query: tool_query,
            };
        }
        return AllowlistArgCompletionState {
            completions: allowlist_kinds!("/allowlist add "),
            label_offset: "/allowlist add ".len(),
            query: rest,
        };
    }
    if word.eq_ignore_ascii_case("remove") {
        if let Some(tool_query) = allowlist_tool_arg_query(rest) {
            return AllowlistArgCompletionState {
                completions: allowlist_tools!("/allowlist remove tool "),
                label_offset: "/allowlist remove tool ".len(),
                query: tool_query,
            };
        }
        return AllowlistArgCompletionState {
            completions: allowlist_kinds!("/allowlist remove "),
            label_offset: "/allowlist remove ".len(),
            query: rest,
        };
    }
    if word.eq_ignore_ascii_case("reset") {
        return AllowlistArgCompletionState {
            completions: allowlist_reset_scopes!("/allowlist reset "),
            label_offset: "/allowlist reset ".len(),
            query: rest,
        };
    }
    AllowlistArgCompletionState {
        completions: &[],
        label_offset: "/allowlist ".len(),
        query: "",
    }
}

/// The state `/allowlist local` or `/allowlist user` is in.
fn scoped_allowlist_arg_completion_state(scope: AllowlistScope, query: &str) -> AllowlistArgCompletionState<'_> {
    let base = scope.base();
    let Some((word, rest)) = split_allowlist_arg_query(query) else {
        return AllowlistArgCompletionState {
            completions: match scope {
                AllowlistScope::Local => allowlist_scoped_actions!("/allowlist local "),
                AllowlistScope::User => allowlist_scoped_actions!("/allowlist user "),
            },
            label_offset: base.len(),
            query: query.trim_start_matches(BLANKS),
        };
    };
    if word.eq_ignore_ascii_case("add") {
        if let Some(tool_query) = allowlist_tool_arg_query(rest) {
            return AllowlistArgCompletionState {
                completions: match scope {
                    AllowlistScope::Local => allowlist_tools!("/allowlist local add tool "),
                    AllowlistScope::User => allowlist_tools!("/allowlist user add tool "),
                },
                label_offset: base.len() + "add tool ".len(),
                query: tool_query,
            };
        }
        return AllowlistArgCompletionState {
            completions: match scope {
                AllowlistScope::Local => allowlist_kinds!("/allowlist local add "),
                AllowlistScope::User => allowlist_kinds!("/allowlist user add "),
            },
            label_offset: base.len() + "add ".len(),
            query: rest,
        };
    }
    if word.eq_ignore_ascii_case("remove") {
        if let Some(tool_query) = allowlist_tool_arg_query(rest) {
            return AllowlistArgCompletionState {
                completions: match scope {
                    AllowlistScope::Local => allowlist_tools!("/allowlist local remove tool "),
                    AllowlistScope::User => allowlist_tools!("/allowlist user remove tool "),
                },
                label_offset: base.len() + "remove tool ".len(),
                query: tool_query,
            };
        }
        return AllowlistArgCompletionState {
            completions: match scope {
                AllowlistScope::Local => allowlist_kinds!("/allowlist local remove "),
                AllowlistScope::User => allowlist_kinds!("/allowlist user remove "),
            },
            label_offset: base.len() + "remove ".len(),
            query: rest,
        };
    }
    if word.eq_ignore_ascii_case("reset") {
        return AllowlistArgCompletionState {
            completions: match scope {
                AllowlistScope::Local => allowlist_reset_scopes!("/allowlist local reset "),
                AllowlistScope::User => allowlist_reset_scopes!("/allowlist user reset "),
            },
            label_offset: base.len() + "reset ".len(),
            query: rest,
        };
    }
    AllowlistArgCompletionState {
        completions: &[],
        label_offset: base.len(),
        query: "",
    }
}

/// Where the argument begins in an `/allowlist` call.
fn allowlist_arg_completion_anchor(prefix: &str) -> Option<usize> {
    let query = allowlist_arg_completion_query(prefix)?;
    let Some((word, rest)) = split_allowlist_arg_query(query) else {
        return Some("/allowlist ".len());
    };
    if word.eq_ignore_ascii_case("view") {
        return Some("/allowlist view ".len());
    }
    if word.eq_ignore_ascii_case("local") {
        return Some(scoped_allowlist_arg_completion_anchor(AllowlistScope::Local, rest));
    }
    if word.eq_ignore_ascii_case("user") {
        return Some(scoped_allowlist_arg_completion_anchor(AllowlistScope::User, rest));
    }
    if word.eq_ignore_ascii_case("add") {
        return Some(if allowlist_tool_arg_query(rest).is_some() {
            "/allowlist add tool ".len()
        } else {
            "/allowlist add ".len()
        });
    }
    if word.eq_ignore_ascii_case("remove") {
        return Some(if allowlist_tool_arg_query(rest).is_some() {
            "/allowlist remove tool ".len()
        } else {
            "/allowlist remove ".len()
        });
    }
    if word.eq_ignore_ascii_case("reset") {
        return Some("/allowlist reset ".len());
    }
    Some("/allowlist ".len())
}

/// Where the argument begins in a scoped `/allowlist` call.
fn scoped_allowlist_arg_completion_anchor(scope: AllowlistScope, query: &str) -> usize {
    let base = scope.base().len();
    let Some((word, rest)) = split_allowlist_arg_query(query) else {
        return base;
    };
    if word.eq_ignore_ascii_case("add") {
        return base
            + if allowlist_tool_arg_query(rest).is_some() {
                "add tool ".len()
            } else {
                "add ".len()
            };
    }
    if word.eq_ignore_ascii_case("remove") {
        return base
            + if allowlist_tool_arg_query(rest).is_some() {
                "remove tool ".len()
            } else {
                "remove ".len()
            };
    }
    if word.eq_ignore_ascii_case("reset") {
        return base + "reset ".len();
    }
    base
}

/// Everything after `tool` in an `add` or `remove` argument.
fn allowlist_tool_arg_query(query: &str) -> Option<&str> {
    let (word, rest) = split_allowlist_arg_query(query)?;
    word.eq_ignore_ascii_case("tool").then_some(rest)
}

/// The first word of an argument and everything after it.
///
/// `None` when nothing follows the first word, which is the difference between
/// still typing a word and having finished one.
fn split_allowlist_arg_query(query: &str) -> Option<(&str, &str)> {
    let trimmed = query.trim_start_matches(BLANKS);
    let boundary = trimmed.find(BLANKS)?;
    Some((&trimmed[..boundary], trimmed[boundary + 1..].trim_start_matches(BLANKS)))
}

#[cfg(test)]
mod tests;
