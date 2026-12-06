//! Composition decisions for slash commands that cross runtime crates.

use trogonai_harness_mcp::command_provider::{Display as McpDisplay, Outcome as McpOutcome, ProviderError};
use trogonai_harness_skills::commands::{CommandResult as SkillsResult, Notice as SkillsNotice};
use trogonai_harness_types::{NoticeTone, SemanticNotice};

/// Masks a retained MCP protocol diagnostic before terminal command display.
#[must_use]
pub fn masked_display_diagnostic(diagnostic: String) -> String {
    trogonai_harness_agent::execution_memory::mask_text_for_display(&diagnostic)
}

/// Result of renaming the active session.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RenameOutcome<'a> {
    /// The title was durably changed.
    Renamed(&'a str),
    /// The requested title was empty.
    Empty,
    /// The title exceeded the storage limit.
    TooLong,
    /// The title contained control bytes.
    Invalid,
    /// No writable session is active.
    NoActiveSession,
    /// Runtime state changed, but persistence failed.
    NotSaved(&'a str),
}

/// How an MCP command answer reaches the interactive surface.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct McpEffect {
    /// Text and block/line presentation selected by the MCP provider.
    pub display: McpDisplay,
    /// Whether a background reload must be started.
    pub begin_reload: bool,
    /// Whether that reload should announce its completion.
    pub report_reload: bool,
    /// A newly saved endpoint eligible for native post-reload authentication.
    pub authenticate_added: Option<trogonai_harness_mcp::command_provider::AddedHttpServer>,
}

/// Turns the MCP provider's result into application work.
#[must_use]
pub fn compose_mcp_outcome(outcome: McpOutcome) -> McpEffect {
    McpEffect {
        display: outcome.display,
        begin_reload: outcome.reload,
        report_reload: outcome.report_reload,
        authenticate_added: outcome.authenticate_added,
    }
}

/// Turns an MCP provider failure into a transcript notice.
#[must_use]
pub fn mcp_failure_notice(error: &ProviderError) -> SemanticNotice {
    SemanticNotice::new("mcp", NoticeTone::Error, error.to_string())
}

/// Formats the terminal state of an asynchronous MCP reload.
#[must_use]
pub fn mcp_reload_notice(result: Result<Option<&str>, &str>) -> SemanticNotice {
    match result {
        Ok(Some(summary)) => SemanticNotice::new("mcp", NoticeTone::Neutral, format!("MCP reloaded.\n{summary}")),
        Ok(None) => SemanticNotice::new("mcp", NoticeTone::Neutral, "MCP reloaded."),
        Err(error) => SemanticNotice::new("mcp", NoticeTone::Warning, format!("MCP reload failed: {error}")),
    }
}

/// Application work produced by a completed skills command.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SkillsEffect {
    /// Open the skill browser.
    OpenMenu,
    /// Open it focused on this skill.
    FocusMenu(String),
    /// Write a provider notice.
    Notice(SemanticNotice),
    /// Reload discovery and replay this slash command in the composer.
    ReloadAndReplay {
        /// Exact command text inserted into the composer.
        command: String,
        /// Names installed by the provider.
        installed: Vec<String>,
    },
}

/// Turns a skill provider answer into menu, notice, or reload work.
#[must_use]
pub fn compose_skills_result(result: SkillsResult) -> SkillsEffect {
    match result {
        SkillsResult::OpenMenu => SkillsEffect::OpenMenu,
        SkillsResult::FocusMenu(name) => SkillsEffect::FocusMenu(name),
        SkillsResult::Notice(SkillsNotice { text, reload }) => {
            if reload {
                SkillsEffect::ReloadAndReplay {
                    command: "/skills".to_owned(),
                    installed: Vec::new(),
                }
            } else {
                SkillsEffect::Notice(SemanticNotice::new(
                    notice_topic_for_body("skills", &text),
                    NoticeTone::Neutral,
                    text,
                ))
            }
        }
        SkillsResult::Installed(result) => SkillsEffect::ReloadAndReplay {
            command: if result.installed.len() == 1 {
                format!("/skills show {}", result.installed[0])
            } else {
                "/skills".to_owned()
            },
            installed: result.installed,
        },
    }
}

/// Work started by `/usage`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct UsageLoadEffect {
    /// Whether an open menu must be closed before loading starts.
    pub close_menu: bool,
    /// Whether the async usage request should be scheduled.
    pub schedule_load: bool,
}

/// Starts exactly one usage load after dismissing any open menu.
#[must_use]
pub const fn begin_usage_load(menu_open: bool, already_loading: bool) -> UsageLoadEffect {
    UsageLoadEffect {
        close_menu: menu_open,
        schedule_load: !already_loading,
    }
}

/// Returns an empty topic for usage lines that already name the command.
#[must_use]
pub fn notice_topic_for_body<'a>(default: &'a str, body: &str) -> &'a str {
    if body.starts_with("usage:") { "" } else { default }
}

/// Formats `/rename`'s terminal notice and redraw decision.
#[must_use]
pub fn handle_rename_command(outcome: RenameOutcome<'_>) -> (SemanticNotice, bool) {
    let (topic, tone, body) = match outcome {
        RenameOutcome::Renamed(title) => ("session", NoticeTone::Neutral, format!("renamed to \"{title}\"")),
        RenameOutcome::Empty => ("", NoticeTone::Error, "usage: /rename <title>".to_owned()),
        RenameOutcome::TooLong => ("session", NoticeTone::Error, "title is too long".to_owned()),
        RenameOutcome::Invalid => ("session", NoticeTone::Error, "title must be printable text".to_owned()),
        RenameOutcome::NoActiveSession => ("session", NoticeTone::Error, "no active session to rename".to_owned()),
        RenameOutcome::NotSaved(error) => (
            "session",
            NoticeTone::Warning,
            format!("renamed for this process but not saved ({error})"),
        ),
    };
    (
        SemanticNotice::new(topic, tone, body),
        matches!(outcome, RenameOutcome::Renamed(_) | RenameOutcome::NotSaved(_)),
    )
}

/// Notice emitted after sandbox settings are durably written.
#[must_use]
pub fn persist_sandbox_setting() -> SemanticNotice {
    SemanticNotice::new("sandbox", NoticeTone::Neutral, "saved to local settings (scope=local)")
}

/// Notice emitted when runtime sandbox state changed but persistence failed.
#[must_use]
pub fn write_sandbox_persistence_failure(error: &str) -> SemanticNotice {
    SemanticNotice::new(
        "sandbox",
        NoticeTone::Warning,
        format!("active for this process but not saved to local settings (scope=local, error={error})"),
    )
}

/// Application state reset by `/clear`.
pub trait ClearSessionHost {
    /// Error returned by session reset behavior.
    type Error;

    /// Clears durable and in-memory conversation state.
    fn clear_session(&mut self) -> Result<(), Self::Error>;

    /// Starts the replacement session after a clear.
    fn new_session(&mut self) -> Result<(), Self::Error>;

    /// Resets app-local state that is not owned by the session.
    fn reset_session_surface(&mut self);
}

/// Clears the current session before starting and resetting its replacement.
///
/// # Errors
///
/// Returns the first session operation that fails.
pub fn clear_session_for_clear_command<H: ClearSessionHost>(host: &mut H) -> Result<(), H::Error> {
    host.clear_session()?;
    host.new_session()?;
    host.reset_session_surface();
    Ok(())
}

#[cfg(test)]
#[path = "command_effects_tests.rs"]
mod tests;
