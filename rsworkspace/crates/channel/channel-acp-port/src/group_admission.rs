#[cfg(test)]
mod tests;

/// Who may open a chat the bridge has no principal for: a group, a channel, a
/// guild, anything where the chat and the person speaking are two endpoints.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum GroupAdmission {
    /// A sender who is already linked (as their own direct messages are) opens
    /// the room by speaking there: it is linked in its own name, with that
    /// sender recorded as who opened it, and everyone in it is answered. Opt
    /// in: anyone linked speaking in any room the bot was added to, by whoever
    /// added it, opens it.
    LinkedSender,
    /// Only a room linked out of band is answered.
    #[default]
    Manual,
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{0:?} is not a group admission policy (linked-sender or manual)")]
pub struct GroupAdmissionError(String);

impl std::str::FromStr for GroupAdmission {
    type Err = GroupAdmissionError;

    fn from_str(raw: &str) -> Result<Self, Self::Err> {
        match raw {
            "linked-sender" => Ok(Self::LinkedSender),
            "manual" => Ok(Self::Manual),
            other => Err(GroupAdmissionError(other.to_string())),
        }
    }
}
