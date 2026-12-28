use std::fmt;

#[derive(Debug, thiserror::Error, Clone, PartialEq, Eq)]
#[error("channel post text is invalid")]
pub(crate) struct ChannelTextError;

/// Channel post body. Debug never includes the text.
pub(crate) struct ChannelPostText(String);

impl ChannelPostText {
    pub(crate) const MAX_BYTES: usize = 2048;

    pub(crate) fn new(text: String) -> Result<Self, ChannelTextError> {
        if text.trim().is_empty() || text.len() > Self::MAX_BYTES {
            return Err(ChannelTextError);
        }
        Ok(Self(text))
    }

    pub(crate) fn into_string(self) -> String {
        self.0
    }
}

impl fmt::Debug for ChannelPostText {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("ChannelPostText")
            .field("utf8_bytes", &self.0.len())
            .finish_non_exhaustive()
    }
}

#[cfg(test)]
mod tests;
