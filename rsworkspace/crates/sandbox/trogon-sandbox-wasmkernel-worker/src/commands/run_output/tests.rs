use serde_json::{Value, json};
use trogon_sandbox_contract::LeaseError;
use trogon_sandbox_wasmkernel_protocol::ErrorCode;

use crate::commands::CommandError;
use crate::host::HostError;

use super::*;

type TestResult<T = ()> = Result<T, Box<dyn std::error::Error>>;

async fn collected(more: Value, chunks: &[(OutputStream, &[u8])], exit: Exit) -> TestResult<CommandOutput> {
    let mut request = json!({"lease_id": "lease", "command": ["true"]});
    if let (Some(request), Value::Object(more)) = (request.as_object_mut(), more) {
        request.extend(more);
    }
    let mut output = RunOutput::new(&serde_json::from_value(request)?, None);
    for (stream, data) in chunks {
        output.push(*stream, data);
    }
    output.finish(Some(exit)).await.ok_or_else(|| "no reply".into())
}

#[tokio::test]
async fn every_way_a_command_ends_has_its_exit_code() -> TestResult {
    for (exit, code, timed_out) in [
        (Exit::Status(0), 0, false),
        (Exit::Status(124), 124, false),
        (Exit::Signal(15), 143, false),
        (Exit::Interrupted, 137, false),
        (Exit::TimedOut, CommandOutput::TIMED_OUT_EXIT_CODE, true),
    ] {
        let output = collected(json!({}), &[], exit).await?;
        assert_eq!(
            (output.exit_code, output.timed_out.is_timed_out()),
            (code, timed_out),
            "{exit:?}"
        );
    }
    Ok(())
}

#[tokio::test]
async fn a_value_to_redact_is_found_across_chunks() -> TestResult {
    let chunks: [(OutputStream, &[u8]); 3] = [
        (OutputStream::Stdout, b"key=hunter"),
        (OutputStream::Stderr, b"hunter2-secret"),
        (OutputStream::Stdout, b"2-secret."),
    ];
    let output = collected(json!({"redact_values": ["hunter2-secret"]}), &chunks, Exit::Status(0)).await?;
    assert_eq!(output.stdout, b"key=[REDACTED].");
    assert_eq!(output.stderr, b"[REDACTED]");
    Ok(())
}

#[tokio::test]
async fn output_past_the_callers_limit_loses_its_middle() -> TestResult {
    let chunks: [(OutputStream, &[u8]); 3] = [
        (OutputStream::Stdout, b"head"),
        (OutputStream::Stdout, &[b'-'; 5000]),
        (OutputStream::Stdout, b"tail"),
    ];
    let output = collected(json!({"max_output_bytes": 8}), &chunks, Exit::Status(0)).await?;
    let text = String::from_utf8(output.stdout)?;
    assert!(
        text.starts_with("head") && text.ends_with("tail") && text.contains("5000 bytes truncated"),
        "{text}"
    );
    assert!(output.truncated.is_truncated());
    Ok(())
}

#[test]
fn a_hosts_refusal_of_a_long_command_says_what_the_limit_is() {
    let refused = HostError::Failed {
        code: ErrorCode::CommandTooLong,
        message: String::new(),
    };
    let denial = CommandError::from_host(refused, 14).denial();
    assert!(
        matches!(&denial, LeaseError::InvalidSpec { reason } if reason.contains("64512 bytes")),
        "{denial}"
    );
}
