mod check;
mod check_status;

use check::Check;
pub use check_status::CheckStatus;
use serde::Serialize;
use std::io::Write;

use crate::constants::DOCTOR_PROBE_TIMEOUT;

/// Resolve flags and environment defaults with the same clap definition as worker startup.
/// Missing worker settings remain available for reporting as individual failed checks.
pub fn worker_doctor_options(command: clap::Command) -> Option<clap::ArgMatches> {
    let mut args = std::env::args_os();
    let binary = args.next()?;
    if args.next()?.as_os_str() != "doctor" {
        return None;
    }
    let invocation = format!("{} doctor", command.get_name());
    let cli = command.bin_name(invocation).mut_args(|arg| arg.required(false)).arg(
        clap::Arg::new("json")
            .long("json")
            .action(clap::ArgAction::SetTrue)
            .help("Print a JSON check report"),
    );
    Some(cli.get_matches_from(std::iter::once(binary).chain(args)))
}

/// Read-only operator probes. Each failed prerequisite carries a corrective action.
#[derive(Default, Serialize)]
pub struct CheckReport {
    checks: Vec<Check>,
}

impl CheckReport {
    pub fn require(&mut self, name: &'static str, passed: bool, fix: &'static str) {
        self.record(
            name,
            if passed {
                CheckStatus::Pass
            } else {
                CheckStatus::Fail { fix }
            },
        );
    }
    pub fn record(&mut self, name: &'static str, status: CheckStatus) {
        self.checks.push(Check { name, status });
    }

    pub async fn probe(&mut self, name: &'static str, fix: &'static str, probe: impl Future<Output = bool>) {
        let passed = tokio::time::timeout(DOCTOR_PROBE_TIMEOUT, probe).await.unwrap_or(false);
        self.require(name, passed, fix);
    }

    pub fn passed(&self) -> bool {
        self.checks
            .iter()
            .all(|check| !matches!(check.status, CheckStatus::Fail { .. }))
    }

    pub async fn probe_nats(&mut self, connect: impl Future<Output = bool>) {
        self.probe(
            "nats",
            "Check the configured NATS address, credentials and server availability.",
            connect,
        )
        .await;
    }

    pub fn finish(&self, json: bool) -> std::io::Result<()> {
        writeln!(std::io::stdout().lock(), "{}", self.render(json)?)?;
        if self.passed() {
            Ok(())
        } else {
            Err(std::io::Error::other("worker prerequisites failed"))
        }
    }

    pub fn render(&self, json: bool) -> serde_json::Result<String> {
        if json {
            return serde_json::to_string(self);
        }
        Ok(self
            .checks
            .iter()
            .map(|check| match check.status {
                CheckStatus::Pass => format!("PASS  {}", check.name),
                CheckStatus::Warn { fix } => format!("WARN  {}\n      {fix}", check.name),
                CheckStatus::Fail { fix } => format!("FAIL  {}\n      {fix}", check.name),
            })
            .collect::<Vec<_>>()
            .join("\n"))
    }
}

#[cfg(test)]
mod tests;
