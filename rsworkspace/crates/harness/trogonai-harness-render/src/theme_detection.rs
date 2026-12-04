//! Working out whether to draw trogonai light or dark, before drawing anything.
//!
//! There are three ways to find out and they are tried in order of how much they can be trusted: what the person said, what the terminal answers when asked, and what `COLORFGBG` implies.

use core::time::Duration;

use trogonai_harness_host::clock::Clock;
use trogonai_harness_host::env::Environment;
use trogonai_harness_host::terminal_input::{PollTimeout, TerminalInput};
use trogonai_harness_host::terminal_output::TerminalOutput;

use crate::color::Rgb;
use crate::terminal::THEME_BACKGROUND_QUERY_WITH_FENCE;
use crate::theme_protocol::{self, Background};

/// What the terminal answered when asked for its background.
pub type TerminalBackground = Background;

mod constants;
use constants::{BACKGROUND_QUERY_TIMEOUT, COLORFGBG_VARIABLE, REPLY_LIMIT, THEME_VARIABLE};

/// Which theme trogonai settled on, and the background color it read that from.
///
/// The color is absent for every answer that did not come from the terminal itself, because there was no color involved in reaching it: an override and a `COLORFGBG` reading both say light or dark and nothing more, and trogonai shades its bars from a real background or not at all.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Detection {
    light: bool,
    rgb: Option<Rgb>,
}

impl Detection {
    /// Whether to draw for a light terminal.
    #[must_use]
    pub const fn is_light(self) -> bool {
        self.light
    }

    /// The background color, when the terminal named one.
    #[must_use]
    pub const fn rgb(self) -> Option<Rgb> {
        self.rgb
    }
}

/// Whether the person has said outright which theme they want.
///
/// `TROGONAI_AGENT_THEME` set to anything other than `light` or `dark`, in any case, is not an answer, and detection carries on as though it were unset.
#[must_use]
pub fn explicit_theme_override(environment: &dyn Environment) -> Option<bool> {
    let value = environment.var(THEME_VARIABLE)?;
    if value.eq_ignore_ascii_case("light") {
        Some(true)
    } else if value.eq_ignore_ascii_case("dark") {
        Some(false)
    } else {
        None
    }
}

/// Names a custom theme file under `~/.trogonai-agent/themes/<name>.json`.
///
/// Light/dark overrides return `None` so custom theme names do not collide with the builtin pin values.
#[must_use]
pub fn explicit_theme_name(environment: &dyn Environment) -> Option<String> {
    let value = environment.var(THEME_VARIABLE)?;
    if value.is_empty() || explicit_theme_override(environment).is_some() {
        return None;
    }
    Some(value)
}

/// Everything asking the terminal about its theme needs.
///
/// Injected terminal and clock capabilities let the exchange run against deterministic hosts.
pub struct ThemeProbe<'a> {
    /// Where `TROGONAI_AGENT_THEME` and `COLORFGBG` are read from.
    pub environment: &'a dyn Environment,
    /// What the query's deadline is measured against.
    pub clock: &'a dyn Clock,
    /// Where the terminal's reply arrives.
    pub input: &'a dyn TerminalInput,
    /// Where the query is sent.
    pub output: &'a dyn TerminalOutput,
}

impl ThemeProbe<'_> {
    /// Settles which theme to draw for.
    ///
    /// One probe derives both light-or-dark and the color trogonai shades its bars from, which is why the terminal is asked before `COLORFGBG` is read rather than after: `COLORFGBG` cannot answer the second question at all.
    ///
    /// No `cfg` stands in for that here: a host with no terminal reports so from [`TerminalOutput::write_all`], the query goes nowhere, and detection falls through to the same dark answer.
    #[must_use]
    pub fn detect_theme(&self) -> Detection {
        if let Some(light) = explicit_theme_override(self.environment) {
            return Detection { light, rgb: None };
        }

        if let Some(background) = self.query_terminal_background() {
            return Detection {
                light: background.is_light(),
                rgb: Some(background.rgb()),
            };
        }

        if let Some(colorfgbg) = self.environment.var(COLORFGBG_VARIABLE)
            && theme_protocol::parse_color_fg_bg_light(&colorfgbg)
        {
            return Detection { light: true, rgb: None };
        }

        Detection {
            light: false,
            rgb: None,
        }
    }

    /// Asks the terminal for its background and reads the reply.
    ///
    /// The query carries a primary device attributes fence behind it, so a
    /// terminal that answers both costs one round trip rather than the
    /// whole deadline; the deadline stays as a fallback for a terminal that
    /// answers neither query.
    fn query_terminal_background(&self) -> Option<TerminalBackground> {
        self.output
            .write_all(THEME_BACKGROUND_QUERY_WITH_FENCE.as_bytes())
            .ok()?;

        let mut reply = [0u8; REPLY_LIMIT];
        let mut len = 0;
        let deadline = self.clock.elapsed() + BACKGROUND_QUERY_TIMEOUT;

        while len < reply.len() {
            let now = self.clock.elapsed();
            let Some(remaining) = deadline.checked_sub(now) else {
                break;
            };
            if remaining.is_zero() {
                break;
            }

            let poll = self.input.poll_input(PollTimeout::Until(remaining)).ok()?;
            if poll.is_closed() || !poll.is_readable() {
                break;
            }

            let read = self.input.read(&mut reply[len..=len]).ok()?;
            if read == 0 {
                break;
            }
            len += read;

            match fenced_background_reply(&reply[..len]) {
                FencedReply::Pending => {}
                FencedReply::Done(background) => return background,
            }
        }

        theme_protocol::parse_osc11_response(&reply[..len])
    }
}

/// Whether the bytes read so far carry the fence that ends the background
/// probe, and the background reply that preceded it, if any.
enum FencedReply {
    Pending,
    /// The fence arrived; `None` when no background reply preceded it.
    Done(Option<TerminalBackground>),
}

fn fenced_background_reply(bytes: &[u8]) -> FencedReply {
    if bytes.last().copied() != Some(b'c') {
        return FencedReply::Pending;
    }
    let Some(fence_start) = theme_protocol::trailing_primary_device_attributes(bytes) else {
        return FencedReply::Pending;
    };
    FencedReply::Done(theme_protocol::parse_osc11_response(&bytes[..fence_start]))
}

#[cfg(test)]
mod tests;
