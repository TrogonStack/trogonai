//! The commands the runtime actually ships.

use crate::spec::{
    OptionDoc, SlashCatalogEntry, SlashKind, SlashPresentationCategory, SlashRegistry, SlashSpec, TopLevelExample,
    TopLevelFlag, TopLevelHelpEntry, TopLevelHelpGroup, TopLevelKind, TopLevelRegistry, TopLevelResource, TopLevelSpec,
};

mod constants;
pub use constants::JSON_OPTION;

/// Every top-level command the runtime answers to.
pub static TOP_LEVEL_SPECS: [TopLevelSpec; 28] = [
    TopLevelSpec::new(TopLevelKind::Help, "help", "help", "Show this help")
        .with_aliases(&["--help", "-h"]),
    TopLevelSpec::new(
        TopLevelKind::Ask,
        "ask",
        "ask [options] [--] <prompt>",
        "Run one noninteractive request",
    )
    // Every flag `ask` parses is listed here; a test in the cli crate fails
    // when one is missing.
    .with_options(&[
        OptionDoc::new("--config <KEY=VALUE>", "Set a validated preference for this run; repeatable"),
        OptionDoc::new("--provider <name>", "Select a provider for this run"),
        OptionDoc::new("--model <id>", "Select a model for this run"),
        OptionDoc::new("--effort <level>", "Select reasoning effort for this run"),
        OptionDoc::new("--fast", "Enable fast mode for this run"),
        OptionDoc::new("--no-fast", "Disable fast mode for this run"),
        OptionDoc::new("--provider-order <a,b>", "Ask the gateway to try these providers first, in this order"),
        OptionDoc::new("--provider-strict", "Use only the providers in --provider-order"),
        OptionDoc::new("--no-provider-strict", "Let the gateway fall back to other providers"),
        OptionDoc::new("--permission-mode <mode>", "Use ask, auto, or full-access for this run"),
        OptionDoc::new("--full-access", "Alias for --permission-mode full-access"),
        OptionDoc::new("--auto", "Automatically review unresolved permission requests"),
        OptionDoc::new("--yolo", "Disable permission checks and command sandboxing"),
        OptionDoc::new("--allow PERMISSION[:PATTERN]", "Allow a permission for this run; repeatable"),
        OptionDoc::new("--deny PERMISSION[:PATTERN]", "Deny a permission for this run; repeatable"),
        OptionDoc::new("--permissions-file PATH", "Read allow and deny rules for this run from a JSON file"),
        OptionDoc::new(
            "--prompt-permissions",
            "Let JSON and --quiet runs ask for permission when stdin is a terminal",
        ),
        OptionDoc::new("--tools <all|only:name,...|+name,-name>", "Offer every tool, only named tools, or adjust the default set"),
        OptionDoc::new(
            "--timeout SECS",
            "Stop a shell command after SECS when the command sets no timeout of its own",
        ),
        OptionDoc::new("--max-duration SECS", "Cancel the whole run after SECS; exits 124"),
        OptionDoc::new("--system <text>", "Replace the system prompt for this run"),
        OptionDoc::new("--image PATH", "Attach an image file; repeat for multiple images"),
        OptionDoc::new(
            "--contract PATH",
            "Hold the run to the task contract in PATH; exits 7 when it is not met",
        ),
        OptionDoc::new("--ultrafast", "Opt in to supported OpenAI Gateway premium processing at 6x standard rates when served"),
        OptionDoc::new("--no-ultrafast", "Disable premium processing for this process"),
        JSON_OPTION,
        OptionDoc::new(
            "--output-format <format>",
            "Write text, one json result, or stream-json events then the result",
        ),
        OptionDoc::new("--quiet", "Print the answer without progress notices"),
        OptionDoc::new(
            "--no-save",
            "Do not save the session; incompatible with --resume and --resume-id",
        ),
        OptionDoc::new("--no-color", "Render TTY output without colors or hyperlinks"),
        OptionDoc::new("--no-skills", "Disable local skill discovery, loading, and installation tools"),
        OptionDoc::new("--resume <last|id>", "Continue the last session or a session by id"),
        OptionDoc::new("--resume-id <id>", "Continue a session by exact id"),
        OptionDoc::new(
            "--continue-recovery",
            "Resume the paused model response in the selected session",
        ),
        OptionDoc::new("--", "Treat every following argument as prompt text"),
    ])
    .with_details(&[
        "The prompt may be passed as arguments or piped on stdin when no prompt args are given.",
        "TTY stdout uses the Minimal transcript presentation; redirected stdout emits raw assistant Markdown.",
        "Operational progress and diagnostics are written to stderr. JSON output keeps raw Markdown in `output`.",
    ]),
    TopLevelSpec::new(
        TopLevelKind::Acp,
        "acp",
        "acp [--model <id>] [--log-file <path>]",
        "Start an ACP server over stdio",
    )
    .with_options(&[
        OptionDoc::new("--config <KEY=VALUE>", "Set a safe preference for this run; repeatable"),
        OptionDoc::new("--provider <name>", "Select a provider for this run"),
        OptionDoc::new("--permission-mode <mode>", "Use ask, auto, or full-access for this run"),
        OptionDoc::new("--full-access", "Alias for --permission-mode full-access"),
        OptionDoc::new("--model <id>", "Override the default model"),
        OptionDoc::new("--log-file <path>", "Write ACP logs to a file"),
    ]),
    TopLevelSpec::new(
        TopLevelKind::Pr,
        "pr",
        "pr [--auto] [--create] [context]",
        "Draft or publish a pull request",
    )
    .with_options(&[
        OptionDoc::new("--auto", "Automatically review unresolved permission requests"),
        OptionDoc::new("--create", "Publish the drafted pull request via the GitHub CLI"),
    ])
    .with_details(&[
        "Must run inside a git repository. Without --create, the drafted PR is printed only.",
    ]),
    TopLevelSpec::new(
        TopLevelKind::Issue,
        "issue",
        "issue [--auto] [--create] [context]",
        "Draft or publish a GitHub issue",
    )
    .with_options(&[
        OptionDoc::new("--auto", "Automatically review unresolved permission requests"),
        OptionDoc::new("--create", "Publish the drafted issue via the GitHub CLI"),
    ]),
    TopLevelSpec::new(TopLevelKind::Config, "config", "config [list|get KEY|set KEY VALUE|unset KEY|schema] [--json]", "Inspect and change safe configuration preferences")
        .with_options(&[JSON_OPTION, OptionDoc::new("--global", "Read or change profile-wide preferences"), OptionDoc::new("--project", "Read committed project settings"), OptionDoc::new("--workspace", "Read profile settings for the current workspace")]),
    TopLevelSpec::new(TopLevelKind::ChildOutput, "child-output", "child-output <capture|review|apply> [options]", "Capture, review and explicitly apply retained child workspace output")
        .with_options(&[JSON_OPTION, OptionDoc::new("--registry DIR", "Use an existing private evidence directory"), OptionDoc::new("--id ID", "Select a retained output identity")])
        .with_details(&["Capture runs an explicitly selected validation program with a cleared environment. Review never applies changes. Apply requires a complete terminal review and fresh operator confirmation."]),
    TopLevelSpec::new(TopLevelKind::Completion, "completion", "completion <bash|zsh|fish>", "Print offline shell completion"),
    TopLevelSpec::new(TopLevelKind::Login, "login", "login", "Sign in with Vercel"),
    TopLevelSpec::new(
        TopLevelKind::Logout,
        "logout",
        "logout",
        "Sign out of the current Vercel session",
    ),
    TopLevelSpec::new(
        TopLevelKind::Setup,
        "setup",
        "setup [provider]",
        "Save an API key for the AI Gateway, or for a named provider",
    ),
    TopLevelSpec::new(
        TopLevelKind::Status,
        "status",
        "status [--json]",
        "Show configuration and runtime information",
    )
    .with_options(&[JSON_OPTION]),
    TopLevelSpec::new(
        TopLevelKind::Permissions,
        "permissions",
        "permissions [--json]",
        "Show the permission mode and rules",
    )
    .with_options(&[JSON_OPTION])
    .with_details(&[
        "Modes:",
        "  ask    Prompt before sensitive tool calls",
        "  auto   Apply rules, then review unresolved sensitive tool calls (default)",
        "  yolo   Disable trogonai-agent permissions and sandboxing",
        "",
        "Change the mode from the interactive shell with `/permissions [ask|auto|yolo|reset]`,",
        "and manage persistent allow rules with `/allowlist`.",
    ]),
    TopLevelSpec::new(
        TopLevelKind::Models,
        "models",
        "models [--json]",
        "List available models",
    )
    .with_options(&[JSON_OPTION]),
    TopLevelSpec::new(
        TopLevelKind::Provider,
        "provider",
        "provider <name> [<model>]",
        "Select the active provider",
    )
    .with_details(&[
        "Providers: gateway, codex, grok, or a configured provider name.",
        "A configured provider may be given the model to use with it.",
    ]),
    TopLevelSpec::new(
        TopLevelKind::Mcp,
        "mcp",
        "mcp <command> ...",
        "Manage MCP servers without opening the interactive shell",
    )
    .with_details(&[
        "Commands:",
        "  trogonai-agent mcp add NAME COMMAND [ARGS...]",
        "  trogonai-agent mcp add --transport http NAME URL",
        "  trogonai-agent mcp auth NAME",
        "  trogonai-agent mcp list [--connect]",
        "  trogonai-agent mcp logout NAME",
        "  trogonai-agent mcp path",
        "  trogonai-agent mcp remove NAME",
        "  trogonai-agent mcp trust approve|reject NAME",
        "  trogonai-agent mcp trust approve-all|reset",
        "",
        "By default, list reads configuration without opening MCP transports.",
        "Use --connect to connect and discover servers before rendering health.",
    ]),
    TopLevelSpec::new(
        TopLevelKind::Lsp,
        "lsp",
        "lsp <command> ...",
        "Approve the language servers a workspace configures",
    )
    .with_details(&[
        "Commands:",
        "  trogonai-agent lsp list",
        "  trogonai-agent lsp approve NAME",
        "  trogonai-agent lsp reject NAME",
        "  trogonai-agent lsp forget NAME",
        "",
        "A project's .trogonai-agent.json may name language servers; none is started",
        "until you approve it here. An approval is for that exact command, arguments",
        "and environment, so a changed command must be approved again.",
    ]),
    TopLevelSpec::new(
        TopLevelKind::Doctor,
        "doctor",
        "doctor [--json]",
        "Run local health and preflight checks",
    )
    .with_options(&[JSON_OPTION]),
    TopLevelSpec::new(
        TopLevelKind::Lint,
        "lint",
        "lint [PATH...] [--json]",
        "Check instruction and skill files against the workspace",
    )
    .with_options(&[JSON_OPTION])
    .with_details(&[
        "With no PATH, checks every AGENTS.md and CLAUDE.md in the workspace and",
        "every workspace skill. Reports links and paths that no longer exist, mise",
        "tasks, package scripts and cargo packages that are not defined, package",
        "manager instructions the lockfiles contradict, and instruction files too",
        "long to load whole. Exits non-zero when there is an error.",
    ]),
    TopLevelSpec::new(
        TopLevelKind::Teams,
        "teams",
        "teams",
        "Choose the Vercel team used by AI Gateway",
    ),
    TopLevelSpec::new(
        TopLevelKind::Session,
        "session",
        "session <last|id>|--id <id> [--json] | session migrate <id>|--id <id> [--allow-large] [--json] | session recover <id>|--id <id> [--json]",
        "Inspect one saved session",
    )
    .with_options(&[
        OptionDoc::new("last", "Inspect the current workspace session"),
        OptionDoc::new("--id <id>", "Inspect a saved session by exact id"),
        OptionDoc::new("migrate <id>", "Migrate a saved session to the current format"),
        OptionDoc::new("recover <id>", "Copy a recoverable corrupt session into a new session"),
        OptionDoc::new("--allow-large", "Permit migrating an oversized session"),
        JSON_OPTION,
    ]),
    TopLevelSpec::new(
        TopLevelKind::Sessions,
        "sessions",
        "sessions [--all] [--limit <1-100>] [--cursor <cursor>] [--json]",
        "List saved sessions for the current workspace",
    )
    .with_options(&[
        OptionDoc::new("--all", "List saved sessions across every workspace in this profile"),
        OptionDoc::new("--limit <1-100>", "Set the maximum sessions returned per page"),
        OptionDoc::new("--cursor <cursor>", "Continue from a prior sessions result"),
        JSON_OPTION,
    ]),
    TopLevelSpec::new(
        TopLevelKind::Resume,
        "resume",
        "--resume [last|<id>] [--record] | resume [last|<id>] [--record] | resume --id <id> [--record] | --resume-last | --continue | -c | -r | --resume-<id>",
        "Continue a saved interactive session",
    )
    .with_aliases(&["--resume", "--resume-last", "--continue", "-c", "-r"])
    .hidden_from_top_level_help()
    .with_options(&[
        OptionDoc::new("-r", "Choose the session to resume from a picker"),
        OptionDoc::new("last", "Resume the most recent session"),
        OptionDoc::new("<id>", "Resume a session by id"),
        OptionDoc::new("--id <id>", "Resume a session by exact id"),
        OptionDoc::new("--record", "Capture visible terminal content while running"),
    ]),
    TopLevelSpec::new(
        TopLevelKind::Credits,
        "credits",
        "credits [--json]",
        "Show the AI Gateway credit balance",
    )
    .with_aliases(&["balance"])
    .with_options(&[JSON_OPTION]),
    TopLevelSpec::new(
        TopLevelKind::Usage,
        "usage",
        "usage [--period <today|7d|month>] [--json]",
        "Show your provider's usage and spend",
    )
    .with_options(&[
        OptionDoc::new(
            "--period <today|7d|month>",
            "Select the period, in UTC days (default: month)",
        ),
        JSON_OPTION,
    ])
    .with_details(&[
        "With AI Gateway, reads its usage reports: with trogonai-agent login, your spend on the team and your budget; with an API key, that key's spend.",
        "With Codex, reads your ChatGPT plan's limits and activity; with Grok, your plan's allowance and credits.",
        "Finished days are cached under ~/.trogonai-agent and fetched at most once a day.",
    ]),
    TopLevelSpec::new(
        TopLevelKind::Upgrade,
        "upgrade",
        "upgrade [--channel <stable|dev>] [--json]",
        "Upgrade TrogonAI Agent on the selected release channel",
    )
    .with_aliases(&["update"])
    .with_options(&[
        OptionDoc::new("--channel <stable|dev>", "Select and remember the release channel"),
        JSON_OPTION,
    ]),
    TopLevelSpec::new(
        TopLevelKind::Replay,
        "replay",
        "replay <tape> [--frames] [--json] [--golden <path>] [--frames-dir <path>]",
        "Replay a recorded terminal session",
    )
    .with_options(&[
        OptionDoc::new("--frames", "Render each captured frame"),
        OptionDoc::new("--golden <path>", "Write the final rendered grid to a file"),
        OptionDoc::new("--frames-dir <path>", "Write rendered frames to a directory"),
        JSON_OPTION,
    ]),
    TopLevelSpec::new(
        TopLevelKind::Workspace,
        "workspace",
        "workspace [list|add PATH|remove PATH|clear] [--json]",
        "Manage additional workspace directories",
    )
    .with_options(&[
        OptionDoc::new("list", "List the primary and additional directories (default)"),
        OptionDoc::new("add PATH", "Persist an existing additional directory"),
        OptionDoc::new("remove PATH", "Remove an additional directory"),
        OptionDoc::new("clear", "Remove all additional directories"),
        JSON_OPTION,
    ]),
];

