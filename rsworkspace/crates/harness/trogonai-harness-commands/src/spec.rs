//! What a command is called and what it says about itself.

use trogonai_harness_text::menu_query::{Field, Query, Tier};
use trogonai_harness_text::{invokes, invokes_with_arguments};

mod constants;
pub use constants::MCP_AUTH_USAGE;
use constants::SLASH_COMPLETION_MATCH_RANK_COUNT;

/// A command reachable from the shell, before any session exists.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum TopLevelKind {
    /// `trogonai-agent help`.
    Help,
    /// `trogonai-agent config`.
    Config,
    /// `trogonai-agent child-output`.
    ChildOutput,
    /// `trogonai-agent completion`.
    Completion,
    /// `trogonai-agent ask`.
    Ask,
    /// `trogonai-agent acp`.
    Acp,
    /// `trogonai-agent pr`.
    Pr,
    /// `trogonai-agent issue`.
    Issue,
    /// `trogonai-agent login`.
    Login,
    /// `trogonai-agent logout`.
    Logout,
    /// `trogonai-agent setup`.
    Setup,
    /// `trogonai-agent status`.
    Status,
    /// `trogonai-agent permissions`.
    Permissions,
    /// `trogonai-agent models`.
    Models,

    /// `trogonai-agent provider`.
    Provider,
    /// `trogonai-agent mcp`.
    Mcp,
    /// `trogonai-agent lsp`.
    Lsp,
    /// `trogonai-agent doctor`.
    Doctor,
    /// `trogonai-agent lint`.
    Lint,
    /// `trogonai-agent teams`.
    Teams,
    /// `trogonai-agent session`.
    Session,
    /// `trogonai-agent sessions`.
    Sessions,
    /// `trogonai resume`.
    Resume,
    /// `trogonai-agent credits`.
    Credits,
    /// `trogonai-agent usage`.
    Usage,
    /// `trogonai-agent upgrade`.
    Upgrade,
    /// `trogonai-agent replay`.
    Replay,
    /// `trogonai-agent workspace`.
    Workspace,
}

/// A command reachable from a line typed inside a session.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum SlashKind {
    /// Leave the session.
    Queue,
    /// Leave trogonai.
    Quit,
    /// Clear the screen and start over, keeping background work.
    ClearScreen,
    /// Start a fresh session.
    NewSession,
    /// Reset the current session's context.
    ResetSession,
    /// Resume a saved session.
    ResumeSession,
    /// Give the current session a title.
    RenameSession,
    /// Start a new session from an earlier prompt of this one.
    ForkSession,
    /// Show the slash commands.
    Help,
    /// Sign in.
    Login,
    /// Sign out.
    Logout,
    /// Configure gateway access.
    Setup,
    /// Show runtime configuration.
    Status,
    /// Attach an image by path.
    Image,
    /// Manage pending image attachments.
    Images,
    /// Choose a model.
    Model,
    /// Browse models.
    Models,
    /// Choose the current model reasoning depth.
    Effort,
    /// Choose what the runtime may do.
    Permissions,
    /// Manage trusted commands, tools, and URLs.
    Allowlist,
    /// Show token and turn statistics.
    Stats,
    /// Show local tokens, models, and spend.
    Usage,
    /// Undo the latest tracked file operation.
    Undo,
    /// Manage MCP servers.
    Mcp,
    /// Browse and manage skills.
    Skills,
    /// Copy the last assistant response.
    Copy,
    /// Open the feedback form.
    Feedback,
    /// Copy a private diagnostic trace.
    Trace,
    /// Compact older turns.
    Compact,
    /// Browse and update settings.
    Settings,
    /// Show alias availability.
    Alias,
    /// Show the gateway credit balance.
    Credits,
    /// Attach an image from the clipboard.
    Paste,
    /// Toggle Fast mode.
    Fast,
    /// Choose input and transcript presentation.
    Appearance,
    /// Choose command sandbox behavior.
    Sandbox,
    /// Toggle status line segments.
    Statusline,
    /// Toggle notification sounds.
    Notifications,
    /// Reload the shell startup files commands run under.
    Shell,
    /// Manage additional workspace directories.
    Workspace,
    /// Show the version.
    Version,
}

/// One documented flag of a top-level command.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct OptionDoc {
    /// How the flag is written, including any placeholder for its value.
    pub flag: &'static str,
    /// What the flag does, in one line.
    pub description: &'static str,
}

