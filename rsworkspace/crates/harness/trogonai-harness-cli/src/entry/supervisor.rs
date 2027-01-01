//! Independent deadline for the dedicated hosted process, including synchronous compilation.

use std::num::NonZeroU64;
use std::process::ExitCode;
use std::sync::mpsc::{self, RecvTimeoutError};
use std::time::{Duration, Instant};

use trogonai_harness_host::Environment;
use trogonai_harness_host_native::ProcessEnvironment;

use super::constants::{
    HOSTED_COMPONENT_VARIABLE, HOSTED_POLICY_VARIABLE, HOSTED_PROCESS_DEFAULT_MS, HOSTED_PROCESS_TIMEOUT,
};
use crate::hook_component_selection::hosted::HOSTED_VARIABLE;
use crate::surface::run::write_real_stderr;

/// Run only in the dedicated CLI process. Expiry terminates the entire process with status 124.
pub fn run() -> ExitCode {
    let timeout = match process_timeout(&ProcessEnvironment) {
        Ok(Some(timeout)) => timeout,
        Ok(None) => return super::hosted::run(),
        Err(()) => return invalid_timeout(),
    };
    let Some(deadline) = Instant::now().checked_add(timeout) else {
        return invalid_timeout();
    };
    let (running, stopped) = mpsc::sync_channel::<()>(0);
    let watchdog = std::thread::Builder::new()
        .name("hosted-supervisor".into())
        .spawn(move || {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if stopped.recv_timeout(remaining) == Err(RecvTimeoutError::Timeout) {
                // Stdio may be blocked by the client. Never wait for it to report expiry.
                std::process::exit(124);
            }
        });
    let Ok(watchdog) = watchdog else {
        let _ = write_real_stderr("hosted-acp: cannot start process supervisor\n");
        return ExitCode::FAILURE;
    };
    let result = super::hosted::run();
    drop(running);
    if watchdog.join().is_err() {
        return ExitCode::FAILURE;
    }
    if Instant::now() >= deadline {
        return ExitCode::from(124);
    }
    result
}

fn process_timeout(environment: &dyn Environment) -> Result<Option<Duration>, ()> {
    if environment.contains(HOSTED_PROCESS_TIMEOUT) {
        return environment
            .var(HOSTED_PROCESS_TIMEOUT)
            .filter(|raw| raw.bytes().all(|byte| byte.is_ascii_digit()))
            .and_then(|raw| raw.parse::<NonZeroU64>().ok())
            .map(|millis| Some(Duration::from_millis(millis.get())))
            .ok_or(());
    }
    let loads_component = [HOSTED_COMPONENT_VARIABLE, HOSTED_VARIABLE, HOSTED_POLICY_VARIABLE]
        .iter()
        .any(|name| environment.contains(name));
    Ok(loads_component.then_some(Duration::from_millis(HOSTED_PROCESS_DEFAULT_MS)))
}

fn invalid_timeout() -> ExitCode {
    let _ = write_real_stderr(&format!(
        "hosted-acp: {HOSTED_PROCESS_TIMEOUT} must be a positive, representable duration in milliseconds\n"
    ));
    ExitCode::FAILURE
}

#[cfg(test)]
mod tests;
