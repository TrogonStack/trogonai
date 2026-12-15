#![cfg(target_os = "linux")]
//! The sandbox can look up its own account, and only its own (#2762).

use std::error::Error;
use std::path::{Path, PathBuf};

use trogon_sandbox_contract::{DirectoryMarker, FsPathEntry, FsPolicy, LiteralPath};
use trogon_sandbox_subprocess_worker::isolation::limits::ResourceLimits;
use trogon_sandbox_subprocess_worker::isolation::{BubblewrapBackend, IsolationBackend};
use trogon_sandbox_subprocess_worker::{EgressPolicy, LaunchSpec};

/// Looks the login shell up the way the harness does, runs a command in it,
/// and records how many accounts the sandbox can see.
const PROBE: &str = r#"
set -e
uid=$(id -u)
shell=$(getent passwd "$uid" | cut -d: -f7)
"$shell" -c 'echo ran' > /workspace/ran
echo "$shell" > /workspace/shell
wc -l < /etc/passwd > /workspace/accounts
"#;

fn spec(workspace: &Path, fs_policy: Option<FsPolicy>) -> LaunchSpec {
    LaunchSpec {
        binary: PathBuf::from("/bin/sh"),
        args: vec!["-c".to_string(), PROBE.to_string()],
        env: vec![],
        workspace_host_path: workspace.to_path_buf(),
        workspace_sandbox_path: PathBuf::from("/workspace"),
        workspace_readonly: false,
        egress_policy: EgressPolicy::DenyAll,
        extra_binds: vec![],
        user: None,
        limits: ResourceLimits::default(),
        fs_policy,
        platform: Default::default(),
        fs_denials: None,
    }
}

fn writable_workspace() -> Result<FsPolicy, Box<dyn Error>> {
    Ok(FsPolicy::new(
        Vec::new(),
        Vec::new(),
        Vec::new(),
        Vec::new(),
        vec![FsPathEntry::Literal {
            path: LiteralPath::new("/workspace")?,
            directory: DirectoryMarker::default(),
        }],
        Vec::new(),
    )?)
}

async fn assert_shell_runs(fs_policy: Option<FsPolicy>) -> Result<(), Box<dyn Error>> {
    let Ok(bwrap) = which::which("bwrap") else {
        return Ok(());
    };
    let scratch = tempfile::tempdir()?;
    let launched = BubblewrapBackend::new(bwrap)
        .with_confiner(PathBuf::from(env!("CARGO_BIN_EXE_trogon-sandbox-subprocess-worker")))
        .launch(&spec(scratch.path(), fs_policy))
        .await?;
    let child = launched
        .child
        .lock()
        .await
        .take()
        .ok_or("the launch holds a child handle")?;
    let output = child.wait_with_output().await?;
    assert!(
        output.status.success(),
        "probe exited with {}: {}",
        output.status,
        String::from_utf8_lossy(&output.stderr)
    );

    let read = |name: &str| std::fs::read_to_string(scratch.path().join(name)).map(|text| text.trim().to_owned());
    assert_eq!(read("shell")?, "/bin/sh");
    assert_eq!(read("ran")?, "ran");
    assert_eq!(read("accounts")?, "1", "the sandbox sees only its own account");
    Ok(())
}

#[tokio::test]
async fn the_fixed_layout_finds_a_login_shell() -> Result<(), Box<dyn Error>> {
    assert_shell_runs(None).await
}

#[tokio::test]
async fn a_policy_lease_finds_a_login_shell() -> Result<(), Box<dyn Error>> {
    assert_shell_runs(Some(writable_workspace()?)).await
}
