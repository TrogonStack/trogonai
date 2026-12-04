#[cfg(test)]
mod tests;

/// A bot token that cannot be blank.
///
/// Blank is rejected because "unset" reaches a process as the empty string more
/// often than as an absent variable: Compose renders `"${TELEGRAM_BOT_TOKEN:-}"`
/// that way, and so does a Kubernetes secret reference to a missing key. Reading
/// that as present would boot the bridge on a token that only fails later, on
/// the first API call, with nothing at startup to say why.
#[derive(Clone, PartialEq, Eq)]
pub struct BotToken(String);

#[derive(Debug, thiserror::Error)]
#[error("bot token is blank")]
pub struct BlankBotTokenError;

impl BotToken {
    /// Surrounding whitespace is trimmed rather than rejected: a token read
    /// from a file or a heredoc almost always arrives with a trailing newline,
    /// and the platform would reject it with no hint as to which byte was wrong.
    pub fn new(raw: impl AsRef<str>) -> Result<Self, BlankBotTokenError> {
        let trimmed = raw.as_ref().trim();
        if trimmed.is_empty() {
            return Err(BlankBotTokenError);
        }
        Ok(Self(trimmed.to_string()))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// Redacted, and deliberately without a `Display`: a config struct is exactly
/// the kind of value that ends up in a debug log.
impl std::fmt::Debug for BotToken {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("BotToken(redacted)")
    }
}
