use trogon_sandbox_contract::{
    CommandExecution, CommandOutput, CommandTimeoutStatus, OutputRetention, OutputTruncation, RunCommandRequest,
    StreamedOutput,
};
use trogon_sandbox_protocol::{DEFAULT_MAX_OUTPUT_BYTES, cap_buffered, effective_max_output_bytes, resolve_exec_cwd};

use crate::api::ExecReceipt;
use crate::provider::ProviderError;

pub(crate) fn validate_cwd(cwd: &str) -> bool {
    !cwd.is_empty() && cwd.len() <= 4096 && !cwd.contains('\0')
}

pub(crate) fn command(request: &RunCommandRequest, default_cwd: Option<&str>) -> Result<String, ProviderError> {
    if !matches!(request.execution, CommandExecution::Attached)
        || request.stream_output != StreamedOutput::Disabled
        || request.run_as_user.is_some()
        || !request.env.is_empty()
        || !request.redact_values.is_empty()
        || request.output_retention != OutputRetention::Buffer
        || request.require_launch_cancellation.is_required()
    {
        return Err(ProviderError::Rejected(
            "Celesto accepts attached commands without streaming, launch cancellation, user or environment overrides",
        ));
    }
    if request
        .command
        .first()
        .is_none_or(|program| program.is_empty() || program.starts_with('-'))
        || request.command.iter().any(|arg| arg.contains('\0'))
        || !(1..=300).contains(&request.timeout_seconds)
        || request.cwd.as_deref().is_some_and(|cwd| !validate_cwd(cwd))
    {
        return Err(ProviderError::Rejected("invalid command, working directory or timeout"));
    }

    let mut script = String::new();
    let cwd = match (default_cwd, request.cwd.as_deref()) {
        (Some(default), cwd) => Some(resolve_exec_cwd(default, cwd)),
        (None, Some(cwd)) if cwd.starts_with('/') => Some(cwd.to_owned()),
        (None, Some(cwd)) => Some(format!("./{cwd}")),
        (None, None) => None,
    };
    if let Some(cwd) = cwd {
        if !validate_cwd(&cwd) {
            return Err(ProviderError::Rejected("resolved working directory exceeds its limit"));
        }
        script.push_str("cd ");
        quote(&cwd, &mut script);
        script.push_str(" && ");
    }
    script.push_str("exec");
    for argument in &request.command {
        script.push(' ');
        quote(argument, &mut script);
    }
    if script.chars().count() > 10_000 {
        return Err(ProviderError::Rejected(
            "rendered command exceeds Celesto's 10000 character limit",
        ));
    }
    Ok(script)
}

fn quote(word: &str, script: &mut String) {
    script.push('\'');
    script.push_str(&word.replace('\'', "'\\''"));
    script.push('\'');
}

pub(crate) fn output(response: ExecReceipt, requested_cap: Option<u64>) -> CommandOutput {
    let cap = effective_max_output_bytes(requested_cap, DEFAULT_MAX_OUTPUT_BYTES);
    let (stdout, stdout_truncated) = cap_buffered(response.stdout.into_bytes(), cap);
    let (stderr, stderr_truncated) = cap_buffered(response.stderr.into_bytes(), cap);
    CommandOutput {
        exit_code: if response.timed_out {
            CommandOutput::TIMED_OUT_EXIT_CODE
        } else {
            response.exit_code
        },
        stdout,
        stderr,
        timed_out: CommandTimeoutStatus::from(response.timed_out),
        truncated: OutputTruncation::from(stdout_truncated.is_truncated() || stderr_truncated.is_truncated()),
    }
}