impl OptionDoc {
    /// Documents a flag.
    #[must_use]
    pub const fn new(flag: &'static str, description: &'static str) -> Self {
        Self { flag, description }
    }
}

/// Everything the shell knows about one top-level command.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TopLevelSpec {
    /// What the code branches on.
    pub kind: TopLevelKind,
    /// The token a person types.
    pub token: &'static str,
    /// Other tokens that reach the same command.
    pub aliases: &'static [&'static str],
    /// The full call, placeholders and all, as the help page shows it.
    pub usage: &'static str,
    /// What the command does, in one line.
    pub summary: &'static str,
    /// The flags this command documents for itself.
    pub options: &'static [OptionDoc],
    /// Further lines shown under the command's own help page.
    pub details: &'static [&'static str],
    /// Whether the overview page leaves this command out.
    pub hidden_from_top_level_help: bool,
}

impl TopLevelSpec {
    /// Names a command that takes no flags and hides nothing.
    #[must_use]
    pub const fn new(kind: TopLevelKind, token: &'static str, usage: &'static str, summary: &'static str) -> Self {
        Self {
            kind,
            token,
            aliases: &[],
            usage,
            summary,
            options: &[],
            details: &[],
            hidden_from_top_level_help: false,
        }
    }

    /// Adds the other tokens that reach this command.
    #[must_use]
    pub const fn with_aliases(mut self, aliases: &'static [&'static str]) -> Self {
        self.aliases = aliases;
        self
    }

    /// Adds the flags this command documents.
    #[must_use]
    pub const fn with_options(mut self, options: &'static [OptionDoc]) -> Self {
        self.options = options;
        self
    }

    /// Adds the lines shown under this command's own help page.
    #[must_use]
    pub const fn with_details(mut self, details: &'static [&'static str]) -> Self {
        self.details = details;
        self
    }

    /// Keeps this command off the overview page.
    #[must_use]
    pub const fn hidden_from_top_level_help(mut self) -> Self {
        self.hidden_from_top_level_help = true;
        self
    }
}

/// Where a help line's one-line summary comes from.
///
/// A line either stands for a command, and takes that command's summary and its hidden-ness
/// with it, or it stands for a subcommand that has no spec of its own and carries its summary
/// itself.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HelpEntrySummary {
    /// Taken from the named command, which also decides whether the line shows.
    Command(TopLevelKind),
    /// Written for this line alone.
    Line(&'static str),
}

/// One line of the command overview.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TopLevelHelpEntry {
    /// The call as the overview shows it, in the left column.
    pub usage: &'static str,
    /// What fills the right column.
    pub summary: HelpEntrySummary,
}

impl TopLevelHelpEntry {
    /// A line standing for a command, summarized by that command's own spec.
    #[must_use]
    pub const fn command(kind: TopLevelKind, usage: &'static str) -> Self {
        Self {
            usage,
            summary: HelpEntrySummary::Command(kind),
        }
    }

    /// A line for a subcommand that has no spec of its own.
    #[must_use]
    pub const fn line(usage: &'static str, summary: &'static str) -> Self {
        Self {
            usage,
            summary: HelpEntrySummary::Line(summary),
        }
    }

    /// The command this line stands for, if it stands for one.
    #[must_use]
    pub const fn kind(&self) -> Option<TopLevelKind> {
        match self.summary {
            HelpEntrySummary::Command(kind) => Some(kind),
            HelpEntrySummary::Line(_) => None,
        }
    }
}

/// Lines shown together, with a blank line between one group and the next.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TopLevelHelpGroup {
    /// The lines, in the order they are shown.
    pub entries: &'static [TopLevelHelpEntry],
}

impl TopLevelHelpGroup {
    /// Groups lines.
    #[must_use]
    pub const fn new(entries: &'static [TopLevelHelpEntry]) -> Self {
        Self { entries }
    }
}

/// A flag that belongs to the runtime itself rather than to one command.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TopLevelFlag {
    /// How the flag is written, including any placeholder for its value.
    pub usage: &'static str,
    /// What the flag does, in one line.
    pub description: &'static str,
}

impl TopLevelFlag {
    /// Documents a flag.
    #[must_use]
    pub const fn new(usage: &'static str, description: &'static str) -> Self {
        Self { usage, description }
    }
}

/// A call worth showing verbatim on the overview page.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TopLevelExample {
    /// The call, exactly as it would be typed.
    pub command: &'static str,
    /// What the call is for.
    pub description: &'static str,
}

