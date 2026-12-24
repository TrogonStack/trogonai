#![cfg(target_os = "linux")]
//! The sandbox can look up its own account, and only its own (#2762).

mod support;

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

/// Runs `probe` in a sandbox and returns the scratch workspace it wrote into,
/// or `None` when this host has no bubblewrap.
async fn run_probe(probe: &str, fs_policy: Option<FsPolicy>) -> Result<Option<tempfile::TempDir>, Box<dyn Error>> {
    let Some(bwrap) = support::bwrap() else {
        return Ok(None);
    };
    let scratch = tempfile::tempdir()?;
    let mut spec = spec(scratch.path(), fs_policy);
    spec.args = vec!["-c".to_string(), probe.to_string()];
    let launched = BubblewrapBackend::new(bwrap)
        .with_confiner(PathBuf::from(env!("CARGO_BIN_EXE_trogon-sandbox-subprocess-worker")))
        .launch(&spec)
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
    Ok(Some(scratch))
}

fn read(scratch: &tempfile::TempDir, name: &str) -> Result<String, Box<dyn Error>> {
    Ok(std::fs::read_to_string(scratch.path().join(name))?.trim().to_owned())
}

async fn assert_shell_runs(fs_policy: Option<FsPolicy>) -> Result<(), Box<dyn Error>> {
    let Some(scratch) = run_probe(PROBE, fs_policy).await? else {
        return Ok(());
    };
    assert_eq!(read(&scratch, "shell")?, "/bin/sh");
    assert_eq!(read(&scratch, "ran")?, "ran");
    assert_eq!(
        read(&scratch, "accounts")?,
        "1",
        "the sandbox sees only its own account"
    );
    Ok(())
}

/// A writable workspace and the read denies in `deny_read` (#2854).
fn denying_reads(deny_read: &[&str]) -> Result<FsPolicy, Box<dyn Error>> {
    let entry = |path: &str| -> Result<FsPathEntry, Box<dyn Error>> {
        Ok(FsPathEntry::Literal {
            path: LiteralPath::new(path)?,
            directory: DirectoryMarker::default(),
        })
    };
    Ok(FsPolicy::new(
        deny_read.iter().map(|path| entry(path)).collect::<Result<_, _>>()?,
        Vec::new(),
        Vec::new(),
        Vec::new(),
        vec![entry("/workspace")?],
        Vec::new(),
    )?)
}

/// Whether the sandbox can read `/etc/passwd` and `/etc/group`, as `(passwd, group)`.
async fn readable_records(fs_policy: FsPolicy) -> Result<Option<(bool, bool)>, Box<dyn Error>> {
    let probe = r#"
if cat /etc/passwd > /dev/null 2>&1; then echo yes; else echo no; fi > /workspace/passwd
if cat /etc/group > /dev/null 2>&1; then echo yes; else echo no; fi > /workspace/group
"#;
    let Some(scratch) = run_probe(probe, Some(fs_policy)).await? else {
        return Ok(None);
    };
    Ok(Some((
        read(&scratch, "passwd")? == "yes",
        read(&scratch, "group")? == "yes",
    )))
}

#[tokio::test]
async fn the_fixed_layout_finds_a_login_shell() -> Result<(), Box<dyn Error>> {
    assert_shell_runs(None).await
}

#[tokio::test]
async fn a_policy_lease_finds_a_login_shell() -> Result<(), Box<dyn Error>> {
    assert_shell_runs(Some(writable_workspace()?)).await
}

#[tokio::test]
async fn a_deny_read_of_the_passwd_file_hides_it() -> Result<(), Box<dyn Error>> {
    let readable = readable_records(denying_reads(&["/etc/passwd"])?).await?;
    assert!(
        matches!(readable, None | Some((false, true))),
        "passwd hidden, group untouched: {readable:?}"
    );
    Ok(())
}

#[tokio::test]
async fn a_deny_read_of_etc_hides_both_records() -> Result<(), Box<dyn Error>> {
    let readable = readable_records(denying_reads(&["/etc"])?).await?;
    assert!(
        matches!(readable, None | Some((false, false))),
        "both records hidden: {readable:?}"
    );
    Ok(())
}

#[tokio::test]
async fn a_policy_without_an_etc_deny_still_gives_both_records() -> Result<(), Box<dyn Error>> {
    let readable = readable_records(denying_reads(&["/var/secret"])?).await?;
    assert!(
        matches!(readable, None | Some((true, true))),
        "both records readable: {readable:?}"
    );
    Ok(())
}
