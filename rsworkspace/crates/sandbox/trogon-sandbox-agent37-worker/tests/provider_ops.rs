mod support;

use serde_json::{Value, json};
use support::*;
use trogon_sandbox_contract::{LeaseId, ReadFileRequest, RunCommandRequest, SandboxFileWrite, WriteFilesRequest};
use trogon_sandbox_protocol::Provider;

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
    Ok(())
}

#[tokio::test]
async fn run_command_reports_the_command_exit_status() -> TestResult {
    let env = Env::start().await?;
    let lease = leased(&env).await?;
    env.fake.with(|state| state.capture.status = 7);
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
        state.capture.status = 124;
    });
    let output = env.provider.run_command(&run_request(&lease, |_| {})?).await?;
    assert_eq!(output.exit_code, -1);
    Ok(())
}

#[tokio::test]
async fn run_command_without_a_trailer_fails() -> TestResult {
    let env = Env::start().await?;
    let lease = leased(&env).await?;
    env.fake.with(|state| state.omit_trailer = true);
    assert!(env.provider.run_command(&run_request(&lease, |_| {})?).await.is_err());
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
async fn run_command_rejects_a_bad_env_name_and_timeout() -> TestResult {
    let env = Env::start().await?;
    let lease = leased(&env).await?;
    let bad_env = run_request(&lease, |wire| wire["env"] = json!({"BAD=NAME": "x"}))?;
    assert!(env.provider.run_command(&bad_env).await.is_err());
    let bad_timeout = run_request(&lease, |wire| wire["timeout_seconds"] = json!(100_000))?;
    assert!(env.provider.run_command(&bad_timeout).await.is_err());
    Ok(())
}

#[tokio::test]
async fn run_command_never_sends_the_api_key_into_the_guest() -> TestResult {
    let env = Env::start().await?;
    let lease = leased(&env).await?;
    env.provider.run_command(&run_request(&lease, |_| {})?).await?;
    assert!(env.fake.commands().iter().all(|command| !command.contains(KEY)));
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
async fn write_files_uses_chunked_exec() -> TestResult {
    let env = Env::start().await?;
    let lease = leased(&env).await?;
    let before = env.fake.commands().len();
    env.provider
        .write_files(&write_request(&lease, "/work/big.bin", vec![7; 100 * 1024]))
        .await?;
    assert!(env.fake.commands().len() - before >= 3);
    Ok(())
}

#[tokio::test]
async fn write_files_failure_is_reported() -> TestResult {
    let env = Env::start().await?;
    let lease = leased(&env).await?;
    env.fake.with(|state| state.exec_exit = vec![("base64".to_owned(), 1)]);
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
    let data: Vec<u8> = (0..=255u8).cycle().take(READ_CHUNK + 10).collect();
    env.fake.with(|state| state.read_data = data.clone());
    let bytes = env.provider.read_file(&read_request(&lease, "/work/a.bin")?).await?;
    assert_eq!(bytes, data);
    Ok(())
}

#[tokio::test]
async fn read_file_failure_is_reported() -> TestResult {
    let env = Env::start().await?;
    let lease = leased(&env).await?;
    env.fake.with(|state| state.read_exit_code = 1);
    assert!(
        env.provider
            .read_file(&read_request(&lease, "/work/a.bin")?)
            .await
            .is_err()
    );
    Ok(())
}