impl TopLevelExample {
    /// Documents an example call.
    #[must_use]
    pub const fn new(command: &'static str, description: &'static str) -> Self {
        Self { command, description }
    }
}

/// A pointer off the overview page: a document, a repository, a support address.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TopLevelResource {
    /// What the pointer is called.
    pub label: &'static str,
    /// Where it points.
    pub value: &'static str,
    /// Whether the value is a link, and so underlined when styled.
    pub link: bool,
}

impl TopLevelResource {
    /// A pointer whose value is plain text.
    #[must_use]
    pub const fn new(label: &'static str, value: &'static str) -> Self {
        Self {
            label,
            value,
            link: false,
        }
    }

    /// A pointer whose value is a link.
    #[must_use]
    pub const fn link(label: &'static str, value: &'static str) -> Self {
        Self {
            label,
            value,
            link: true,
        }
    }
}

/// Every top-level command, and the prose the overview page is made of.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TopLevelRegistry {
    /// The commands, in no particular order.
    pub specs: &'static [TopLevelSpec],
    /// What the runtime is, in one line, under the banner.
    pub description: &'static str,
    /// What happens when the runtime is run with no command at all.
    pub interactive_hint: &'static str,
    /// The overview's command lines, grouped.
    pub help_groups: &'static [TopLevelHelpGroup],
    /// The flags that belong to the runtime rather than to one command.
    pub flags: &'static [TopLevelFlag],
    /// Calls worth showing verbatim.
    pub examples: &'static [TopLevelExample],
    /// Closing lines under the examples.
    pub notes: &'static [&'static str],
    /// Pointers off the page.
    pub resources: &'static [TopLevelResource],
}

impl TopLevelRegistry {
    /// The spec for one command, or `None` when this registry has no such command.
    #[must_use]
    pub fn spec(self, kind: TopLevelKind) -> Option<&'static TopLevelSpec> {
        self.specs.iter().find(|spec| spec.kind == kind)
    }

    /// The full call for one command, placeholders and all.
    #[must_use]
    pub fn usage(self, kind: TopLevelKind) -> Option<&'static str> {
        self.spec(kind).map(|spec| spec.usage)
    }

    /// Whether a typed token invokes one particular command.
    #[must_use]
    pub fn matches(self, token: &str, kind: TopLevelKind) -> bool {
        self.spec(kind)
            .is_some_and(|spec| invokes_any(token, spec.token, spec.aliases))
    }

    /// Which command a typed token invokes, if any.
    #[must_use]
    pub fn kind_from_token(self, token: &str) -> Option<TopLevelKind> {
        self.specs
            .iter()
            .find(|spec| invokes_any(token, spec.token, spec.aliases))
            .map(|spec| spec.kind)
    }
}

/// The heading a slash command is filed under in the help catalog.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum SlashPresentationCategory {
    /// Commands with no better home.
    General,
    /// Starting, resuming, and reshaping a session.
    Session,
    /// Signing in and paying.
    Account,
    /// Choosing what answers.
    Model,
    /// How the terminal looks.
    Appearance,
    /// What the runtime is allowed to do.
    Security,
    /// Which directories are in play.
    Workspace,
    /// Images and the clipboard.
    Media,
    /// Work that runs on its own.
    Agents,
    /// MCP servers, skills, aliases.
    Extensions,
    /// The runtime itself.
    Product,
}

impl SlashPresentationCategory {
    /// Every category, in the order the catalog shows them.
    pub const ALL: [Self; 11] = [
        Self::General,
        Self::Session,
        Self::Account,
        Self::Model,
        Self::Appearance,
        Self::Security,
        Self::Workspace,
        Self::Media,
        Self::Agents,
        Self::Extensions,
        Self::Product,
    ];

    /// The heading as it is shown.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::General => "General",
            Self::Session => "Session",
            Self::Account => "Account",
            Self::Model => "Model",
            Self::Appearance => "Appearance",
            Self::Security => "Security",
            Self::Workspace => "Workspace",
            Self::Media => "Media",
            Self::Agents => "Agents",
            Self::Extensions => "Extensions",
            Self::Product => "Product",
        }
    }
}

/// What a slash command shows of itself when it is listed.
///
/// They are one thing: a command is either listed, with all three, or it is a subcommand nobody
/// browses to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SlashCatalogEntry {
    /// The call as `/help` shows it, placeholders and aliases included.
    pub help_entry: &'static str,
    /// What the command does, in one line, under the completion bar.
    pub completion_description: &'static str,
    /// The heading this command is filed under.
    pub category: SlashPresentationCategory,
}

