//! Turning a typed line into the thing it asks for.

use crate::spec::{SlashKind, SlashRegistry};

/// What a typed line asks for.
///
/// The commands that take an argument carry it, and the ones that do not
/// cannot be asked for one.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ParsedCommand<'cmd> {
    /// Review durable native inputs.
    Queue(&'cmd str),
    /// Leave trogonai.
    Quit,
    /// Clear the screen without touching the session.
    ClearScreen,
    /// Start a fresh session.
    NewSession,
    /// Empty the current session in place.
    ResetSession,
    /// Pick an earlier session to carry on.
    ResumeSession,
    /// Give the session a name.
    RenameSession(&'cmd str),
    /// Start a new session from an earlier prompt of this one.
    ForkSession,
    /// Show what the commands are.
    Help,
    /// Sign in.
    Login,
    /// Sign out.
    Logout,
    /// Walk through first-run setup.
    Setup,
    /// Report where things stand.
    Status,
    /// Attach an image to the next message.
    Image(&'cmd str),
    /// Work with the images already attached.
    Images(&'cmd str),
    /// Choose the model, or search for one.
    Model(&'cmd str),
    /// List the models on offer.
    Models,
    /// Choose the current model reasoning depth.
    Effort(&'cmd str),
    /// Change what the runtime is allowed to do.
    Permissions(&'cmd str),
    /// Change what is allowed without asking.
    Allowlist(&'cmd str),
    /// Report the session's numbers.
    Stats,
    /// Report what has been spent.
    Usage,
    /// Take back the last turn.
    Undo,
    /// Work with the MCP servers.
    Mcp(&'cmd str),
    /// Work with the installed skills.
    Skills(&'cmd str),
    /// Copy the last answer.
    Copy,
    /// Send feedback.
    Feedback,
    /// Record a trace of what happened.
    Trace,
    /// Summarize the history to make room.
    Compact,
    /// Change a setting.
    Settings(&'cmd str),
    /// Work with the command aliases.
    Alias(&'cmd str),
    /// Report the credit balance.
    Credits,
    /// Paste what the clipboard holds.
    Paste,
    /// Turn fast mode on or off.
    Fast,
    /// Change how the runtime looks.
    Appearance(&'cmd str),
    /// Change how commands are sandboxed.
    Sandbox(&'cmd str),
    /// Change what the status line shows.
    Statusline(&'cmd str),
    /// Change when the runtime makes a sound.
    Notifications(&'cmd str),
    /// Work with the shell startup files commands run under.
    Shell(&'cmd str),
    /// Work with the workspace roots.
    Workspace(&'cmd str),
    /// Report which the runtime this is.
    Version,
    /// Not one of the commands this registry knows.
    Unknown,
}

/// What somebody who can carry out the commands has to be able to do.
pub trait CommandHandlers {
    /// What can go wrong while carrying a command out.
    type Error;

    /// Leave trogonai.
    fn quit(&mut self) -> Result<(), Self::Error>;

    /// Clear the screen without touching the session.
    fn clear_screen(&mut self) -> Result<(), Self::Error>;

    /// Start a fresh session.
    fn new_session(&mut self) -> Result<(), Self::Error>;

    /// Empty the current session in place.
    fn reset_session(&mut self) -> Result<(), Self::Error>;

    /// Pick an earlier session to carry on.
    fn resume_session(&mut self) -> Result<(), Self::Error>;

    /// Give the session a name.
    fn rename_session(&mut self, rest: &str) -> Result<(), Self::Error>;

    /// Start a new session from an earlier prompt of this one.
    fn fork_session(&mut self) -> Result<(), Self::Error>;

    /// Review native inputs that survived a previous process.
    fn handle_queue(&mut self, rest: &str) -> Result<(), Self::Error> {
        self.unknown(&format!("/queue {rest}"))
    }

    /// Show what the commands are.
    fn show_help(&mut self) -> Result<(), Self::Error>;

    /// Sign in.
    fn login(&mut self) -> Result<(), Self::Error>;

    /// Sign out.
    fn logout(&mut self) -> Result<(), Self::Error>;

    /// Walk through first-run setup.
    fn setup(&mut self) -> Result<(), Self::Error>;

    /// Report where things stand.
    fn show_status(&mut self) -> Result<(), Self::Error>;

    /// Attach an image to the next message.
    fn attach_image(&mut self, path: &str) -> Result<(), Self::Error>;

    /// Work with the images already attached.
    fn manage_images(&mut self, rest: &str) -> Result<(), Self::Error>;

    /// Choose the model, or search for one.
    fn handle_model(&mut self, query: &str) -> Result<(), Self::Error>;

    /// List the models on offer.
    fn show_models(&mut self) -> Result<(), Self::Error>;

    /// Choose the current model reasoning depth.
    fn handle_effort(&mut self, level: &str) -> Result<(), Self::Error>;

    /// Change what the runtime is allowed to do.
    fn handle_permissions(&mut self, rest: &str) -> Result<(), Self::Error>;

    /// Change what is allowed without asking.
    fn handle_allowlist(&mut self, rest: &str) -> Result<(), Self::Error>;

    /// Report the session's numbers.
    fn show_stats(&mut self) -> Result<(), Self::Error>;

    /// Report what has been spent.
    fn show_usage(&mut self) -> Result<(), Self::Error>;

    /// Take back the last turn.
    fn undo_last(&mut self) -> Result<(), Self::Error>;

    /// Work with the MCP servers.
    fn handle_mcp(&mut self, rest: &str) -> Result<(), Self::Error>;

    /// Work with the installed skills.
    fn handle_skills(&mut self, rest: &str) -> Result<(), Self::Error>;

    /// Copy the last answer.
    fn copy_last(&mut self) -> Result<(), Self::Error>;

    /// Send feedback.
    fn submit_feedback(&mut self) -> Result<(), Self::Error>;

    /// Record a trace of what happened.
    fn create_trace(&mut self) -> Result<(), Self::Error>;

    /// Summarize the history to make room.
    fn compact_history(&mut self) -> Result<(), Self::Error>;

    /// Change a setting.
    fn handle_settings(&mut self, rest: &str) -> Result<(), Self::Error>;

    /// Work with the command aliases.
    fn handle_alias(&mut self, rest: &str) -> Result<(), Self::Error>;

    /// Report the credit balance.
    fn show_credits(&mut self) -> Result<(), Self::Error>;

    /// Paste what the clipboard holds.
    fn paste_clipboard(&mut self) -> Result<(), Self::Error>;

    /// Turn fast mode on or off.
    fn toggle_fast(&mut self) -> Result<(), Self::Error>;

    /// Change how the runtime looks.
    fn handle_appearance(&mut self, rest: &str) -> Result<(), Self::Error>;

    /// Change how commands are sandboxed.
    fn handle_sandbox(&mut self, rest: &str) -> Result<(), Self::Error>;

    /// Change what the status line shows.
    fn handle_statusline(&mut self, rest: &str) -> Result<(), Self::Error>;

    /// Change when the runtime makes a sound.
    fn handle_notifications(&mut self, rest: &str) -> Result<(), Self::Error>;

    /// Work with the shell startup files commands run under.
    fn handle_shell(&mut self, rest: &str) -> Result<(), Self::Error>;

    /// Work with the workspace roots.
    fn handle_workspace(&mut self, rest: &str) -> Result<(), Self::Error>;

    /// Report which the runtime this is.
    fn show_version(&mut self) -> Result<(), Self::Error>;

    /// Answer a line that names no command the runtime has.
    fn unknown(&mut self, command: &str) -> Result<(), Self::Error>;
}

/// What a typed line asks for, or [`ParsedCommand::Unknown`].
#[must_use]
pub fn parse<'cmd>(registry: SlashRegistry<'_>, command: &'cmd str) -> ParsedCommand<'cmd> {
    for spec in registry.commands() {
        if spec.accepts_payload {
            if let Some(prefix) = registry.matched_prefix(command, spec.kind) {
                return parsed_command(spec.kind, command_payload(command, prefix));
            }
        } else if registry.matches_exact(command, spec.kind) {
            return parsed_command(spec.kind, "");
        }
    }
    ParsedCommand::Unknown
}

/// Carry out what a typed line asks for.
///
/// # Errors
///
/// Whatever the handler that ran reports.
pub fn route<H: CommandHandlers>(registry: SlashRegistry<'_>, handlers: &mut H, command: &str) -> Result<(), H::Error> {
    match parse(registry, command) {
        ParsedCommand::Queue(rest) => handlers.handle_queue(rest),
        ParsedCommand::Quit => handlers.quit(),
        ParsedCommand::ClearScreen => handlers.clear_screen(),
        ParsedCommand::NewSession => handlers.new_session(),
        ParsedCommand::ResetSession => handlers.reset_session(),
        ParsedCommand::ResumeSession => handlers.resume_session(),
        ParsedCommand::RenameSession(rest) => handlers.rename_session(rest),
        ParsedCommand::ForkSession => handlers.fork_session(),
        ParsedCommand::Help => handlers.show_help(),
        ParsedCommand::Login => handlers.login(),
        ParsedCommand::Logout => handlers.logout(),
        ParsedCommand::Setup => handlers.setup(),
        ParsedCommand::Status => handlers.show_status(),
        ParsedCommand::Image(path) => handlers.attach_image(path),
        ParsedCommand::Images(rest) => handlers.manage_images(rest),
        ParsedCommand::Model(query) => handlers.handle_model(query),
        ParsedCommand::Effort(level) => handlers.handle_effort(level),
        ParsedCommand::Models => handlers.show_models(),
        ParsedCommand::Permissions(rest) => handlers.handle_permissions(rest),
        ParsedCommand::Allowlist(rest) => handlers.handle_allowlist(rest),
        ParsedCommand::Stats => handlers.show_stats(),
        ParsedCommand::Usage => handlers.show_usage(),
        ParsedCommand::Undo => handlers.undo_last(),
        ParsedCommand::Mcp(rest) => handlers.handle_mcp(rest),
        ParsedCommand::Skills(rest) => handlers.handle_skills(rest),
        ParsedCommand::Copy => handlers.copy_last(),
        ParsedCommand::Feedback => handlers.submit_feedback(),
        ParsedCommand::Trace => handlers.create_trace(),
        ParsedCommand::Compact => handlers.compact_history(),
        ParsedCommand::Settings(rest) => handlers.handle_settings(rest),
        ParsedCommand::Alias(rest) => handlers.handle_alias(rest),
        ParsedCommand::Credits => handlers.show_credits(),
        ParsedCommand::Paste => handlers.paste_clipboard(),
        ParsedCommand::Fast => handlers.toggle_fast(),
        ParsedCommand::Appearance(rest) => handlers.handle_appearance(rest),
        ParsedCommand::Sandbox(rest) => handlers.handle_sandbox(rest),
        ParsedCommand::Statusline(rest) => handlers.handle_statusline(rest),
        ParsedCommand::Notifications(rest) => handlers.handle_notifications(rest),
        ParsedCommand::Shell(rest) => handlers.handle_shell(rest),
        ParsedCommand::Workspace(rest) => handlers.handle_workspace(rest),
        ParsedCommand::Version => handlers.show_version(),
        ParsedCommand::Unknown => handlers.unknown(command),
    }
}

/// What is left of a line once the token that named the command is off it.
fn command_payload<'cmd>(command: &'cmd str, prefix: &str) -> &'cmd str {
    command[prefix.len()..].trim_matches([' ', '\t'])
}

/// The command a kind stands for, given whatever argument came with it.
fn parsed_command(kind: SlashKind, payload: &str) -> ParsedCommand<'_> {
    match kind {
        SlashKind::Queue => ParsedCommand::Queue(payload),
        SlashKind::Quit => ParsedCommand::Quit,
        SlashKind::ClearScreen => ParsedCommand::ClearScreen,
        SlashKind::NewSession => ParsedCommand::NewSession,
        SlashKind::ResetSession => ParsedCommand::ResetSession,
        SlashKind::ResumeSession => ParsedCommand::ResumeSession,
        SlashKind::RenameSession => ParsedCommand::RenameSession(payload),
        SlashKind::ForkSession => ParsedCommand::ForkSession,
        SlashKind::Help => ParsedCommand::Help,
        SlashKind::Login => ParsedCommand::Login,
        SlashKind::Logout => ParsedCommand::Logout,
        SlashKind::Setup => ParsedCommand::Setup,
        SlashKind::Status => ParsedCommand::Status,
        SlashKind::Image => ParsedCommand::Image(payload),
        SlashKind::Images => ParsedCommand::Images(payload),
        SlashKind::Model => ParsedCommand::Model(payload),
        SlashKind::Effort => ParsedCommand::Effort(payload),
        SlashKind::Models => ParsedCommand::Models,
        SlashKind::Permissions => ParsedCommand::Permissions(payload),
        SlashKind::Allowlist => ParsedCommand::Allowlist(payload),
        SlashKind::Stats => ParsedCommand::Stats,
        SlashKind::Usage => ParsedCommand::Usage,
        SlashKind::Undo => ParsedCommand::Undo,
        SlashKind::Mcp => ParsedCommand::Mcp(payload),
        SlashKind::Skills => ParsedCommand::Skills(payload),
        SlashKind::Copy => ParsedCommand::Copy,
        SlashKind::Feedback => ParsedCommand::Feedback,
        SlashKind::Trace => ParsedCommand::Trace,
        SlashKind::Compact => ParsedCommand::Compact,
        SlashKind::Settings => ParsedCommand::Settings(payload),
        SlashKind::Alias => ParsedCommand::Alias(payload),
        SlashKind::Credits => ParsedCommand::Credits,
        SlashKind::Paste => ParsedCommand::Paste,
        SlashKind::Fast => ParsedCommand::Fast,
        SlashKind::Appearance => ParsedCommand::Appearance(payload),
        SlashKind::Sandbox => ParsedCommand::Sandbox(payload),
        SlashKind::Statusline => ParsedCommand::Statusline(payload),
        SlashKind::Notifications => ParsedCommand::Notifications(payload),
        SlashKind::Shell => ParsedCommand::Shell(payload),
        SlashKind::Workspace => ParsedCommand::Workspace(payload),
        SlashKind::Version => ParsedCommand::Version,
    }
}

#[cfg(test)]
mod tests;
