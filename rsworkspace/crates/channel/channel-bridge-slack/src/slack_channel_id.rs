#[cfg(test)]
mod tests;

/// A Slack conversation id (`C…` for a channel, `D…` for a direct message,
/// `G…` for a private group). Held inline rather than as a `String` because a
/// reply target travels by value, and Slack ids are short ASCII tokens.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub struct SlackChannelId {
    bytes: [u8; Self::MAX_LEN],
    len: u8,
}

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum SlackChannelIdError {
    #[error("Slack channel id is empty")]
    Empty,
    #[error("Slack channel id is longer than {max} characters")]
    TooLong { max: usize },
    #[error("Slack channel id contains {0:?}, which is not an ASCII letter or digit")]
    InvalidCharacter(char),
}

impl SlackChannelId {
    /// Longer than any id Slack issues, which run to a dozen characters.
    pub const MAX_LEN: usize = 24;

    pub fn new(raw: &str) -> Result<Self, SlackChannelIdError> {
        if raw.is_empty() {
            return Err(SlackChannelIdError::Empty);
        }
        if let Some(invalid) = raw.chars().find(|c| !c.is_ascii_alphanumeric()) {
            return Err(SlackChannelIdError::InvalidCharacter(invalid));
        }
        let too_long = SlackChannelIdError::TooLong { max: Self::MAX_LEN };
        let mut bytes = [0; Self::MAX_LEN];
        bytes
            .get_mut(..raw.len())
            .ok_or(too_long.clone())?
            .copy_from_slice(raw.as_bytes());
        Ok(Self {
            bytes,
            len: u8::try_from(raw.len()).map_err(|_| too_long)?,
        })
    }

    /// A direct message, which Slack ids with a leading `D`: with the bot for
    /// an event it receives, with anyone for a slash command.
    pub fn is_direct_message(&self) -> bool {
        self.as_str().starts_with('D')
    }

    pub fn as_str(&self) -> &str {
        // Constructed only from ASCII, so every prefix is valid UTF-8.
        std::str::from_utf8(&self.bytes[..usize::from(self.len)]).unwrap_or_default()
    }
}

impl std::fmt::Display for SlackChannelId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

impl std::fmt::Debug for SlackChannelId {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "SlackChannelId({})", self.as_str())
    }
}