static TOP_LEVEL_HELP_GROUPS: [TopLevelHelpGroup; 5] = [
    TopLevelHelpGroup::new(&[
        TopLevelHelpEntry::line("tui [options]", "Start an interactive terminal session"),
        TopLevelHelpEntry::command(TopLevelKind::Ask, "ask <prompt>"),
    ]),
    TopLevelHelpGroup::new(&[
        TopLevelHelpEntry::command(TopLevelKind::Pr, "pr [context]"),
        TopLevelHelpEntry::command(TopLevelKind::Issue, "issue [context]"),
    ]),
    TopLevelHelpGroup::new(&[
        TopLevelHelpEntry::command(TopLevelKind::Sessions, "sessions"),
        TopLevelHelpEntry::command(TopLevelKind::Session, "session <last|id>"),
        TopLevelHelpEntry::line("session migrate <id>", "Migrate a saved session to the current format"),
        TopLevelHelpEntry::line("session recover <id>", "Copy a recoverable corrupt session"),
        TopLevelHelpEntry::command(TopLevelKind::Replay, "replay <tape>"),
    ]),
    TopLevelHelpGroup::new(&[
        TopLevelHelpEntry::command(TopLevelKind::Login, "login"),
        TopLevelHelpEntry::command(TopLevelKind::Logout, "logout"),
        TopLevelHelpEntry::command(TopLevelKind::Setup, "setup"),
        TopLevelHelpEntry::command(TopLevelKind::Teams, "teams"),
        TopLevelHelpEntry::command(TopLevelKind::Credits, "credits|balance"),
        TopLevelHelpEntry::command(TopLevelKind::Usage, "usage [--period <today|7d|month>]"),
    ]),
    TopLevelHelpGroup::new(&[
        TopLevelHelpEntry::command(TopLevelKind::Config, "config <command>"),
        TopLevelHelpEntry::command(TopLevelKind::ChildOutput, "child-output <command>"),
        TopLevelHelpEntry::command(TopLevelKind::Completion, "completion <shell>"),
        TopLevelHelpEntry::command(TopLevelKind::Status, "status"),
        TopLevelHelpEntry::command(TopLevelKind::Doctor, "doctor"),
        TopLevelHelpEntry::command(TopLevelKind::Lint, "lint [PATH...]"),
        TopLevelHelpEntry::command(TopLevelKind::Models, "models"),
        TopLevelHelpEntry::command(TopLevelKind::Provider, "provider <name> [<model>]"),
        TopLevelHelpEntry::command(TopLevelKind::Mcp, "mcp <command> ..."),
        TopLevelHelpEntry::command(TopLevelKind::Lsp, "lsp <command> ..."),
        TopLevelHelpEntry::command(TopLevelKind::Permissions, "permissions"),
        TopLevelHelpEntry::command(TopLevelKind::Workspace, "workspace"),
        TopLevelHelpEntry::command(TopLevelKind::Upgrade, "upgrade|update"),
        TopLevelHelpEntry::command(TopLevelKind::Acp, "acp"),
        TopLevelHelpEntry::command(TopLevelKind::Help, "help"),
    ]),
];

