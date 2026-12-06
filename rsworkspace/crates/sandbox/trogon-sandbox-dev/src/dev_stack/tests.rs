use std::os::unix::fs::PermissionsExt;

use super::stop_all;
use crate::{ProcessSpec, RunningProcess};

#[tokio::test]
async fn docker_shutdown_waits_for_owned_container_cleanup() -> anyhow::Result<()> {
    let dir = tempfile::tempdir()?;
    let program = dir.path().join("worker");
    let marker = dir.path().join("cleaned");
    std::fs::write(
        &program,
        r#"#!/bin/sh
set -eu
test "$1" = "--cleanup-owned-containers"
if kill -0 "$WORKER_PID" 2>/dev/null; then exit 1; fi
touch "$MARKER"
"#,
    )?;
    std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o700))?;
    let child = tokio::process::Command::new("sleep")
        .arg("60")
        .kill_on_drop(true)
        .spawn()?;
    let pid = child
        .id()
        .ok_or_else(|| anyhow::anyhow!("worker exited before shutdown"))?;
    let cleanup = ProcessSpec {
        name: "worker",
        program,
        args: Vec::new(),
        env: [
            ("WORKER_PID".into(), pid.to_string()),
            ("MARKER".into(), marker.display().to_string()),
        ]
        .into(),
    };
    stop_all(&mut [RunningProcess { name: "worker", child }], Some(&cleanup)).await?;
    assert!(marker.is_file(), "cleanup must finish before shutdown returns");
    Ok(())
}
