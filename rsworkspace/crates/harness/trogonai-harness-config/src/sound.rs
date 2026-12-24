//! How loud the session is.

use std::fmt;

/// How loud the session is.
///
/// That is why [`Self::CHOICES`] is not every variant.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Hash)]
pub enum SoundLevel {
    /// Silent.
    Off,
    /// The usual sounds.
    #[default]
    On,
    /// Every sound.
    Max,
    /// The notification switches say something none of the above says.
    Custom,
}

impl SoundLevel {
    /// The levels a person can cycle through, in the order they are offered.
    pub const CHOICES: [Self; 3] = [Self::Off, Self::On, Self::Max];

    /// How this level is written and shown.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::On => "on",
            Self::Max => "max",
            Self::Custom => "custom",
        }
    }

    /// The level two notification switches add up to.
    ///
    /// Neither switch on is silence. Both on is the usual level, or every sound
    /// when `max` is set. One on and the other off is a pair of settings no
    /// single level describes, which is [`Self::Custom`].
    #[must_use]
    pub const fn from_notifications(turn_end: bool, attention_required: bool, max: bool) -> Self {
        match (turn_end, attention_required) {
            (false, false) => Self::Off,
            (true, true) => {
                if max {
                    Self::Max
                } else {
                    Self::On
                }
            }
            _ => Self::Custom,
        }
    }
}

impl fmt::Display for SoundLevel {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(self.label())
    }
}

#[cfg(test)]
mod tests;
