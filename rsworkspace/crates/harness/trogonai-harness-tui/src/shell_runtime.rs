//! Shell-level terminal capability selection and protocol requests.
//!
//! Rust keeps platform access behind host traits, so this module contains only the policy and
//! protocol bytes while the supplied host performs the write.

use trogonai_harness_host::env::Environment;
use trogonai_harness_host::terminal_output::{TerminalOutput, TerminalOutputError};
use trogonai_harness_render::terminal::{
    THEME_BACKGROUND_QUERY_WITH_FENCE, THEME_COLOR_SCHEME_QUERY, THEME_NOTIFICATION_ENABLE_SEQUENCE,
    THEME_RESPONSE_FENCE_QUERY,
};

use crate::cursor_probe::{Protocol, query_bytes};

/// Detects whether terminal frames should use synchronized updates.
#[must_use]
pub fn detect_sync_updates_enabled(environment: &dyn Environment) -> bool {
    let override_value = environment
        .var("TROGONAI_AGENT_SYNC_UPDATES")
        .or_else(|| environment.var("FLASH_SYNC_UPDATES"));
    sync_updates_enabled_for_values(override_value.as_deref(), environment.var("TERM").as_deref())
}

/// Detects whether terminal history resets should use RIS.
#[must_use]
pub fn detect_history_reset_uses_ris(environment: &dyn Environment) -> bool {
    history_reset_uses_ris_for_values(
        environment.var("TERM_PROGRAM").as_deref(),
        environment.var("TMUX").as_deref(),
    )
}

/// Writes the cursor-position probe used by resize observation.
pub fn request_resize_cursor_position(
    output: &dyn TerminalOutput,
    protocol: Protocol,
) -> Result<(), TerminalOutputError> {
    output.write_all(query_bytes(protocol).as_bytes())
}

/// Enables terminal theme-change notifications.
pub fn enable_theme_notifications(output: &dyn TerminalOutput) -> Result<(), TerminalOutputError> {
    output.write_all(THEME_NOTIFICATION_ENABLE_SEQUENCE.as_bytes())
}

/// Requests the terminal's light-or-dark color scheme.
pub fn request_theme_color_scheme(output: &dyn TerminalOutput) -> Result<(), TerminalOutputError> {
    output.write_all(THEME_COLOR_SCHEME_QUERY.as_bytes())
}

/// Writes a primary-device-attributes query as a response fence.
pub fn request_theme_response_fence(output: &dyn TerminalOutput) -> Result<(), TerminalOutputError> {
    output.write_all(THEME_RESPONSE_FENCE_QUERY.as_bytes())
}

/// Requests the terminal background followed by a response fence.
pub fn request_theme_background(output: &dyn TerminalOutput) -> Result<(), TerminalOutputError> {
    output.write_all(THEME_BACKGROUND_QUERY_WITH_FENCE.as_bytes())
}

fn sync_updates_enabled_for_values(override_value: Option<&str>, term: Option<&str>) -> bool {
    if let Some(value) = override_value {
        if ["0", "false", "off"]
            .iter()
            .any(|candidate| value.eq_ignore_ascii_case(candidate))
        {
            return false;
        }
        if ["1", "true", "on"]
            .iter()
            .any(|candidate| value.eq_ignore_ascii_case(candidate))
        {
            return true;
        }
    }
    term != Some("dumb")
}

fn history_reset_uses_ris_for_values(term_program: Option<&str>, tmux: Option<&str>) -> bool {
    tmux.is_none() && term_program == Some("Apple_Terminal")
}

#[cfg(test)]
#[path = "shell_runtime_tests.rs"]
mod tests;