impl SlashCatalogEntry {
    /// Lists a command.
    #[must_use]
    pub const fn new(
        help_entry: &'static str,
        completion_description: &'static str,
        category: SlashPresentationCategory,
    ) -> Self {
        Self {
            help_entry,
            completion_description,
            category,
        }
    }
}

/// Everything a session knows about one slash command.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SlashSpec {
    /// What the code branches on.
    pub kind: SlashKind,
    /// The token a person types, leading slash included.
    pub command: &'static str,
    /// Other tokens that reach the same command.
    pub aliases: &'static [&'static str],
    /// Whether completion offers the aliases as well as the command.
    pub show_aliases_in_completion: bool,
    /// What the command shows of itself when listed, if it is listed at all.
    pub catalog: Option<SlashCatalogEntry>,
    /// Whether the command appears in the short welcome line.
    pub show_in_welcome: bool,
    /// Whether text after the command is arguments rather than a longer command.
    pub has_args: bool,
    /// Whether the rest of the line is handed to the command as written.
    pub accepts_payload: bool,
    /// Whether running the command needs a signed-in account.
    pub requires_prompt_credential: bool,
}

impl SlashSpec {
    /// Names a command that is not listed and takes nothing after its token.
    #[must_use]
    pub const fn new(kind: SlashKind, command: &'static str) -> Self {
        Self {
            kind,
            command,
            aliases: &[],
            show_aliases_in_completion: true,
            catalog: None,
            show_in_welcome: false,
            has_args: false,
            accepts_payload: false,
            requires_prompt_credential: false,
        }
    }

    /// Adds the other tokens that reach this command.
    #[must_use]
    pub const fn with_aliases(mut self, aliases: &'static [&'static str]) -> Self {
        self.aliases = aliases;
        self
    }

    /// Keeps the aliases out of the completion list.
    #[must_use]
    pub const fn hiding_aliases_in_completion(mut self) -> Self {
        self.show_aliases_in_completion = false;
        self
    }

    /// Lists the command in `/help` and in the completion bar.
    #[must_use]
    pub const fn listed(mut self, entry: SlashCatalogEntry) -> Self {
        self.catalog = Some(entry);
        self
    }

    /// Shows the command on the welcome line.
    #[must_use]
    pub const fn shown_in_welcome(mut self) -> Self {
        self.show_in_welcome = true;
        self
    }

    /// Declares that text after the token is arguments.
    #[must_use]
    pub const fn with_args(mut self) -> Self {
        self.has_args = true;
        self
    }

    /// Declares that the rest of the line reaches the command as written.
    #[must_use]
    pub const fn accepting_payload(mut self) -> Self {
        self.accepts_payload = true;
        self
    }

    /// Declares that the command needs a signed-in account.
    #[must_use]
    pub const fn requiring_prompt_credential(mut self) -> Self {
        self.requires_prompt_credential = true;
        self
    }

    /// The token completion offers for this command against `prefix`.
    ///
    /// Among the command and the aliases it shows, the best-ranked match wins:
    /// exact, then prefix, then a substring after the leading slash.
    #[must_use]
    pub fn matched_completion_command(&self, prefix: &str) -> Option<&'static str> {
        best_completion_command_match(self, prefix).map(|matched| matched.command)
    }
}

/// How closely one token matches a typed completion prefix.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct SlashCompletionCommandMatch {
    /// The token that matched.
    pub command: &'static str,
    /// Strongest shared menu tier first.
    pub rank: usize,
}

/// A listed command together with the token completion would insert.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct SlashCompletionMatch<'specs> {
    /// The command that matched.
    pub spec: &'specs SlashSpec,
    /// The token completion would offer.
    pub command: &'static str,
}

/// Ranks one token against a typed prefix, if it matches at all.
#[must_use]
pub(crate) fn completion_command_match_rank(command: &str, prefix: &str) -> Option<usize> {
    Query::new(prefix)
        .rank(&[Field::name(command)])
        .map(|(tier, _)| match tier {
            Tier::Exact => 0,
            Tier::Prefix => 1,
            Tier::Substring => 2,
            Tier::Words => 3,
            Tier::Fuzzy => 4,
        })
}

