#![cfg(target_os = "linux")]

use std::fs;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{MetadataExt, PermissionsExt, symlink};
use std::path::Path;
use std::process::{Command, Output};

use super::TestResult;
use crate::exec::constants::SETTLE_ABANDONED_PREPARING_SCRIPT;

const LIVE: &str = "4242 (runner) S 1 1 1 0 -1 0 0 0 0 0 0 0 0 0 20 0 1 0 1 0 0\n";
const ZOMBIE: &str = "4242 (runner) Z 1 1 1 0 -1 0 0 0 0 0 0 0 0 0 20 0 1 0 1 0 0\n";

fn temp_dir(prefix: &str) -> Result<tempfile::TempDir, Box<dyn std::error::Error>> {
    Ok(tempfile::Builder::new().prefix(prefix).tempdir_in("/tmp")?)
}

fn proc_root() -> Result<tempfile::TempDir, Box<dyn std::error::Error>> {
    let root = temp_dir("trogon-proc-")?;
    fs::create_dir(root.path().join("self"))?;
    fs::write(
        root.path().join("self/stat"),
        "1 (self) S 1 1 1 0 -1 0 0 0 0 0 0 0 0 0 20 0 1 0 1 0 0\n",
    )?;
    Ok(root)
}

fn add_process(root: &Path, pid: &str, stat: &str, cmdline: Option<&[u8]>) -> Result<(), Box<dyn std::error::Error>> {
    let dir = root.join(pid);
    fs::create_dir(&dir)?;
    fs::write(dir.join("stat"), stat)?;
    if let Some(cmdline) = cmdline {
        fs::write(dir.join("cmdline"), cmdline)?;
    }
    Ok(())
}

fn run(marker: &Path, proc: &Path) -> Result<Output, Box<dyn std::error::Error>> {
    Ok(Command::new("bash")
        .arg("-c")
        .arg(SETTLE_ABANDONED_PREPARING_SCRIPT)
        .arg("bash")
        .arg(marker)
        .arg(proc)
        .output()?)
}

fn trusted_marker(path: &Path) -> Result<(), Box<dyn std::error::Error>> {
    let metadata = fs::symlink_metadata(path)?;
    assert!(metadata.file_type().is_file());
    assert_eq!(metadata.len(), 0);
    assert_eq!(metadata.mode() & 0o777, 0o600);
    assert_eq!(metadata.uid(), fs::metadata("/proc/self")?.uid());
    Ok(())
}

#[test]
fn the_proof_fails_closed_when_procfs_is_unavailable() -> TestResult {
    let directory = temp_dir("trogon-marker-")?;
    let marker = directory.path().join("exec");
    let missing = directory.path().join("missing-proc");
    let output = run(&marker, &missing)?;
    assert!(!output.status.success(), "{output:?}");
    assert!(!marker.exists(), "the proof fenced without procfs");
    Ok(())
}

#[test]
fn the_proof_fails_closed_without_enumerating_any_process() -> TestResult {
    let proc = proc_root()?;
    let directory = temp_dir("trogon-marker-")?;
    let marker = directory.path().join("exec");
    let output = run(&marker, proc.path())?;
    assert!(!output.status.success(), "{output:?}");
    assert!(!marker.exists(), "the proof fenced without enumerating a process");
    Ok(())
}

#[test]
fn the_proof_fails_closed_when_a_live_process_cannot_be_read() -> TestResult {
    let proc = proc_root()?;
    add_process(proc.path(), "4242", LIVE, None)?;
    fs::create_dir(proc.path().join("4242/cmdline"))?;
    let directory = temp_dir("trogon-marker-")?;
    let marker = directory.path().join("exec");
    let output = run(&marker, proc.path())?;
    assert!(!output.status.success(), "{output:?}");
    assert!(!marker.exists(), "the proof fenced with an unreadable live process");
    Ok(())
}