static TOP_LEVEL_FLAGS: [TopLevelFlag; 21] = [
    TopLevelFlag::new(
        "--config <KEY=VALUE>",
        "Set a validated preference for this run; repeatable",
    ),
    TopLevelFlag::new("--provider <name>", "Select a provider for this run"),
    TopLevelFlag::new("--model <id>", "Select a model for this run"),
    TopLevelFlag::new("--effort <level>", "Select reasoning effort for this run"),
    TopLevelFlag::new("--permission-mode <mode>", "Use ask, auto, or full-access for this run"),
    TopLevelFlag::new("--full-access", "Alias for --permission-mode full-access"),
    TopLevelFlag::new("--fast", "Enable fast mode for this run"),
    TopLevelFlag::new("--no-fast", "Disable fast mode for this run"),
    TopLevelFlag::new("--record", "Record terminal output"),
    TopLevelFlag::new(
        "--ultrafast",
        "Opt in to supported OpenAI Gateway premium processing at 6x standard rates when served",
    ),
    TopLevelFlag::new("--no-ultrafast", "Disable premium processing for this process"),
    TopLevelFlag::new("--context-limit <spec>", "Set name=bytes|off; repeatable"),
    TopLevelFlag::new("--add-dir <path>", "Add a workspace directory; repeatable"),
    TopLevelFlag::new("--no-additional-dirs", "Ignore saved additional directories"),
    TopLevelFlag::new("-c, --continue", "Resume the latest workspace session"),
    TopLevelFlag::new("-r", "Open the saved-session picker"),
    TopLevelFlag::new(
        "--resume [last|<id>]",
        "Resume the latest workspace session or an exact ID",
    ),
    TopLevelFlag::new("--resume-last", "Resume the latest workspace session"),
    TopLevelFlag::new("--resume-<id>", "Resume a session by exact ID"),
    TopLevelFlag::new("-h, --help", "Display this help and exit"),
    TopLevelFlag::new("-v, --version", "Print the TrogonAI Agent version and exit"),
];

