//! What this agent tells a client about a session's setup, before any
//! protocol revision has shaped it: the options it can change, the modes it
//! can be in, the commands it offers, and the sessions there are to open.

/// What a configuration option is for, which a client uses to place it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConfigCategory {
    /// Which model or provider answers.
    Model,
    /// How the agent asks for permission.
    Mode,
    /// How much the model thinks before answering.
    ThoughtLevel,
    /// None of the above.
    Other,
}

/// One value a configuration option can take.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConfigChoice {
    /// What the client sends back to choose it.
    pub value: String,
    /// What the person reads.
    pub name: String,
    /// A longer explanation, when there is one.
    pub description: Option<String>,
    /// The permission mode the choice puts the session in, for a mode.
    pub permission_mode: Option<String>,
}

impl ConfigChoice {
    /// A choice with a value and a name and nothing more to say.
    #[must_use]
    pub fn new(value: impl Into<String>, name: impl Into<String>) -> Self {
        Self {
            value: value.into(),
            name: name.into(),
            description: None,
            permission_mode: None,
        }
    }
}

/// One thing about a session a client can change by picking from a list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConfigOption {
    /// What the client names to change it.
    pub id: &'static str,
    /// What the person reads.
    pub name: &'static str,
    /// A longer explanation, when there is one.
    pub description: Option<&'static str>,
    /// What the option is for.
    pub category: ConfigCategory,
    /// The value the session has now.
    pub current: String,
    /// Every value it can take.
    pub choices: Vec<ConfigChoice>,
}

/// One mode a session can be in.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModeSummary {
    /// What the client names to select it.
    pub id: String,
    /// What the person reads.
    pub name: String,
    /// What the mode does.
    pub description: String,
}

/// One slash command a session offers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SlashCommand {
    /// What the person types after the slash.
    pub name: &'static str,
    /// What it does.
    pub description: &'static str,
    /// What to type after it, when it takes input.
    pub input_hint: Option<&'static str>,
}

impl SlashCommand {
    /// A command that takes no input.
    #[must_use]
    pub const fn new(name: &'static str, description: &'static str) -> Self {
        Self {
            name,
            description,
            input_hint: None,
        }
    }

    /// The same command, saying what to type after it.
    #[must_use]
    pub const fn with_hint(mut self, hint: &'static str) -> Self {
        self.input_hint = Some(hint);
        self
    }
}

/// What a client is told when a session is opened or restored.
#[derive(Debug, Clone, Copy)]
pub struct SessionSetup<'a> {
    /// The session, when the client did not name it itself.
    pub session_id: Option<&'a str>,
    /// What the client can change.
    pub config_options: &'a [ConfigOption],
    /// The mode the session is in.
    pub current_mode: &'a str,
    /// Every mode it can be in.
    pub modes: &'a [ModeSummary],
    /// The slash commands it offers.
    ///
    /// Version 1 tells a client these in an update sent after the response
    /// rather than in it, so its renderer does not read them.
    pub commands: &'a [SlashCommand],
}

/// One session there is to open.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionSummary {
    /// The session.
    pub session_id: String,
    /// The workspace it belongs to.
    pub cwd: String,
    /// When it last changed, as an ISO 8601 instant.
    pub updated_at: String,
}
