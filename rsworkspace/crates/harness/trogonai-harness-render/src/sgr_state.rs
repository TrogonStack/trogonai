//! Tracking and restoration of terminal SGR attributes.

use trogonai_harness_text::theme;

mod constants;
use constants::FOREGROUND_CAPACITY;

/// A foreground open the tracker can restore. Theme-owned inline code and link colors
/// re-resolve at restore time so a live theme flip retints mid-stream; any other color
/// restores with its original bytes.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
enum Foreground {
    #[default]
    None,
    InlineCode,
    Link,
    Other {
        bytes: [u8; FOREGROUND_CAPACITY],
        len: u8,
    },
}

impl Foreground {
    fn other(sequence: &[u8]) -> Option<Self> {
        let len = u8::try_from(sequence.len()).ok()?;
        let mut bytes = [0; FOREGROUND_CAPACITY];
        bytes.get_mut(..sequence.len())?.copy_from_slice(sequence);
        Some(Self::Other { bytes, len })
    }
}

/// Terminal SGR attributes that must be restored before the next rendered chunk.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SgrState {
    bold: bool,
    dim: bool,
    italic: bool,
    underline: bool,
    strike: bool,
    foreground: Foreground,
}

impl SgrState {
    /// No attribute active.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            bold: false,
            dim: false,
            italic: false,
            underline: false,
            strike: false,
            foreground: Foreground::None,
        }
    }

    /// The SGR openers for active attributes.
    #[must_use]
    pub fn opens(self) -> String {
        let mut buffer = [0; 128];
        let written = self.write_opens(&mut buffer);
        String::from_utf8_lossy(&buffer[..written]).into_owned()
    }

    /// Returns whether bold text is active.
    #[must_use]
    pub const fn is_bold(self) -> bool {
        self.bold
    }

    /// Returns whether any tracked attribute is active.
    #[must_use]
    pub fn is_active(self) -> bool {
        self.bold || self.dim || self.italic || self.underline || self.strike || self.foreground != Foreground::None
    }

    /// Updates tracked attributes from one complete SGR sequence.
    pub fn apply(&mut self, sequence: &[u8]) {
        let Some(body) = sequence.strip_prefix(b"\x1b[").and_then(|body| body.strip_suffix(b"m")) else {
            return;
        };

        match body {
            b"" | b"0" => *self = Self::default(),
            b"22" => {
                self.bold = false;
                self.dim = false;
            }
            b"23" => self.italic = false,
            b"24" => self.underline = false,
            b"29" => self.strike = false,
            b"39" => self.foreground = Foreground::None,
            _ => {
                self.apply_attributes(body);
                if has_foreground_color(body) {
                    let active = theme::current();
                    if sequence == active.inline_code_open.as_bytes() {
                        self.foreground = Foreground::InlineCode;
                    } else if sequence == active.link_style.as_bytes() {
                        self.foreground = Foreground::Link;
                    } else if let Some(other) = Foreground::other(sequence) {
                        self.foreground = other;
                    }
                }
            }
        }
    }

    fn apply_attributes(&mut self, body: &[u8]) {
        let mut parameters = body.split(|byte| *byte == b';');
        while let Some(parameter) = parameters.next() {
            match parameter {
                b"38" | b"48" => {
                    let skipped = match parameters.next() {
                        Some(b"2") => 3,
                        Some(_) => 1,
                        None => 0,
                    };
                    parameters.by_ref().take(skipped).for_each(drop);
                }
                b"1" => self.bold = true,
                b"2" => self.dim = true,
                b"3" => self.italic = true,
                b"4" => self.underline = true,
                b"9" => self.strike = true,
                _ => {}
            }
        }
    }

    /// Writes the SGR openers for active attributes and returns bytes written.
    pub fn write_opens(self, buffer: &mut [u8]) -> usize {
        fn append(buffer: &mut [u8], position: &mut usize, source: &[u8]) {
            let Some(end) = position.checked_add(source.len()) else {
                return;
            };
            if end <= buffer.len() {
                buffer[*position..end].copy_from_slice(source);
                *position = end;
            }
        }

        let mut position = 0;
        if self.bold {
            append(buffer, &mut position, b"\x1b[1m");
        }
        if self.dim {
            append(buffer, &mut position, b"\x1b[2m");
        }
        if self.italic {
            append(buffer, &mut position, b"\x1b[3m");
        }
        if self.underline {
            append(buffer, &mut position, b"\x1b[4m");
        }
        if self.strike {
            append(buffer, &mut position, b"\x1b[9m");
        }
        match self.foreground {
            Foreground::None => {}
            Foreground::InlineCode => append(buffer, &mut position, theme::current().inline_code_open.as_bytes()),
            Foreground::Link => append(buffer, &mut position, theme::current().link_style.as_bytes()),
            Foreground::Other { bytes, len } => {
                append(buffer, &mut position, &bytes[..usize::from(len)]);
            }
        }
        position
    }
}

fn has_foreground_color(body: &[u8]) -> bool {
    body.split(|byte| *byte == b';').any(|parameter| {
        parameter == b"38"
            || std::str::from_utf8(parameter)
                .ok()
                .and_then(|text| text.parse::<u8>().ok())
                .is_some_and(|value| (30..=37).contains(&value) || (90..=97).contains(&value))
    })
}

#[cfg(test)]
mod tests;