static TOP_LEVEL_EXAMPLES: [TopLevelExample; 4] = [
    TopLevelExample::new("trogonai-agent tui", "Start a fresh interactive session"),
    TopLevelExample::new(
        "trogonai-agent ask \"Explain the changes in this repository\"",
        "Run one request and exit",
    ),
    TopLevelExample::new(
        "trogonai-agent --resume last",
        "Continue the latest session for this workspace",
    ),
    TopLevelExample::new(
        "trogonai-agent status --json",
        "Inspect the current configuration as JSON",
    ),
];

static TOP_LEVEL_NOTES: [&str; 2] = [
    "Run `trogonai-agent <command> --help` for command-specific options and examples.",
    "Run `/help` inside an interactive session for slash commands.",
];

static TOP_LEVEL_RESOURCES: [TopLevelResource; 1] = [TopLevelResource::new(
    "Report a problem:",
    "run `/feedback` inside TrogonAI Agent",
)];

/// The overview's command lines in a build without the interactive terminal
/// UI: the same groups, less `tui`.
static HEADLESS_TOP_LEVEL_HELP_GROUPS: [TopLevelHelpGroup; 5] = [
    TopLevelHelpGroup::new(&[TopLevelHelpEntry::command(TopLevelKind::Ask, "ask <prompt>")]),
    TopLevelHelpGroup::new(&[
        TopLevelHelpEntry::command(TopLevelKind::Pr, "pr [context]"),
        TopLevelHelpEntry::command(TopLevelKind::Issue, "issue [context]"),
    ]),
    TopLevelHelpGroup::new(&[
        TopLevelHelpEntry::command(TopLevelKind::Sessions, "sessions"),
        TopLevelHelpEntry::command(TopLevelKind::Session, "session <last|id>"),
        TopLevelHelpEntry::line("session migrate <id>", "Migrate a saved session to the current format"),
        TopLevelHelpEntry::line("session recover <id>", "Copy a recoverable corrupt session"),
        TopLevelHelpEntry::command(TopLevelKind::Replay, "replay <tape>"),
    ]),
    TopLevelHelpGroup::new(&[
        TopLevelHelpEntry::command(TopLevelKind::Login, "login"),
        TopLevelHelpEntry::command(TopLevelKind::Logout, "logout"),
        TopLevelHelpEntry::command(TopLevelKind::Setup, "setup"),
        TopLevelHelpEntry::command(TopLevelKind::Teams, "teams"),
        TopLevelHelpEntry::command(TopLevelKind::Credits, "credits|balance"),
        TopLevelHelpEntry::command(TopLevelKind::Usage, "usage [--period <today|7d|month>]"),
    ]),
    TopLevelHelpGroup::new(&[
        TopLevelHelpEntry::command(TopLevelKind::Config, "config <command>"),
        TopLevelHelpEntry::command(TopLevelKind::ChildOutput, "child-output <command>"),
        TopLevelHelpEntry::command(TopLevelKind::Completion, "completion <shell>"),
        TopLevelHelpEntry::command(TopLevelKind::Status, "status"),
        TopLevelHelpEntry::command(TopLevelKind::Doctor, "doctor"),
        TopLevelHelpEntry::command(TopLevelKind::Lint, "lint [PATH...]"),
        TopLevelHelpEntry::command(TopLevelKind::Models, "models"),
        TopLevelHelpEntry::command(TopLevelKind::Provider, "provider <name> [<model>]"),
        TopLevelHelpEntry::command(TopLevelKind::Mcp, "mcp <command> ..."),
        TopLevelHelpEntry::command(TopLevelKind::Lsp, "lsp <command> ..."),
        TopLevelHelpEntry::command(TopLevelKind::Permissions, "permissions"),
        TopLevelHelpEntry::command(TopLevelKind::Workspace, "workspace"),
        TopLevelHelpEntry::command(TopLevelKind::Upgrade, "upgrade|update"),
        TopLevelHelpEntry::command(TopLevelKind::Acp, "acp"),
        TopLevelHelpEntry::command(TopLevelKind::Help, "help"),
    ]),
];

