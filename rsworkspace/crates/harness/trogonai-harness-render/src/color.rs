//! A color the terminal is asked to paint with.

/// An eight-bit-per-channel color.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Rgb {
    red: u8,
    green: u8,
    blue: u8,
}

impl Rgb {
    /// A color from its three channels.
    #[must_use]
    pub const fn new(red: u8, green: u8, blue: u8) -> Self {
        Self { red, green, blue }
    }

    /// The red channel.
    #[must_use]
    pub const fn red(self) -> u8 {
        self.red
    }

    /// The green channel.
    #[must_use]
    pub const fn green(self) -> u8 {
        self.green
    }

    /// The blue channel.
    #[must_use]
    pub const fn blue(self) -> u8 {
        self.blue
    }
}
