#![cfg(all(unix, feature = "test-support"))]
#![allow(
    clippy::expect_used,
    clippy::panic,
    clippy::unwrap_used,
    clippy::disallowed_methods,
    reason = "tests drive the daemon directly"
)]

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::Stdio;

use std::time::{Duration, Instant};

use testcontainers_modules::testcontainers::bollard::{
    Docker,
    models::ContainerCreateBody,
    query_parameters::{CreateContainerOptions, StartContainerOptions},
};
use tokio::io::AsyncReadExt;
use tokio::process::{Child, Command};
use trogon_std::docker::{TEST_LIFELINE_LABEL, is_missing_container};
use trogon_std::env::{ReadEnv as _, SystemEnv};

const CHILD: &str = "LIFELINE_CLEANUP_CHILD";
const IDS_FILE: &str = "LIFELINE_CLEANUP_IDS_FILE";
const RELEASE_FILE: &str = "LIFELINE_CLEANUP_RELEASE_FILE";
const READY_LIMIT: Duration = Duration::from_secs(120);
const GONE_LIMIT: Duration = Duration::from_secs(20);
const POLL: Duration = Duration::from_millis(50);

/// Starts this process's lifeline and a container that carries only its label, then ends in `mode`. Writes the
/// container id and lifeline id to `IDS_FILE` before ending.
#[tokio::test]
async fn labelled_only_child() -> Result<(), Box<dyn std::error::Error>> {
    let Ok(mode) = SystemEnv.var(CHILD) else {
        return Ok(());
    };
    let ids_file = PathBuf::from(SystemEnv.var(IDS_FILE)?);
    let lifeline = trogon_nats::test_support::process_lifeline().await;
    let docker = Docker::connect_with_defaults()?;
    let image = docker
        .inspect_container(lifeline, None)
        .await?
        .image
        .ok_or("the lifeline has no image")?;
    let container = create_container(&docker, &image, Some(lifeline)).await?;
    std::fs::write(&ids_file, format!("{container}\n{lifeline}\n"))?;
    match mode.as_str() {
        "exit" => {
            let release = PathBuf::from(SystemEnv.var(RELEASE_FILE)?);
            let deadline = Instant::now() + READY_LIMIT;
            while !release.exists() {
                if Instant::now() >= deadline {
                    panic!("the release file never appeared");
                }
                tokio::time::sleep(POLL).await;
            }
        }
        "kill" => tokio::time::sleep(Duration::from_secs(300)).await,
        other => panic!("unknown child mode {other}"),
    }
    Ok(())
}

async fn create_container(
    docker: &Docker,
    image: &str,
    lifeline: Option<&str>,
) -> Result<String, Box<dyn std::error::Error>> {
    let labels = lifeline.map(|id| HashMap::from([(TEST_LIFELINE_LABEL.to_owned(), id.to_owned())]));
    let created = docker
        .create_container(
            None::<CreateContainerOptions>,
            ContainerCreateBody {
                image: Some(image.to_owned()),
                entrypoint: Some(vec!["sleep".to_owned()]),
                cmd: Some(vec!["300".to_owned()]),
                labels,
                ..Default::default()
            },
        )
        .await?;
    if let Err(error) = docker.start_container(&created.id, None::<StartContainerOptions>).await {
        let _ = trogon_nats::test_support::kill_then_remove(docker, &created.id).await;
        return Err(error.into());
    }
    Ok(created.id)
}

async fn spawn_child(mode: &str, directory: &Path) -> Result<(Child, PathBuf, PathBuf), Box<dyn std::error::Error>> {
    let ids_file = directory.join(format!("ids-{mode}"));
    let release_file = directory.join(format!("release-{mode}"));
    let child = Command::new(std::env::current_exe()?)
        .args(["--exact", "labelled_only_child", "--nocapture"])
        .env(CHILD, mode)
        .env(IDS_FILE, &ids_file)
        .env(RELEASE_FILE, &release_file)
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .process_group(0)
        .kill_on_drop(true)
        .spawn()?;
    Ok((child, ids_file, release_file))
}