/// The only runtime flags a build without the interactive terminal UI takes;
/// the rest choose how an interactive session starts.
static HEADLESS_TOP_LEVEL_FLAGS: [TopLevelFlag; 2] = [
    TopLevelFlag::new("-h, --help", "Display this help and exit"),
    TopLevelFlag::new("-v, --version", "Print the TrogonAI Agent version and exit"),
];

static HEADLESS_TOP_LEVEL_EXAMPLES: [TopLevelExample; 2] = [
    TopLevelExample::new(
        "trogonai-agent ask \"Explain the changes in this repository\"",
        "Run one request and exit",
    ),
    TopLevelExample::new(
        "trogonai-agent status --json",
        "Inspect the current configuration as JSON",
    ),
];

static HEADLESS_TOP_LEVEL_NOTES: [&str; 1] =
    ["Run `trogonai-agent <command> --help` for command-specific options and examples."];

/// The shipped top-level commands together with the prose the overview shows.
pub static TOP_LEVEL_REGISTRY: TopLevelRegistry = TopLevelRegistry {
    specs: &TOP_LEVEL_SPECS,
    description: "Fast, native coding agent for the terminal.",
    interactive_hint: "Run `trogonai-tui` with no command for an interactive session, or `trogonai-agent ask` to run one noninteractive request.",
    help_groups: &TOP_LEVEL_HELP_GROUPS,
    flags: &TOP_LEVEL_FLAGS,
    examples: &TOP_LEVEL_EXAMPLES,
    notes: &TOP_LEVEL_NOTES,
    resources: &TOP_LEVEL_RESOURCES,
};