#[test]
fn the_proof_handles_a_process_that_exits_during_enumeration() -> TestResult {
    let proc = proc_root()?;
    add_process(proc.path(), "4242", LIVE, None)?;
    add_process(proc.path(), "4243", LIVE, Some(b"sleep\0"))?;
    let directory = temp_dir("trogon-marker-")?;
    let marker = directory.path().join("exec");
    let exiting = proc.path().join("4242");
    let remover = std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_millis(50));
        let _ = fs::remove_dir_all(exiting);
    });
    let output = run(&marker, proc.path())?;
    remover.join().map_err(|_| "the exiting process thread panicked")?;
    assert!(output.status.success(), "{output:?}");
    trusted_marker(&marker)?;
    Ok(())
}

#[test]
fn the_proof_ignores_exited_processes_and_fences_an_empty_guest() -> TestResult {
    let proc = proc_root()?;
    add_process(proc.path(), "4242", ZOMBIE, None)?;
    add_process(proc.path(), "4243", LIVE, Some(b"sleep\0"))?;
    let directory = temp_dir("trogon-marker-")?;
    let marker = directory.path().join("exec");
    let output = run(&marker, proc.path())?;
    assert!(output.status.success(), "{output:?}");
    trusted_marker(&marker)?;
    Ok(())
}

#[test]
fn the_proof_fails_closed_when_a_process_still_names_the_execution_directory() -> TestResult {
    let directory = temp_dir("trogon-marker-")?;
    let marker = directory.path().join("exec");
    let proc = proc_root()?;
    let cmdline = [b"bash\0".as_slice(), marker.as_os_str().as_bytes(), b"\0".as_slice()].concat();
    add_process(proc.path(), "4242", LIVE, Some(&cmdline))?;
    let output = run(&marker, proc.path())?;
    assert!(!output.status.success(), "{output:?}");
    assert!(!marker.exists(), "the proof fenced while a process named the directory");
    Ok(())
}

#[test]
fn the_proof_accepts_only_a_trusted_empty_marker() -> TestResult {
    let proc = proc_root()?;
    add_process(proc.path(), "4242", LIVE, Some(b"sleep\0"))?;
    let directory = temp_dir("trogon-marker-")?;
    let marker = directory.path().join("exec");

    fs::write(&marker, b"")?;
    fs::set_permissions(&marker, fs::Permissions::from_mode(0o644))?;
    assert!(
        !run(&marker, proc.path())?.status.success(),
        "an untrusted mode was trusted"
    );

    fs::set_permissions(&marker, fs::Permissions::from_mode(0o600))?;
    assert!(
        run(&marker, proc.path())?.status.success(),
        "a trusted marker was refused"
    );

    fs::write(&marker, b"not empty")?;
    assert!(
        !run(&marker, proc.path())?.status.success(),
        "a non-empty marker was trusted"
    );

    fs::remove_file(&marker)?;
    let target = directory.path().join("target");
    fs::write(&target, b"")?;
    fs::set_permissions(&target, fs::Permissions::from_mode(0o600))?;
    symlink(&target, &marker)?;
    assert!(
        !run(&marker, proc.path())?.status.success(),
        "a symlink marker was trusted"
    );

    fs::remove_file(&marker)?;
    fs::create_dir(&marker)?;
    assert!(
        !run(&marker, proc.path())?.status.success(),
        "a directory was trusted as a marker"
    );
    Ok(())
}

#[test]
fn an_empty_marker_owned_by_another_user_is_not_trusted() -> TestResult {
    let proc = proc_root()?;
    add_process(proc.path(), "4242", LIVE, Some(b"sleep\0"))?;
    let directory = temp_dir("trogon-marker-")?;
    let marker = directory.path().join("exec");
    fs::write(&marker, b"")?;
    fs::set_permissions(&marker, fs::Permissions::from_mode(0o600))?;
    let current = fs::metadata("/proc/self")?.uid();
    if std::os::unix::fs::chown(&marker, Some(current.wrapping_add(1)), None).is_ok() {
        assert!(
            !run(&marker, proc.path())?.status.success(),
            "a guest-owned marker was trusted"
        );
    }
    Ok(())
}