/// The best-ranked token this command offers for `prefix`.
#[must_use]
pub(crate) fn best_completion_command_match(spec: &SlashSpec, prefix: &str) -> Option<SlashCompletionCommandMatch> {
    let mut best = completion_command_match_rank(spec.command, prefix).map(|rank| SlashCompletionCommandMatch {
        command: spec.command,
        rank,
    });

    if spec.show_aliases_in_completion {
        for alias in spec.aliases {
            let Some(rank) = completion_command_match_rank(alias, prefix) else {
                continue;
            };
            if best.as_ref().is_none_or(|current| rank < current.rank) {
                best = Some(SlashCompletionCommandMatch { command: alias, rank });
            }
        }
    }

    best
}

/// The nth slash completion in rank order, then registry order.
#[must_use]
pub(crate) fn nth_slash_command_completion_match<'specs>(
    registry: SlashRegistry<'specs>,
    prefix: &str,
    n: usize,
) -> Option<SlashCompletionMatch<'specs>> {
    let mut index = 0;
    for rank in 0..SLASH_COMPLETION_MATCH_RANK_COUNT {
        for spec in registry.commands() {
            if spec.catalog.is_none() {
                continue;
            }
            let Some(matched) = best_completion_command_match(spec, prefix) else {
                continue;
            };
            if matched.rank != rank {
                continue;
            }
            if index == n {
                return Some(SlashCompletionMatch {
                    spec,
                    command: matched.command,
                });
            }
            index += 1;
        }
    }
    None
}

/// A command found by the token that reached it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CommandMatch<'specs> {
    /// The command.
    pub command: &'specs SlashSpec,
    /// The token that matched, which may be the command or one of its aliases.
    pub token: &'static str,
}

/// Every slash command a session answers to.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct SlashRegistry<'specs> {
    commands: &'specs [SlashSpec],
}

impl<'specs> SlashRegistry<'specs> {
    /// A registry over a list of commands.
    #[must_use]
    pub const fn new(commands: &'specs [SlashSpec]) -> Self {
        Self { commands }
    }

    /// The commands, in the order they were registered.
    #[must_use]
    pub const fn commands(self) -> &'specs [SlashSpec] {
        self.commands
    }

    /// The command a typed line invokes, if any.
    #[must_use]
    pub fn lookup(self, command: &str) -> Option<&'specs SlashSpec> {
        self.match_exact(command).map(|matched| matched.command)
    }

    /// The command a typed line invokes, together with the token that reached it.
    #[must_use]
    pub fn match_exact(self, command: &str) -> Option<CommandMatch<'specs>> {
        for entry in self.commands {
            if invokes(command, entry.command) {
                return Some(CommandMatch {
                    command: entry,
                    token: entry.command,
                });
            }
            for alias in entry.aliases {
                if invokes(command, alias) {
                    return Some(CommandMatch {
                        command: entry,
                        token: alias,
                    });
                }
            }
        }
        None
    }

    /// The spec for one command, or `None` when this registry has no such command.
    #[must_use]
    pub fn spec(self, kind: SlashKind) -> Option<&'specs SlashSpec> {
        self.commands.iter().find(|spec| spec.kind == kind)
    }

    /// Whether a typed line invokes one particular command exactly.
    #[must_use]
    pub fn matches_exact(self, command: &str, kind: SlashKind) -> bool {
        self.match_exact(command)
            .is_some_and(|matched| matched.command.kind == kind)
    }

    /// The token of one particular command that a typed line begins with.
    ///
    /// Its one caller already holds the kind.
    #[must_use]
    pub fn matched_prefix(self, command: &str, kind: SlashKind) -> Option<&'static str> {
        let candidate = self.spec(kind)?;
        if invokes_with_arguments(command, candidate.command) {
            return Some(candidate.command);
        }
        candidate
            .aliases
            .iter()
            .copied()
            .find(|alias| invokes_with_arguments(command, alias))
    }
}

/// The commands a nested chat keeps, drawn from the session's own registry.
///
/// A nested chat is not a session: it cannot start, save, or resume one, so it
/// keeps only the three commands that mean the same thing inside it as outside.
#[must_use]
pub fn child_chat_slash_commands(registry: SlashRegistry<'_>) -> Vec<SlashSpec> {
    registry
        .commands()
        .iter()
        .filter(|spec| matches!(spec.kind, SlashKind::Quit | SlashKind::Models | SlashKind::Skills))
        .copied()
        .collect()
}

/// Whether a typed token is a command's own token or one of its aliases.
fn invokes_any(input: &str, primary: &str, aliases: &[&str]) -> bool {
    invokes(input, primary) || aliases.iter().any(|alias| invokes(input, alias))
}

#[cfg(test)]
mod tests;