/// The same commands, described for `trogonai-agent`, which has no interactive
/// terminal UI: nothing it shows needs `tui`, a session's slash commands, or the flags
/// that only choose how an interactive session starts. Parsing always uses
/// [`TOP_LEVEL_REGISTRY`]; only the overview differs.
pub static HEADLESS_TOP_LEVEL_REGISTRY: TopLevelRegistry = TopLevelRegistry {
    specs: &TOP_LEVEL_SPECS,
    description: "Fast, native coding agent for the terminal.",
    interactive_hint: "Use `trogonai-agent ask` to run one noninteractive request. The interactive terminal UI is the separate `trogonai-tui` binary.",
    help_groups: &HEADLESS_TOP_LEVEL_HELP_GROUPS,
    flags: &HEADLESS_TOP_LEVEL_FLAGS,
    examples: &HEADLESS_TOP_LEVEL_EXAMPLES,
    notes: &HEADLESS_TOP_LEVEL_NOTES,
    resources: &[],
};

/// Every slash command a session answers to, in the order the catalog reads them.
pub static SLASH_SPECS: [SlashSpec; 41] = [
    SlashSpec::new(SlashKind::Help, "/help")
        .listed(SlashCatalogEntry::new(
            "/help",
            "show available slash commands",
            SlashPresentationCategory::General,
        ))
        .shown_in_welcome(),
    SlashSpec::new(SlashKind::ClearScreen, "/clear")
        .listed(SlashCatalogEntry::new(
            "/clear",
            "start a fresh session and keep background processes",
            SlashPresentationCategory::General,
        ))
        .shown_in_welcome(),
    SlashSpec::new(SlashKind::NewSession, "/new")
        .listed(SlashCatalogEntry::new(
            "/new",
            "start a fresh session",
            SlashPresentationCategory::Session,
        ))
        .shown_in_welcome(),
    SlashSpec::new(SlashKind::ResetSession, "/reset").listed(SlashCatalogEntry::new(
        "/reset",
        "reset the current session context",
        SlashPresentationCategory::Session,
    )),
    SlashSpec::new(SlashKind::ResumeSession, "/resume").listed(SlashCatalogEntry::new(
        "/resume",
        "resume a saved session",
        SlashPresentationCategory::Session,
    )),
    SlashSpec::new(SlashKind::Queue, "/queue")
        .accepting_payload()
        .listed(SlashCatalogEntry::new(
            "/queue [resume|discard]",
            "Review interrupted and pending inputs",
            SlashPresentationCategory::Session,
        )),
    SlashSpec::new(SlashKind::RenameSession, "/rename")
        .listed(SlashCatalogEntry::new(
            "/rename <title>",
            "rename the current session",
            SlashPresentationCategory::Session,
        ))
        .with_args()
        .accepting_payload(),
    SlashSpec::new(SlashKind::ForkSession, "/fork").listed(SlashCatalogEntry::new(
        "/fork",
        "start a new session from an earlier prompt",
        SlashPresentationCategory::Session,
    )),
    SlashSpec::new(SlashKind::Login, "/login").listed(SlashCatalogEntry::new(
        "/login",
        "sign in with Vercel",
        SlashPresentationCategory::Account,
    )),
    SlashSpec::new(SlashKind::Logout, "/logout").listed(SlashCatalogEntry::new(
        "/logout",
        "sign out of trogonai-agent login",
        SlashPresentationCategory::Account,
    )),
    SlashSpec::new(SlashKind::Setup, "/setup").listed(SlashCatalogEntry::new(
        "/setup",
        "set up AI Gateway access",
        SlashPresentationCategory::Account,
    )),
    SlashSpec::new(SlashKind::Stats, "/stats").listed(SlashCatalogEntry::new(
        "/stats",
        "show token and turn statistics",
        SlashPresentationCategory::Account,
    )),
    SlashSpec::new(SlashKind::Usage, "/usage").listed(SlashCatalogEntry::new(
        "/usage",
        "show your provider's usage and spend",
        SlashPresentationCategory::Account,
    )),
    SlashSpec::new(SlashKind::Status, "/status")
        .listed(SlashCatalogEntry::new(
            "/status",
            "show runtime configuration",
            SlashPresentationCategory::General,
        ))
        .shown_in_welcome(),
    SlashSpec::new(SlashKind::Image, "/image")
        .with_aliases(&["/img"])
        .listed(SlashCatalogEntry::new(
            "/image <path> (/img)",
            "attach an image by path",
            SlashPresentationCategory::Media,
        ))
        .with_args()
        .accepting_payload(),
    SlashSpec::new(SlashKind::Images, "/images")
        .listed(SlashCatalogEntry::new(
            "/images [clear]",
            "manage pending image attachments",
            SlashPresentationCategory::Media,
        ))
        .with_args()
        .accepting_payload(),
    SlashSpec::new(SlashKind::Model, "/model")
        .listed(SlashCatalogEntry::new(
            "/model <id-or-query>",
            "choose what model and reasoning effort to use",
            SlashPresentationCategory::Model,
        ))
        .with_args()
        .accepting_payload()
        .requiring_prompt_credential(),
    SlashSpec::new(SlashKind::Effort, "/effort")
        .listed(SlashCatalogEntry::new(
            "/effort [level]",
            "choose the current model reasoning depth",
            SlashPresentationCategory::Model,
        ))
        .with_args()
        .accepting_payload(),
    SlashSpec::new(SlashKind::Models, "/models").listed(SlashCatalogEntry::new(
        "/models",
        "browse available models",
        SlashPresentationCategory::Model,
    )),
    SlashSpec::new(SlashKind::Permissions, "/permissions")
        .listed(SlashCatalogEntry::new(
            "/permissions [ask|auto|yolo|reset]",
            "choose what trogonai is allowed to do",
            SlashPresentationCategory::Security,
        ))
        .shown_in_welcome()
        .with_args()
        .accepting_payload(),
    SlashSpec::new(SlashKind::Allowlist, "/allowlist")
        .listed(SlashCatalogEntry::new(
            "/allowlist [view [effective|local|user]|[local|user] add|remove|reset ...]",
            "manage trusted commands, tools, and URLs",
            SlashPresentationCategory::Security,
        ))
        .shown_in_welcome()
        .with_args()
        .accepting_payload(),
    SlashSpec::new(SlashKind::Undo, "/undo").listed(SlashCatalogEntry::new(
        "/undo",
        "undo the latest tracked file change",
        SlashPresentationCategory::Session,
    )),
    SlashSpec::new(SlashKind::Mcp, "/mcp")
        .listed(SlashCatalogEntry::new(
            "/mcp [list|resource|prompt|add|remove|path|reload|auth|logout]",
            "manage MCP servers, resources, and prompts",
            SlashPresentationCategory::Extensions,
        ))
        .with_args()
        .accepting_payload(),
    SlashSpec::new(SlashKind::Skills, "/skills")
        .listed(SlashCatalogEntry::new(
            "/skills [list|add|install|show|create|remove|path] [name|url|path] ($ opens skill search)",
            "browse and manage skills",
            SlashPresentationCategory::Extensions,
        ))
        .with_args()
        .accepting_payload(),
    SlashSpec::new(SlashKind::Copy, "/copy").listed(SlashCatalogEntry::new(
        "/copy",
        "copy the last assistant response",
        SlashPresentationCategory::Session,
    )),
    SlashSpec::new(SlashKind::Feedback, "/feedback")
        .listed(SlashCatalogEntry::new(
            "/feedback",
            "open the trogonai feedback form",
            SlashPresentationCategory::Product,
        ))
        .shown_in_welcome(),
    SlashSpec::new(SlashKind::Trace, "/trace").listed(SlashCatalogEntry::new(
        "/trace",
        "copy a private diagnostic trace",
        SlashPresentationCategory::Product,
    )),
    SlashSpec::new(SlashKind::Compact, "/compact").listed(SlashCatalogEntry::new(
        "/compact",
        "compact older conversation turns",
        SlashPresentationCategory::Session,
    )),
    SlashSpec::new(SlashKind::Settings, "/settings")
        .listed(SlashCatalogEntry::new(
            "/settings [startup-scrollback [on|off]]",
            "browse and update settings",
            SlashPresentationCategory::Appearance,
        ))
        .with_args()
        .accepting_payload(),
    SlashSpec::new(SlashKind::Alias, "/alias")
        .listed(SlashCatalogEntry::new(
            "/alias [name] [command]",
            "show alias availability",
            SlashPresentationCategory::Extensions,
        ))
        .with_args()
        .accepting_payload(),
    SlashSpec::new(SlashKind::Credits, "/credits")
        .with_aliases(&["/balance"])
        .listed(SlashCatalogEntry::new(
            "/credits (/balance)",
            "show gateway credits balance",
            SlashPresentationCategory::Account,
        ))
        .requiring_prompt_credential(),
    SlashSpec::new(SlashKind::Paste, "/paste").listed(SlashCatalogEntry::new(
        "/paste",
        "attach an image from the clipboard when supported",
        SlashPresentationCategory::Media,
    )),
    SlashSpec::new(SlashKind::Fast, "/fast").listed(SlashCatalogEntry::new(
        "/fast",
        "toggle Fast mode when supported",
        SlashPresentationCategory::Model,
    )),
    SlashSpec::new(SlashKind::Appearance, "/appearance")
        .with_aliases(&["/input", "/maxxing"])
        .hiding_aliases_in_completion()
        .listed(SlashCatalogEntry::new(
            "/appearance [input lines|tint|presentation normal|minimal]",
            "choose input and transcript presentation",
            SlashPresentationCategory::Appearance,
        ))
        .with_args()
        .accepting_payload(),
    SlashSpec::new(SlashKind::Sandbox, "/sandbox")
        .listed(SlashCatalogEntry::new(
            "/sandbox [os|none]",
            "choose command sandbox behavior",
            SlashPresentationCategory::Security,
        ))
        .with_args()
        .accepting_payload(),
    SlashSpec::new(SlashKind::Statusline, "/statusline")
        .listed(SlashCatalogEntry::new(
            "/statusline [sandbox|context|session|plan]",
            "toggle status line segments",
            SlashPresentationCategory::Appearance,
        ))
        .with_args()
        .accepting_payload(),
    SlashSpec::new(SlashKind::Notifications, "/sound")
        .listed(SlashCatalogEntry::new(
            "/sound [on|off|max]",
            "toggle notification sounds",
            SlashPresentationCategory::Appearance,
        ))
        .with_args()
        .accepting_payload(),
    SlashSpec::new(SlashKind::Shell, "/shell")
        .listed(SlashCatalogEntry::new(
            "/shell reload",
            "reload shell startup files for commands",
            SlashPresentationCategory::Workspace,
        ))
        .with_args()
        .accepting_payload(),
    SlashSpec::new(SlashKind::Workspace, "/workspace")
        .listed(SlashCatalogEntry::new(
            "/workspace [list|add PATH|remove PATH|clear]",
            "manage additional workspace directories",
            SlashPresentationCategory::Workspace,
        ))
        .shown_in_welcome()
        .with_args()
        .accepting_payload(),
    SlashSpec::new(SlashKind::Version, "/version").listed(SlashCatalogEntry::new(
        "/version",
        "show the trogonai version",
        SlashPresentationCategory::General,
    )),
    SlashSpec::new(SlashKind::Quit, "/quit")
        .with_aliases(&["/exit"])
        .listed(SlashCatalogEntry::new(
            "/quit",
            "exit the interactive shell",
            SlashPresentationCategory::General,
        ))
        .shown_in_welcome(),
];

/// The shipped slash commands.
pub static SLASH_REGISTRY: SlashRegistry<'static> = SlashRegistry::new(&SLASH_SPECS);

#[cfg(test)]
mod tests;
