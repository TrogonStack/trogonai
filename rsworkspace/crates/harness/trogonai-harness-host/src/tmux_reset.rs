//! Resetting a tmux pane's screen and scrollback around a terminal reset.

use crate::env::Environment;
use crate::process::{Command, ProcessError, ProcessSpawn};
use crate::terminal_output::TerminalOutput;
use crate::trace::Tracer;
use crate::{clock::Timer, trace_log};

mod constants;
use constants::{
    MODE_SAFE_HISTORY_CLEAR, SCREEN_CLEAR_ATTEMPTS, SCREEN_CLEAR_POLL_INTERVAL, TMUX_ENV, TMUX_PANE_ENV,
    TMUX_RESET_SEQUENCE,
};

/// A `tmux` invocation that could not be run, or ran and refused.
#[derive(Debug, thiserror::Error)]
enum TmuxCommandError {
    /// The process could not be started or waited on.
    #[error("could not run: {0}")]
    Spawn(#[from] ProcessError),
    /// It ran and exited with a failure.
    #[error("exited with a failure")]
    Failed,
}

/// Resets a tmux pane's screen and scrollback history, if one is attached.
pub async fn clear_tmux_screen_and_history(
    output: &dyn TerminalOutput,
    process: &dyn ProcessSpawn,
    timer: &dyn Timer,
    environment: &dyn Environment,
    tracer: &Tracer,
) {
    if environment.var(TMUX_ENV).is_none() {
        return;
    }
    let Some(pane) = environment.var(TMUX_PANE_ENV) else {
        return;
    };

    if let Err(error) = output.write_all(TMUX_RESET_SEQUENCE) {
        trace_log!(tracer, "resize", "tmux_clear_screen_failed pane={pane} err={error}");
        return;
    }

    wait_for_tmux_screen_clear(process, timer, tracer, &pane).await;
    clear_tmux_history_for_pane(process, tracer, &pane).await;
}

/// Polls the pane until it reports blank, or gives up.
async fn wait_for_tmux_screen_clear(process: &dyn ProcessSpawn, timer: &dyn Timer, tracer: &Tracer, pane: &str) {
    for attempt in 0..SCREEN_CLEAR_ATTEMPTS {
        match tmux_screen_is_clear(process, pane).await {
            Ok(true) => return,
            Ok(false) => {}
            Err(error) => {
                trace_log!(
                    tracer,
                    "resize",
                    "tmux_clear_screen_check_failed pane={pane} err={error}"
                );
                return;
            }
        }
        if attempt + 1 < SCREEN_CLEAR_ATTEMPTS {
            timer.sleep(SCREEN_CLEAR_POLL_INTERVAL).await;
        }
    }
    trace_log!(tracer, "resize", "tmux_clear_screen_timeout pane={pane}");
}

/// Whether the pane currently holds nothing but blank rows.
async fn tmux_screen_is_clear(process: &dyn ProcessSpawn, pane: &str) -> Result<bool, TmuxCommandError> {
    let output = process
        .run(Command::new("tmux").arg("capture-pane").arg("-p").arg("-t").arg(pane))
        .await?;
    if !output.status.is_success() {
        return Err(TmuxCommandError::Failed);
    }
    Ok(trim_tmux_capture(&output.stdout).is_empty())
}

/// Clears the pane's scrollback, logging whichever way it ends.
async fn clear_tmux_history_for_pane(process: &dyn ProcessSpawn, tracer: &Tracer, pane: &str) {
    if let Err(error) = run_tmux_history_clear(process, pane).await {
        trace_log!(tracer, "resize", "tmux_clear_history_failed pane={pane} err={error}");
        return;
    }
    trace_log!(tracer, "resize", "tmux_clear_history_complete pane={pane}");
}

/// Clears `pane`'s history, leaving any tmux mode it is in untouched.
async fn run_tmux_history_clear(process: &dyn ProcessSpawn, pane: &str) -> Result<(), TmuxCommandError> {
    let output = process
        .run(
            Command::new("tmux")
                .arg("run-shell")
                .arg("-C")
                .arg("-t")
                .arg(pane)
                .arg(MODE_SAFE_HISTORY_CLEAR),
        )
        .await?;
    if !output.status.is_success() {
        return Err(TmuxCommandError::Failed);
    }
    Ok(())
}

/// `str::trim` trims Unicode whitespace and requires valid UTF-8; a captured
/// pane is neither guaranteed nor required to be.
fn trim_tmux_capture(bytes: &[u8]) -> &[u8] {
    let is_trimmed = |byte: &u8| matches!(byte, b' ' | b'\t' | b'\r' | b'\n');
    let start = bytes.iter().position(|byte| !is_trimmed(byte));
    let Some(start) = start else {
        return &[];
    };
    let end = bytes
        .iter()
        .rposition(|byte| !is_trimmed(byte))
        .map_or(start, |index| index + 1);
    &bytes[start..end]
}

#[cfg(test)]
mod tests;
