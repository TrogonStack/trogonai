use trogon_sandbox_contract::LeaseId;

use super::*;
use crate::config::StateDir;

fn dir(tmp: &Path) -> Result<VmDir, Box<dyn std::error::Error>> {
    Ok(VmDir::for_lease(&StateDir::new(tmp), &LeaseId::new("l1"))?)
}

fn holding_process() -> Result<VmProcess, Box<dyn std::error::Error>> {
    Ok(VmProcess::supervise(
        Command::new("sleep").arg("30").kill_on_drop(true).spawn()?,
        Signal::Child,
    ))
}

/// An `sh` that blocks on a stdin its child handle holds open; callers add the arguments its command line
/// should carry. The shell runs only the `read` builtin and forks nothing, so killing it closes every pipe it
/// inherited. A `while :; do sleep 1; done` loop would leave its current `sleep` child holding the test's
/// stdout and stderr for up to a second after the shell dies, which nextest reports as a leak (#3002).
fn holding_shell() -> Command {
    let mut command = Command::new("sh");
    command.args(["-c", "read _"]).stdin(Stdio::piped()).kill_on_drop(true);
    command
}

#[tokio::test]
async fn killing_a_holding_shell_closes_its_inherited_pipes() -> Result<(), Box<dyn std::error::Error>> {
    use tokio::io::AsyncReadExt;

    let mut shell = holding_shell().stdout(Stdio::piped()).spawn()?;
    let mut stdout = shell.stdout.take().ok_or("stdout missing")?;
    tokio::time::sleep(Duration::from_millis(100)).await;
    shell.kill().await?;
    let mut rest = Vec::new();
    tokio::time::timeout(Duration::from_millis(500), stdout.read_to_end(&mut rest))
        .await
        .map_err(|_| "a descendant of the killed shell still holds its stdout")??;
    Ok(())
}

#[tokio::test]
async fn a_missing_binary_is_a_launch_error() -> Result<(), Box<dyn std::error::Error>> {
    let tmp = tempfile::tempdir()?;
    let dir = dir(tmp.path())?;
    dir.create().await?;
    let launcher = DirectLauncher::new(FirecrackerBinary::new("/nonexistent/firecracker"));
    let error = launcher.launch(&dir).await.err().ok_or("expected an error")?;
    assert!(matches!(error, ProviderError::Launch(_)), "{error}");
    Ok(())
}

#[tokio::test]
async fn a_vmm_that_exits_early_is_reported_before_the_timeout() -> Result<(), Box<dyn std::error::Error>> {
    let tmp = tempfile::tempdir()?;
    let dir = dir(tmp.path())?;
    dir.create().await?;
    let launcher = DirectLauncher::new(FirecrackerBinary::new("false"));
    let mut process = launcher.launch(&dir).await?;
    let error = process
        .wait_for_api_socket(&dir.api_socket(), Duration::from_secs(10))
        .await
        .err()
        .ok_or("expected an error")?;
    assert!(matches!(error, ProviderError::VmmExited(_)), "{error}");
    Ok(())
}

#[tokio::test]
async fn a_socket_that_never_appears_times_out() -> Result<(), Box<dyn std::error::Error>> {
    let tmp = tempfile::tempdir()?;
    let dir = dir(tmp.path())?;
    dir.create().await?;
    // `sleep` treats `--api-sock` as an invalid option and exits, which would hit the
    // early-exit path, so hold the process with a binary that ignores its arguments.
    let mut process = holding_process()?;
    let error = process
        .wait_for_api_socket(&dir.api_socket(), Duration::from_millis(100))
        .await
        .err()
        .ok_or("expected an error")?;
    assert!(matches!(error, ProviderError::ApiSocketTimeout { .. }), "{error}");
    process.stop().await;
    Ok(())
}

#[tokio::test]
async fn a_socket_path_that_refuses_connections_is_not_ready() -> Result<(), Box<dyn std::error::Error>> {
    let tmp = tempfile::tempdir()?;
    let dir = dir(tmp.path())?;
    dir.create().await?;
    std::fs::write(dir.api_socket(), b"")?;
    let mut process = holding_process()?;
    let error = process
        .wait_for_api_socket(&dir.api_socket(), Duration::from_millis(200))
        .await
        .err()
        .ok_or("expected an error")?;
    assert!(matches!(error, ProviderError::ApiSocketTimeout { .. }), "{error}");
    process.stop().await;
    Ok(())
}

#[tokio::test]
async fn a_listening_socket_is_ready() -> Result<(), Box<dyn std::error::Error>> {
    let tmp = tempfile::tempdir()?;
    let dir = dir(tmp.path())?;
    dir.create().await?;
    let _listener = tokio::net::UnixListener::bind(dir.api_socket())?;
    let mut process = holding_process()?;
    process
        .wait_for_api_socket(&dir.api_socket(), Duration::from_secs(5))
        .await?;
    process.stop().await;
    Ok(())
}

#[tokio::test]
async fn stop_is_idempotent() -> Result<(), Box<dyn std::error::Error>> {
    let mut process = holding_process()?;
    process.stop().await;
    process.stop().await;
    assert!(process.exit().status().is_some());
    Ok(())
}

#[tokio::test]
async fn a_vmm_that_dies_on_its_own_is_reported_without_polling() -> Result<(), Box<dyn std::error::Error>> {
    let mut process = holding_process()?;
    let pid = process.pid().ok_or("pid missing")?;
    let exit = process.exit();
    assert!(exit.status().is_none());
    Command::new("kill").arg("-KILL").arg(pid.to_string()).status().await?;
    let status = tokio::time::timeout(Duration::from_secs(5), exit.wait()).await?;
    assert!(status.contains("signal"), "{status}");
    process.stop().await;
    Ok(())
}

#[tokio::test]
async fn dropping_the_handle_kills_the_vmm() -> Result<(), Box<dyn std::error::Error>> {
    let process = holding_process()?;
    let exit = process.exit();
    drop(process);
    tokio::time::timeout(Duration::from_secs(5), exit.wait()).await?;
    Ok(())
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn a_recorded_pid_is_killed_only_when_it_names_the_lease_socket() -> Result<(), Box<dyn std::error::Error>> {
    let tmp = tempfile::tempdir()?;
    let dir = dir(tmp.path())?;
    dir.create().await?;
    let socket = dir.api_socket();
    let mut incidental = holding_shell().arg(&socket).spawn()?;
    let mut unrelated = holding_process()?;
    tokio::fs::write(dir.pid_file(), unrelated.pid().ok_or("pid missing")?.to_string()).await?;
    reap_orphan(&dir).await?;
    assert!(unrelated.exit().status().is_none());
    assert!(
        incidental.try_wait()?.is_none(),
        "an incidental socket argument is not ownership proof"
    );

    let mut named = holding_shell().arg("--api-sock").arg(&socket).spawn()?;
    tokio::fs::write(dir.pid_file(), named.id().ok_or("the child has no pid")?.to_string()).await?;
    reap_orphan(&dir).await?;
    let status = tokio::time::timeout(Duration::from_secs(5), named.wait()).await??;
    assert!(!status.success());
    incidental.kill().await?;
    unrelated.stop().await;
    Ok(())
}
