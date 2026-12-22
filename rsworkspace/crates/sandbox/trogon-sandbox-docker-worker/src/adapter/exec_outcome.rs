use bollard::models::ExecInspectResponse;
use trogon_sandbox_contract::UnixSignal;

use super::constants::MAX_FAMILY_MEMBERS;

/// A live process of a command, pinned by its PID and `/proc` start time.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) struct FamilyMember {
    pub(super) pid: u32,
    pub(super) start_time: u64,
}

impl FamilyMember {
    pub(super) fn token(self) -> String {
        format!("{}:{}", self.pid, self.start_time)
    }
}

pub(super) enum SignalScan {
    Signaled {
        survivors: Vec<FamilyMember>,
    },
    Nothing,
    /// The sealed census retired every visible family member, but a process the launch could have
    /// created hides its environment: absence cannot be proven, so a destroyed-custody takeover must
    /// not settle on it. Only the sealed retirement census produces this; the shell scan never does.
    RetiredUnprovable,
    Unconfirmed {
        message: String,
        survivors: Vec<FamilyMember>,
    },
}

/// Parses the `PID START` lines a signal or family probe script prints.
pub(super) fn parse_family_output(stdout: &[u8]) -> anyhow::Result<Vec<FamilyMember>> {
    let text = std::str::from_utf8(stdout).map_err(|_| anyhow::anyhow!("process scan output is not UTF-8"))?;
    let mut members = Vec::new();
    for line in text.lines().map(str::trim).filter(|line| !line.is_empty()) {
        let mut fields = line.split_whitespace();
        let pid = fields
            .next()
            .ok_or_else(|| anyhow::anyhow!("process scan output is missing a pid"))?
            .parse::<u32>()?;
        let start_time = fields
            .next()
            .ok_or_else(|| anyhow::anyhow!("process scan output is missing a start time"))?
            .parse::<u64>()?;
        if pid <= 1 || start_time == 0 || fields.next().is_some() || members.len() >= MAX_FAMILY_MEMBERS {
            anyhow::bail!("process scan output has an invalid or excessive process identity");
        }
        let member = FamilyMember { pid, start_time };
        if !members.contains(&member) {
            members.push(member);
        }
    }
    Ok(members)
}

/// Maps a marker signal script's exit code and survivor list to an outcome.
/// A `KILL` that leaves any survivor is never reported as signaled, and a scan
/// that could not signal every process is uncertain rather than successful.
pub(super) fn classify_signal_scan(signal: UnixSignal, exit_code: i32, stdout: &[u8]) -> SignalScan {
    let survivors = match parse_family_output(stdout) {
        Ok(survivors) => survivors,
        Err(error) => {
            return SignalScan::Unconfirmed {
                message: error.to_string(),
                survivors: Vec::new(),
            };
        }
    };
    match exit_code {
        0 if signal == UnixSignal::Kill && !survivors.is_empty() => SignalScan::Unconfirmed {
            message: format!("{} process(es) of the command survived SIGKILL", survivors.len()),
            survivors,
        },
        0 => SignalScan::Signaled { survivors },
        5 if survivors.is_empty() => SignalScan::RetiredUnprovable,
        1 if survivors.is_empty() => SignalScan::Nothing,
        1 => SignalScan::Unconfirmed {
            message: format!(
                "{} process(es) of the command remain without being signaled",
                survivors.len()
            ),
            survivors,
        },
        3 => SignalScan::Unconfirmed {
            message: format!(
                "could not signal every process of the command ({} remain)",
                survivors.len()
            ),
            survivors,
        },
        code => SignalScan::Unconfirmed {
            message: format!("signal command exited {code}"),
            survivors,
        },
    }
}

pub(super) enum SignalOutcome {
    Signaled,
    Gone(i32),
    Uncertain(String),
}

pub(super) enum TimeoutCleanup {
    Killed,
    Exited(i32),
    /// The command's future finished before its exec started, so there was
    /// nothing to kill: this is its own result (usually a create or start
    /// error).
    Finished(anyhow::Result<trogon_sandbox_contract::CommandOutput>),
}

/// The exit code of an exec that ended, or `None` while it runs or has not
/// started. An exec that has not started is also not running: Docker then
/// reports no exit code, and Podman reports exit code 0, no pid and an exec it
/// cannot remove yet.
pub(super) fn ended_exit_code(inspect: &ExecInspectResponse) -> Option<i32> {
    if inspect.running != Some(false) {
        return None;
    }
    let had_process = inspect.pid.is_some_and(|pid| pid > 0) || inspect.can_remove == Some(true);
    inspect
        .exit_code
        .filter(|exit_code| *exit_code != 0 || had_process)
        .map(|exit_code| exit_code as i32)
}

#[cfg(test)]
mod tests;
