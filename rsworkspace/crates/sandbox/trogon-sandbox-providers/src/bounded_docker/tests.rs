use std::time::Duration;

use bollard::errors::Error;
use bytes::Bytes;
use futures::FutureExt;
use futures::future::join_all;

use super::*;
use crate::DockerError;

mod silent_daemon;

use silent_daemon::SilentDaemon;

/// The operation and idle period a call gave up with, or what it did instead.
type Stall = Result<(&'static str, Duration), String>;

/// How `call` ended, paired with the operation it was made as.
async fn outcome<T>(operation: &'static str, call: impl Future<Output = Reply<T>>) -> (&'static str, Stall) {
    let stall = match call.await {
        Ok(_) => Err("answered".to_string()),
        Err(Error::IOError { err }) if err.kind() == std::io::ErrorKind::TimedOut => {
            match err.get_ref().and_then(|cause| cause.downcast_ref()) {
                Some(&DockerError::StreamStalled { operation, idle }) => Ok((operation, idle)),
                _ => Err(format!("{err:?}")),
            }
        }
        Err(other) => Err(format!("{other:?}")),
    };
    (operation, stall)
}

fn assert_each_timed_out(outcomes: Vec<(&'static str, Stall)>) {
    for (operation, stall) in outcomes {
        assert_eq!(stall, Ok((operation, Duration::from_secs(2))));
    }
}

/// bollard reads an error body for every call, including those whose success reply has none.
#[tokio::test]
async fn every_call_fails_when_an_error_reply_stalls() -> Result<(), Box<dyn std::error::Error>> {
    let daemon = SilentDaemon::start("500 Internal Server Error")?;
    let docker = &daemon.docker;
    let tar = Bytes::from_static(b"tar");
    let calls = vec![
        outcome(
            "commit container",
            docker.bounded_commit_container(Default::default(), Default::default()),
        )
        .boxed(),
        outcome("container changes", docker.bounded_container_changes("c1")).boxed(),
        outcome(
            "create checkpoint",
            docker.bounded_create_checkpoint("c1", Default::default()),
        )
        .boxed(),
        outcome(
            "create container",
            docker.bounded_create_container(None, Default::default()),
        )
        .boxed(),
        outcome("create exec", docker.bounded_create_exec("c1", ExecConfig::default())).boxed(),
        outcome("create volume", docker.bounded_create_volume(Default::default())).boxed(),
        outcome("info", docker.bounded_info()).boxed(),
        outcome("inspect container", docker.bounded_inspect_container("c1", None)).boxed(),
        outcome("inspect exec", docker.bounded_inspect_exec("e1")).boxed(),
        outcome("inspect image", docker.bounded_inspect_image("img:1")).boxed(),
        outcome("inspect volume", docker.bounded_inspect_volume("v1")).boxed(),
        outcome("kill container", docker.bounded_kill_container("c1", None)).boxed(),
        outcome("list checkpoints", docker.bounded_list_checkpoints("c1", None)).boxed(),
        outcome("list containers", docker.bounded_list_containers(None)).boxed(),
        outcome("list images", docker.bounded_list_images(None)).boxed(),
        outcome("list volumes", docker.bounded_list_volumes(None)).boxed(),
        outcome("pause container", docker.bounded_pause_container("c1")).boxed(),
        outcome("remove container", docker.bounded_remove_container("c1", None)).boxed(),
        outcome("remove image", docker.bounded_remove_image("img:1", None, None)).boxed(),
        outcome("remove volume", docker.bounded_remove_volume("v1", None)).boxed(),
        outcome(
            "resize exec",
            docker.bounded_resize_exec("e1", ResizeExecOptions { h: 1, w: 1 }),
        )
        .boxed(),
        outcome("start container", docker.bounded_start_container("c1", None)).boxed(),
        outcome("start exec", docker.bounded_start_exec("e1", None)).boxed(),
        outcome("unpause container", docker.bounded_unpause_container("c1")).boxed(),
        outcome(
            "upload to container",
            docker.bounded_upload_to_container("c1", None, tar),
        )
        .boxed(),
        outcome("one-shot stats", docker.bounded_one_shot_stats("c1")).boxed(),
    ];

    let outcomes = tokio::time::timeout(Duration::from_secs(20), join_all(calls)).await?;

    assert_each_timed_out(outcomes);
    Ok(())
}

#[tokio::test]
async fn a_call_fails_when_a_successful_reply_stalls() -> Result<(), Box<dyn std::error::Error>> {
    let daemon = SilentDaemon::start("200 OK")?;
    let docker = &daemon.docker;
    let calls = vec![
        outcome("inspect container", docker.bounded_inspect_container("c1", None)).boxed(),
        outcome("list containers", docker.bounded_list_containers(None)).boxed(),
        outcome("one-shot stats", docker.bounded_one_shot_stats("c1")).boxed(),
    ];

    let outcomes = tokio::time::timeout(Duration::from_secs(20), join_all(calls)).await?;

    assert_each_timed_out(outcomes);
    Ok(())
}
