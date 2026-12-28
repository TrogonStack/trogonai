use std::fmt;

use serde::{Deserialize, Serialize};

use crate::CommandError;

/// A program and its arguments. The program is not empty, and nothing holds a NUL byte, which no Linux argument can
/// carry. `Debug` hides the text because arguments can be secrets.
#[derive(Clone, Eq, PartialEq, Serialize, Deserialize)]
#[serde(try_from = "Vec<String>", into = "Vec<String>")]
pub struct Command(Vec<String>);

impl Command {
    pub fn new(argv: impl IntoIterator<Item = impl Into<String>>) -> Result<Self, CommandError> {
        let argv: Vec<String> = argv.into_iter().map(Into::into).collect();
        if argv.first().is_none_or(String::is_empty) {
            return Err(CommandError::NoProgram);
        }
        if argv.iter().any(|arg| arg.contains('\0')) {
            return Err(CommandError::Nul);
        }
        Ok(Self(argv))
    }

    pub fn argv(&self) -> &[String] {
        &self.0
    }
}

impl TryFrom<Vec<String>> for Command {
    type Error = CommandError;

    fn try_from(argv: Vec<String>) -> Result<Self, Self::Error> {
        Self::new(argv)
    }
}

impl From<Command> for Vec<String> {
    fn from(command: Command) -> Self {
        command.0
    }
}

impl fmt::Debug for Command {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Command({} arguments)", self.0.len())
    }
}
