mod support;

use serde_json::{Value, json};
use support::*;
use trogon_sandbox_contract::{
    CommandOutput, CommandTimeoutStatus, LeaseError, LeaseId, ReadFileRequest, RunCommandRequest, SandboxFileWrite,
    WriteFilesRequest,
};
use trogon_sandbox_protocol::{Provider, ReadFileError};

async fn leased(env: &Env) -> Boxed<LeaseId> {
    let lease = LeaseId::new("lease-1");
    env.provider.lease(&request()?, &lease).await?;
    Ok(lease)
}

fn run_request(lease: &LeaseId, change: impl FnOnce(&mut Value)) -> Boxed<RunCommandRequest> {
    let mut wire = json!({"lease_id": lease.as_str(), "command": ["echo", "hi"], "timeout_seconds": 5});
    change(&mut wire);
    Ok(serde_json::from_value(wire)?)
}

fn read_request(lease: &LeaseId, path: &str) -> Boxed<ReadFileRequest> {
    Ok(serde_json::from_value(
        json!({"lease_id": lease.as_str(), "path": path}),
    )?)
}

fn write_request(lease: &LeaseId, path: &str, content: Vec<u8>) -> WriteFilesRequest {
    WriteFilesRequest {
        lease_id: lease.clone(),
        files: vec![SandboxFileWrite {
            path: path.to_owned(),
            content,
            mode: Some(0o600),
        }],
        as_user: None,
    }
}

#[tokio::test]
async fn run_command_returns_captured_output() -> TestResult {
    let env = Env::start().await?;
    let lease = leased(&env).await?;
    let output = env.provider.run_command(&run_request(&lease, |_| {})?).await?;
    assert_eq!(output.exit_code, 0);
    assert_eq!(output.stdout, b"hi\n");
    assert!(output.stderr.is_empty());
    Ok(())
}

#[tokio::test]
async fn run_command_reports_the_command_exit_status() -> TestResult {
    let env = Env::start().await?;
    let lease = leased(&env).await?;
    env.fake.with(|state| state.capture.exit_code = 7);
    let output = env.provider.run_command(&run_request(&lease, |_| {})?).await?;
    assert_eq!(output.exit_code, 7);
    Ok(())
}

#[tokio::test]
async fn run_command_reports_a_timeout() -> TestResult {
    let env = Env::start().await?;
    let lease = leased(&env).await?;
    env.fake.with(|state| {
        state.capture.timed_out = true;
        state.capture.exit_code = 124;
    });
    let output = env.provider.run_command(&run_request(&lease, |_| {})?).await?;
    assert_eq!(output.exit_code, CommandOutput::TIMED_OUT_EXIT_CODE);
    assert_eq!(output.timed_out, CommandTimeoutStatus::TimedOut);
    Ok(())
}

#[tokio::test]
async fn run_command_marks_server_truncation() -> TestResult {
    let env = Env::start().await?;
    let lease = leased(&env).await?;
    env.fake.with(|state| state.capture.truncated = true);
    let output = env.provider.run_command(&run_request(&lease, |_| {})?).await?;
    assert!(output.truncated.is_truncated());
    Ok(())
}

#[tokio::test]
async fn run_command_applies_the_requested_output_limit() -> TestResult {
    let env = Env::start().await?;
    let lease = leased(&env).await?;
    env.fake.with(|state| state.capture.stdout = "x".repeat(4096));
    let output = env
        .provider
        .run_command(&run_request(&lease, |wire| wire["max_output_bytes"] = json!(128))?)
        .await?;
    assert!(output.truncated.is_truncated());
    assert!(output.stdout.starts_with(b"xxxx"));
    assert!(output.stdout.len() < 512, "{} bytes retained", output.stdout.len());
    Ok(())
}

#[tokio::test]
async fn run_command_rejects_a_bad_env_name_and_timeout() -> TestResult {
    let env = Env::start().await?;
    let lease = leased(&env).await?;
    let bad_env = run_request(&lease, |wire| wire["env"] = json!({"BAD=NAME": "x"}));
    assert!(match bad_env {
        Err(_) => true,
        Ok(request) => env.provider.run_command(&request).await.is_err(),
    });
    let bad_timeout = run_request(&lease, |wire| wire["timeout_seconds"] = json!(100_000))?;
    assert!(env.provider.run_command(&bad_timeout).await.is_err());
    Ok(())
}

