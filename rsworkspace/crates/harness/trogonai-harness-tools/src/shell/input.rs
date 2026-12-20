//! The shape of one `shell` call's arguments.

use serde::Deserialize;
use trogonai_harness_contracts::ShellProfile;
use trogonai_harness_terminal::input::{ControlInput, NamedKey, WritePayload};
use trogonai_harness_tooling::managed_execution_contract::{DEFAULT_WAIT_CEILING_MS, DEFAULT_YIELD_TIME_MS};

mod constants;
pub use constants::PUBLIC_FIELD_NAMES;

/// One of the things a `shell` call may ask for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Action {
    /// Run a command and observe it until it finishes or the yield time passes.
    Run,
    /// Send input to an interactive session.
    Interact,
    /// Stop an interactive session.
    Stop,
}

impl Action {
    /// Every action, in declaration order.
    pub const ALL: [Self; 3] = [Self::Run, Self::Interact, Self::Stop];

    /// The name this action is written under.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Run => "run",
            Self::Interact => "interact",
            Self::Stop => "stop",
        }
    }

    /// Reads an action by name.
    #[must_use]
    pub fn parse(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|action| action.label() == name)
    }
}

/// Which kind of shell a run asks for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ShellKind {
    /// A named program.
    Executable,
}

/// The shell a run executes under.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ShellInput {
    /// Which kind.
    pub kind: ShellKind,
    /// Where it lives.
    pub path: String,
    /// Whether to start it without reading the person's shell profile.
    #[serde(default)]
    pub clean_start: bool,
}

/// A key a call names in `keys`, rather than spelling its bytes in `chars`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Key {
    /// Enter.
    Enter,
    /// Escape.
    Esc,
    /// Tab.
    Tab,
    /// Backspace.
    Backspace,
    /// The up arrow.
    Up,
    /// The down arrow.
    Down,
    /// The left arrow.
    Left,
    /// The right arrow.
    Right,
    /// Control and C, which interrupts the foreground program.
    CtrlC,
    /// Control and D, which ends the input a program reads.
    CtrlD,
}

/// How the terminal takes one [`Key`].
enum KeyInput {
    Named(NamedKey),
    Control(ControlInput),
}

impl Key {
    /// Every key, in declaration order.
    pub const ALL: [Self; 10] = [
        Self::Enter,
        Self::Esc,
        Self::Tab,
        Self::Backspace,
        Self::Up,
        Self::Down,
        Self::Left,
        Self::Right,
        Self::CtrlC,
        Self::CtrlD,
    ];

    /// The name this key is written under.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Enter => "enter",
            Self::Esc => "esc",
            Self::Tab => "tab",
            Self::Backspace => "backspace",
            Self::Up => "up",
            Self::Down => "down",
            Self::Left => "left",
            Self::Right => "right",
            Self::CtrlC => "ctrl-c",
            Self::CtrlD => "ctrl-d",
        }
    }

    const fn terminal_input(self) -> KeyInput {
        match self {
            Self::Enter => KeyInput::Named(NamedKey::Enter),
            Self::Esc => KeyInput::Named(NamedKey::Escape),
            Self::Tab => KeyInput::Named(NamedKey::Tab),
            Self::Backspace => KeyInput::Named(NamedKey::Backspace),
            Self::Up => KeyInput::Named(NamedKey::ArrowUp),
            Self::Down => KeyInput::Named(NamedKey::ArrowDown),
            Self::Left => KeyInput::Named(NamedKey::ArrowLeft),
            Self::Right => KeyInput::Named(NamedKey::ArrowRight),
            Self::CtrlC => KeyInput::Control(ControlInput::CTRL_C),
            Self::CtrlD => KeyInput::Control(ControlInput::CTRL_D),
        }
    }
}

/// What the model sends the `shell` tool.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Input {
    /// What is being asked for.
    pub action: Action,
    /// What to run, for [`Action::Run`].
    pub command: Option<String>,
    /// Where it runs.
    pub cwd: Option<String>,
    /// Which startup files it reads.
    pub profile: Option<ShellProfile>,
    /// Which shell it runs under.
    pub shell: Option<ShellInput>,
    /// Whether the run uses a pseudo-terminal.
    #[serde(default)]
    pub tty: bool,
    /// How long to observe before returning as running, in milliseconds.
    #[serde(default = "default_yield_time_for_run")]
    pub yield_time_ms: u32,
    /// How long the command may run before it is stopped, in milliseconds.
    pub timeout_ms: Option<u64>,
    /// Whether to read the person's startup files afresh before this run.
    #[serde(default)]
    pub reload: bool,
    /// Which session, for [`Action::Interact`] and [`Action::Stop`].
    pub session_id: Option<String>,
    /// What to type, for [`Action::Interact`].
    pub chars: Option<String>,
    /// Which keys to press after typing `chars`, for [`Action::Interact`].
    #[serde(default)]
    pub keys: Vec<Key>,
    /// Whether to stop even when the session is still busy.
    #[serde(default)]
    pub force: bool,
}

fn default_yield_time_for_run() -> u32 {
    Input::default_yield_time(Action::Run)
}

impl Input {
    /// The yield time used when a shell call omits one.
    #[must_use]
    pub const fn default_yield_time(action: Action) -> u32 {
        match action {
            Action::Run => DEFAULT_YIELD_TIME_MS,
            Action::Interact => DEFAULT_WAIT_CEILING_MS,
            Action::Stop => 0,
        }
    }

    /// Whether the call types or presses anything, rather than only observing.
    #[must_use]
    pub fn sends_input(&self) -> bool {
        !self.keys.is_empty() || self.chars.as_deref().is_some_and(|text| !text.is_empty())
    }

    /// What to write to the terminal, in order: `chars` as typed, then `keys` one after another.
    #[must_use]
    pub fn writes(&self) -> Vec<WritePayload> {
        let mut writes = Vec::new();
        if let Some(text) = self.chars.as_deref().filter(|text| !text.is_empty()) {
            writes.push(WritePayload::Text(text.to_owned()));
        }
        for key in &self.keys {
            match (key.terminal_input(), writes.last_mut()) {
                (KeyInput::Named(named), Some(WritePayload::Keys(run))) => run.push(named),
                (KeyInput::Named(named), _) => writes.push(WritePayload::Keys(vec![named])),
                (KeyInput::Control(control), Some(WritePayload::Controls(run))) => run.push(control),
                (KeyInput::Control(control), _) => writes.push(WritePayload::Controls(vec![control])),
            }
        }
        writes
    }
}

#[cfg(test)]
mod tests;
