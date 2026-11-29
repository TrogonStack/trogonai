#[cfg(test)]
mod tests;

/// Who may open a chat the bridge has no principal for: a group, a channel, a
/// guild, anything where the chat and the person speaking are two endpoints.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum GroupAdmission {
    /// A sender who is already linked (as their own direct messages are) links
    /// the chat to themselves by speaking there. Someone trusted adding the bot
    /// to a room is what makes the room trusted; a stranger still cannot open
    /// one.
    #[default]
    LinkedSender,
    /// Only a chat linked out of band is answered.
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