#[tokio::test]
async fn run_command_never_sends_the_api_key_into_the_guest() -> TestResult {
    let env = Env::start().await?;
    let lease = leased(&env).await?;
    env.provider.run_command(&run_request(&lease, |_| {})?).await?;
    let calls = env.fake.calls();
    let exec = calls
        .iter()
        .find(|call| call.path.ends_with("/exec"))
        .ok_or("no exec call")?;
    assert!(!exec.body.to_string().contains(KEY));
    Ok(())
}

#[tokio::test]
async fn run_command_on_an_unknown_lease_fails() -> TestResult {
    let env = Env::start().await?;
    let request = run_request(&LeaseId::new("missing"), |_| {})?;
    assert!(env.provider.run_command(&request).await.is_err());
    Ok(())
}

#[tokio::test]
async fn write_files_uses_the_native_file_endpoint_and_round_trips_bytes() -> TestResult {
    let env = Env::start().await?;
    let lease = leased(&env).await?;
    let data: Vec<u8> = (0..=255u8).cycle().take(200 * 1024).collect();
    let before = env.fake.count("POST", "/exec");
    env.provider
        .write_files(&write_request(&lease, "/work/a.bin", data.clone()))
        .await?;
    assert_eq!(env.fake.count("PUT", "/files"), 1);
    assert_eq!(env.fake.count("POST", "/exec"), before);
    let stored = env
        .fake
        .with(|state| state.files.get("/work/a.bin").cloned())
        .ok_or("file was not stored")?;
    assert_eq!(stored, data);
    Ok(())
}

#[tokio::test]
async fn write_files_failure_is_reported() -> TestResult {
    let env = Env::start().await?;
    let lease = leased(&env).await?;
    env.fake.with(|state| state.file_status = Some(500));
    assert!(
        env.provider
            .write_files(&write_request(&lease, "/work/a.txt", b"data".to_vec()))
            .await
            .is_err()
    );
    Ok(())
}

#[tokio::test]
async fn read_file_returns_the_bytes() -> TestResult {
    let env = Env::start().await?;
    let lease = leased(&env).await?;
    let data: Vec<u8> = (0..=255u8).cycle().take(200 * 1024 + 17).collect();
    env.fake.with(|state| {
        state.files.insert("/work/a.bin".to_owned(), data.clone());
    });
    let bytes = env.provider.read_file(&read_request(&lease, "/work/a.bin")?).await?;
    assert_eq!(bytes, data);
    Ok(())
}

#[tokio::test]
async fn read_file_missing_is_a_typed_not_found() -> TestResult {
    let env = Env::start().await?;
    let lease = leased(&env).await?;
    let result = env.provider.read_file(&read_request(&lease, "/work/missing")?).await;
    assert!(matches!(result, Err(ReadFileError::NotFound(_))), "{result:?}");
    Ok(())
}

#[tokio::test]
async fn read_file_on_an_unknown_lease_fails() -> TestResult {
    let env = Env::start().await?;
    let request = read_request(&LeaseId::new("missing"), "/work/a.bin")?;
    assert!(env.provider.read_file(&request).await.is_err());
    Ok(())
}

#[tokio::test]
async fn pause_and_resume_wait_for_queued_operations() -> TestResult {
    let env = Env::start().await?;
    let lease = leased(&env).await?;
    env.fake.with(|state| state.edge_operation_pending = true);
    env.provider.pause(&lease).await?;
    assert_eq!(env.fake.count("GET", "/operations/op_2"), 1);
    env.provider.resume(&lease).await?;
    assert_eq!(env.fake.count("GET", "/operations/op_3"), 1);
    Ok(())
}

#[tokio::test]
async fn resume_requires_confirmation_that_processes_were_preserved() -> TestResult {
    let env = Env::start().await?;
    let lease = leased(&env).await?;
    env.provider.pause(&lease).await?;
    env.fake.with(|state| {
        state.edge_operation_pending = true;
        state.resume_processes_preserved = None;
    });
    let result = env.provider.resume(&lease).await;
    assert!(matches!(result, Err(LeaseError::Backend { .. })), "{result:?}");
    Ok(())
}
