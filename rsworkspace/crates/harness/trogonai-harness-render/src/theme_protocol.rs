//! Working out whether the terminal trogonai is drawing on is light or dark, and
//! what it will do with a truecolor escape.
//!
//! Every function here is a parser over bytes a terminal or an environment variable handed over, so none of them reads or writes anything: sending the query and collecting the reply is [`crate::theme_detection`]'s job.

use crate::color::Rgb;

/// What the terminal answered when asked for its background.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Background {
    light: bool,
    rgb: Rgb,
}

impl Background {
    /// Whether this background is light enough to draw dark text on.
    #[must_use]
    pub const fn is_light(self) -> bool {
        self.light
    }

    /// The background color itself, which trogonai shades its bars from.
    #[must_use]
    pub const fn rgb(self) -> Rgb {
        self.rgb
    }
}

/// Whether a primary device attributes reply is complete, could still
/// become one, or never will be.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ResponseStatus {
    /// The bytes so far are not, and cannot become, that reply.
    Invalid,
    /// The bytes so far could still become that reply.
    Pending,
    /// The reply arrived in full.
    Complete,
}

mod constants;
use constants::{APPLE_TERMINAL, COLORTERM, PRIMARY_DEVICE_ATTRIBUTES_PREFIX};

/// Classifies a primary device attributes reply (`ESC [ ? Ps ; ... c`).
///
/// Every terminal answers that query, so trogonai sends it as a fence after a query the terminal may
/// ignore.
#[must_use]
pub fn classify_primary_device_attributes(bytes: &[u8]) -> ResponseStatus {
    if PRIMARY_DEVICE_ATTRIBUTES_PREFIX.starts_with(bytes) {
        return ResponseStatus::Pending;
    }
    if !bytes.starts_with(PRIMARY_DEVICE_ATTRIBUTES_PREFIX) {
        return ResponseStatus::Invalid;
    }

    let parameters = &bytes[PRIMARY_DEVICE_ATTRIBUTES_PREFIX.len()..];
    let mut expect_digit = true;
    for (index, &byte) in parameters.iter().enumerate() {
        if byte.is_ascii_digit() {
            expect_digit = false;
            continue;
        }
        if byte == b';' && !expect_digit {
            expect_digit = true;
            continue;
        }
        if byte == b'c' {
            return if !expect_digit && index + 1 == parameters.len() {
                ResponseStatus::Complete
            } else {
                ResponseStatus::Invalid
            };
        }
        return ResponseStatus::Invalid;
    }
    ResponseStatus::Pending
}

/// Where a complete primary device attributes reply starts, when `bytes`
/// ends with one.
#[must_use]
pub fn trailing_primary_device_attributes(bytes: &[u8]) -> Option<usize> {
    let prefix_len = PRIMARY_DEVICE_ATTRIBUTES_PREFIX.len();
    let start = (0..=bytes.len().saturating_sub(prefix_len))
        .rev()
        .find(|&index| bytes[index..].starts_with(PRIMARY_DEVICE_ATTRIBUTES_PREFIX))?;
    if classify_primary_device_attributes(&bytes[start..]) == ResponseStatus::Complete {
        Some(start)
    } else {
        None
    }
}

/// Reads a terminal's reply to an OSC 11 background query.
///
/// The reply is `\x1b]11;rgb:` followed by three slash-separated hexadecimal channels, terminated by either `\x1b\\` or a bare `\x07`, and terminals differ in how many hexadecimal digits per channel they answer with.
#[must_use]
pub fn parse_osc11_response(bytes: &[u8]) -> Option<Background> {
    const PREFIX: &[u8] = b"\x1b]11;rgb:";

    let rest = bytes.strip_prefix(PREFIX)?;
    let body = rest.strip_suffix(b"\x1b\\").or_else(|| rest.strip_suffix(b"\x07"))?;
    if body.is_empty() {
        return None;
    }

    let mut parts = body.split(|byte| *byte == b'/');
    let mut components = [0u32; 3];
    for component in &mut components {
        *component = normalize_osc11_component(parts.next()?)?;
    }
    if parts.next().is_some() {
        return None;
    }

    let luminance = (components[0] * 299 + components[1] * 587 + components[2] * 114) / 1000;
    Some(Background {
        light: luminance > 32768,
        rgb: Rgb::new(
            u8::try_from(components[0] >> 8).unwrap_or(u8::MAX),
            u8::try_from(components[1] >> 8).unwrap_or(u8::MAX),
            u8::try_from(components[2] >> 8).unwrap_or(u8::MAX),
        ),
    })
}

/// Whether this terminal renders a `38;2` truecolor escape as asked.
///
/// Terminal.app is the one mainstream terminal that quantizes those colors itself; every other target either sets `COLORTERM` or renders RGB exactly, so the answer is yes unless the terminal names itself as that one and has not said otherwise.
#[must_use]
pub fn truecolor_supported_for_values(colorterm: Option<&str>, term_program: Option<&str>) -> bool {
    if let Some(value) = colorterm
        && (value.contains(COLORTERM) || value.contains("24bit"))
    {
        return true;
    }
    term_program != Some(APPLE_TERMINAL)
}

/// Whether `COLORFGBG` names a light background.
///
/// The variable is semicolon-separated with the background color last, however many fields
/// precede it, and the low eight ANSI colors are the dark half of the palette.
#[must_use]
pub fn parse_color_fg_bg_light(colorfgbg: &str) -> bool {
    let Some((_, background)) = colorfgbg.rsplit_once(';') else {
        return false;
    };
    background.parse::<u8>().is_ok_and(|background| background >= 8)
}

/// Widens one hexadecimal channel of an OSC 11 reply to sixteen bits.
///
/// A terminal may answer with one, two, three or four digits per channel, and `f`, `ff`, `fff` and `ffff` all mean fully on.
fn normalize_osc11_component(part: &[u8]) -> Option<u32> {
    if part.is_empty() || part.len() > 4 {
        return None;
    }
    let digits = core::str::from_utf8(part).ok()?;
    let value = u32::from_str_radix(digits, 16).ok()?;
    // Four digits is already sixteen bits, so `maximum` is `0xffff` and this
    // is the identity; fewer digits scale up. `value * 0xffff` peaks at
    // `0xffff * 0xffff`, which is the largest product a `u32` holds.
    let maximum = (1u32 << (part.len() * 4)) - 1;
    Some(value * 0xffff / maximum)
}

#[cfg(test)]
mod tests;
