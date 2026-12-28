//! The Rig drop sweep must list again after an empty pass, because a container can be created while the sweep runs.

mod docker_support;

use std::fs;
use std::os::unix::fs::PermissionsExt;

use trogon_std::env::{ReadEnv as _, SystemEnv};

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_empty_pass_does_not_end_the_rig_drop_sweep() -> docker_support::TestResult {
    let rig = docker_support::build_provider("rig-drop-sweep").await?;
    let directory = tempfile::tempdir()?;
    let bin = directory.path().join("bin");
    fs::create_dir(&bin)?;
    let script = bin.join("docker");
    let log = directory.path().join("calls.log");
    let count = directory.path().join("ps-count");
    fs::write(
        &script,
        format!(
            r#"#!/bin/sh
if [ "$1" = "ps" ]; then
  n=0
  if [ -f "{count}" ]; then n=$(cat "{count}"); fi
  n=$((n + 1))
  echo "$n" > "{count}"
  if [ "$n" -gt 6 ] && [ "$n" -le 12 ]; then
    case "$*" in
      *"status=running"*) echo "fake-container-id" ;;
    esac
  fi
  exit 0
fi
echo "$@" >> "{log}"
exit 0
"#,
            count = count.display(),
            log = log.display(),
        ),
    )?;
    fs::set_permissions(&script, fs::Permissions::from_mode(0o755))?;

    let previous = SystemEnv.var_os("PATH");
    let path = match &previous {
        Some(path) => format!("{}:{}", bin.display(), path.to_string_lossy()),
        None => bin.display().to_string(),
    };
    // SAFETY: this test binary has only this test, so no other thread reads PATH while it is changed.
    unsafe { std::env::set_var("PATH", path) };
    drop(rig);
    // SAFETY: as above; the test binary is single-test and this restores the original value.
    match previous {
        Some(previous) => unsafe { std::env::set_var("PATH", previous) },
        None => unsafe { std::env::remove_var("PATH") },
    }

    let calls = fs::read_to_string(&log).unwrap_or_default();
    assert!(
        calls.contains("kill fake-container-id"),
        "the sweep stopped at its first empty listing: {calls:?}"
    );
    assert!(
        calls.contains("rm -f fake-container-id"),
        "the sweep did not remove the container it found on a later pass: {calls:?}"
    );
    Ok(())
}