async fn wait_for_ids(path: &Path, child: &mut Child) -> Result<(String, String), Box<dyn std::error::Error>> {
    let deadline = Instant::now() + READY_LIMIT;
    loop {
        if let Ok(text) = std::fs::read_to_string(path) {
            let mut lines = text.lines();
            if let (Some(container), Some(lifeline)) = (lines.next(), lines.next()) {
                return Ok((container.to_owned(), lifeline.to_owned()));
            }
        }
        if let Some(status) = child.try_wait()? {
            let mut stderr = String::new();
            if let Some(mut pipe) = child.stderr.take() {
                let _ = pipe.read_to_string(&mut stderr).await;
            }
            return Err(format!("the child ended ({status}) before it wrote its ids: {stderr}").into());
        }
        if Instant::now() >= deadline {
            return Err("the child did not write its ids in time".into());
        }
        tokio::time::sleep(POLL).await;
    }
}

async fn wait_gone(docker: &Docker, id: &str) -> bool {
    let deadline = Instant::now() + GONE_LIMIT;
    loop {
        match docker.inspect_container(id, None).await {
            Err(error) if is_missing_container(&error, id) => return true,
            Ok(_) => {}
            Err(error) => eprintln!("inspect {id} while waiting for cleanup: {error}"),
        }
        if Instant::now() >= deadline {
            return false;
        }
        tokio::time::sleep(POLL).await;
    }
}

async fn exists(docker: &Docker, id: &str) -> bool {
    matches!(docker.inspect_container(id, None).await, Ok(_))
}

async fn check_cleanup(kill: bool) -> Result<(), Box<dyn std::error::Error>> {
    let directory = tempfile::tempdir()?;
    let (mut child, ids_file, release_file) = spawn_child(if kill { "kill" } else { "exit" }, directory.path()).await?;
    let (own, lifeline) = wait_for_ids(&ids_file, &mut child).await?;
    let docker = Docker::connect_with_defaults()?;
    let image = docker
        .inspect_container(&lifeline, None)
        .await?
        .image
        .ok_or("the child lifeline has no image")?;
    let parent_lifeline = trogon_nats::test_support::process_lifeline().await;
    let other = create_container(&docker, &image, Some(parent_lifeline)).await?;
    let plain = create_container(&docker, &image, None).await?;
    let result: Result<(bool, bool, bool), Box<dyn std::error::Error>> = async {
        if kill {
            let group = child.id().ok_or("child has no process id")? as i32;
            // SAFETY: the child was started in its own process group above.
            if unsafe { libc::killpg(group, libc::SIGKILL) } != 0 {
                return Err(std::io::Error::last_os_error().into());
            }
            let _ = child.wait_with_output().await?;
        } else {
            std::fs::write(&release_file, b"go\n")?;
            let output = tokio::time::timeout(READY_LIMIT, child.wait_with_output()).await??;
            assert!(
                output.status.success(),
                "the child failed: {}",
                String::from_utf8_lossy(&output.stderr)
            );
        }

        Ok((
            wait_gone(&docker, &own).await,
            exists(&docker, &other).await,
            exists(&docker, &plain).await,
        ))
    }
    .await;

    for id in [&own, &other, &plain, &lifeline] {
        let _ = trogon_nats::test_support::kill_then_remove(&docker, id).await;
    }
    let (own_gone, other_left, plain_left) = result?;
    assert!(
        own_gone,
        "the container labelled with the test lifeline {own} outlived its test process"
    );
    assert!(other_left, "cleanup removed another lifeline's container {other}");
    assert!(plain_left, "cleanup removed the unlabelled container {plain}");
    Ok(())
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_labelled_only_container_goes_when_its_test_process_exits() -> Result<(), Box<dyn std::error::Error>> {
    check_cleanup(false).await
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_labelled_only_container_goes_when_its_test_process_is_killed() -> Result<(), Box<dyn std::error::Error>> {
    check_cleanup(true).await
}
