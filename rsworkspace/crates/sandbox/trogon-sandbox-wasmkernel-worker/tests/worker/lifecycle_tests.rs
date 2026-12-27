//! What the worker holds and frees, seen from the broker, the process table and its folder.

use std::fs::File;
use std::time::{Duration, Instant};

use serde_json::json;
use trogon_sandbox_contract::{
    CancelIntent, ProviderCleanupResponse, ProviderDispatchReply, RunCommandResponse, WorkerDispatchProtocol,
};

use crate::constants::{MAX_LEASES, WAIT};
use crate::host_program::fake;
use crate::support::{Fixture, TestResult, completed, wait_until_gone};

#[tokio::test]
async fn a_lease_is_one_host_and_one_folder_until_its_release() -> TestResult {
    let nats = Fixture::start().await?;
    let worker = nats.worker(fake(nats.path(), "")?).await?;
    assert_eq!(worker.beat.dispatch_protocol, WorkerDispatchProtocol::TargetedV1);
    assert_eq!(worker.beat.capacity.current_leases, 0);

    let lease = nats.lease(&worker, "one", json!({})).await?;
    // The broker sends a dispatch again when its reply was lost.
    let again = nats.lease(&worker, "one", json!({})).await?;
    assert_eq!(again.identity, lease.identity);
    let hosts = worker.hosts().await?;
    assert_eq!((hosts.len(), nats.lease_folders()?.len()), (1, 1));
    nats.wait_for_held(1).await?;
    assert_eq!(completed(nats.run(&lease, &["print", "hi"]).await?)?, (0, "hi".into()));
    assert_eq!(completed(nats.run(&lease, &["exit", "3"]).await?)?, (3, String::new()));

    // The reply already means that everything is gone.
    nats.release(&lease).await?;
    wait_until_gone(&hosts, Duration::ZERO + Duration::from_millis(200)).await?;
    assert!(nats.lease_folders()?.is_empty());
    nats.release(&lease).await?;
    nats.wait_for_held(0).await?;
    assert!(worker.terminate().await?.success());
    Ok(())
}

#[tokio::test]
async fn a_full_worker_refuses_the_next_lease_and_takes_it_after_a_purge() -> TestResult {
    let nats = Fixture::start().await?;
    let worker = nats.worker(fake(nats.path(), "")?).await?;
    let first = nats.lease(&worker, "lease-0", json!({})).await?;
    for n in 1..MAX_LEASES {
        nats.lease(&worker, &format!("lease-{n}"), json!({})).await?;
    }
    let (refused, _) = nats.dispatch(&worker, "over", "over-attempt", json!({})).await?;
    assert!(
        matches!(&refused, ProviderDispatchReply::LaunchFailed { provider_error } if provider_error.contains("all the leases")),
        "{refused:?}"
    );
    assert_eq!(worker.hosts().await?.len(), MAX_LEASES as usize);
    assert_eq!(nats.lease_folders()?.len(), MAX_LEASES as usize);

    let purged = nats.clean_up(&first, CancelIntent::Purge).await?;
    assert!(matches!(purged, ProviderCleanupResponse::Cleaned { .. }), "{purged:?}");
    nats.lease(&worker, "next", json!({})).await?;
    Ok(())
}

#[tokio::test]
async fn a_host_that_fails_to_start_leaves_nothing_and_tells_no_secret() -> TestResult {
    let nats = Fixture::start().await?;
    let worker = nats.worker(fake(nats.path(), "fails-to-start")?).await?;
    for n in 0..=MAX_LEASES {
        let (failed, _) = nats
            .dispatch(&worker, &format!("lease-{n}"), &format!("attempt-{n}"), json!({}))
            .await?;
        let ProviderDispatchReply::LaunchFailed { provider_error } = failed else {
            return Err(format!("not a failed launch: {failed:?}").into());
        };
        assert!(
            provider_error.contains("did not start") && !provider_error.contains("secret"),
            "{provider_error}"
        );
    }
    assert!(worker.hosts().await?.is_empty() && nats.lease_folders()?.is_empty());
    nats.wait_for_held(0).await
}

#[tokio::test]
async fn a_release_ends_a_host_that_has_not_started_its_sandbox() -> TestResult {
    let nats = Fixture::start().await?;
    let worker = nats.worker(fake(nats.path(), "never-ready")?).await?;
    let (dispatched, released) = tokio::join!(nats.dispatch(&worker, "slow", "slow-attempt", json!({})), async {
        while worker.hosts().await?.is_empty() || nats.lease_folders()?.is_empty() {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        let lease = crate::fence_tests::granted(&worker, "slow", "slow-attempt")?;
        nats.release(&lease).await
    });
    released?;
    assert!(matches!(dispatched?.0, ProviderDispatchReply::LaunchFailed { .. }));
    assert!(worker.hosts().await?.is_empty() && nats.lease_folders()?.is_empty());
    Ok(())
}

#[tokio::test]
async fn a_host_that_outlives_its_stdin_is_killed() -> TestResult {
    let nats = Fixture::start().await?;
    let worker = nats.worker(fake(nats.path(), "outlives-stdin")?).await?;
    let lease = nats.lease(&worker, "stubborn", json!({})).await?;
    let hosts = worker.hosts().await?;
    let began = Instant::now();
    nats.release(&lease).await?;
    assert!(began.elapsed() < Duration::from_secs(20), "{:?}", began.elapsed());
    wait_until_gone(&hosts, Duration::from_millis(200)).await?;
    assert!(nats.lease_folders()?.is_empty());
    Ok(())
}

#[tokio::test]
async fn a_folder_somebody_still_uses_keeps_its_place_taken() -> TestResult {
    let nats = Fixture::start().await?;
    let worker = nats.worker(fake(nats.path(), "")?).await?;
    let lease = nats.lease(&worker, "held", json!({})).await?;
    let folder = nats.lease_folders()?.pop().ok_or("no folder")?;
    for host in worker.hosts().await? {
        tokio::process::Command::new("kill")
            .args(["-KILL", &host.to_string()])
            .status()
            .await?;
    }
    // Stands in for a host that cannot be ended: it takes the lock the dead one left.
    let lock = File::open(folder.join("state"))?;
    lock.lock()?;
    let failed = nats.clean_up(&lease, CancelIntent::Release).await?;
    assert!(
        matches!(&failed, ProviderCleanupResponse::Failed { message, .. } if message.contains("still runs")),
        "{failed:?}"
    );
    assert!(folder.exists());
    nats.wait_for_held(1).await?;
    drop(lock);
    nats.release(&lease).await?;
    assert!(!folder.exists());
    nats.wait_for_held(0).await
}

#[tokio::test]
async fn a_host_that_dies_ends_its_commands_and_its_lease() -> TestResult {
    let nats = Fixture::start().await?;
    let worker = nats.worker(fake(nats.path(), "")?).await?;
    for (lease, death) in [("dies", "die"), ("garbles", "garble")] {
        let lease = nats.lease(&worker, lease, json!({})).await?;
        let (hanging, _) = tokio::join!(nats.run(&lease, &["hang"]), async {
            tokio::time::sleep(Duration::from_millis(300)).await;
            nats.run(&lease, &[death]).await
        });
        let hanging = hanging?;
        assert!(matches!(hanging, RunCommandResponse::Denied(_)), "{death}: {hanging:?}");
        nats.wait_for_held(0).await?;
        assert!(
            nats.lease_folders()?.is_empty() && worker.hosts().await?.is_empty(),
            "{death}"
        );
        // The broker's own cleanup still gets its answer.
        nats.release(&lease).await?;
    }
    Ok(())
}

#[tokio::test]
async fn a_killed_worker_takes_its_hosts_along_and_the_next_one_cleans_up() -> TestResult {
    let nats = Fixture::start().await?;
    let worker = nats.worker(fake(nats.path(), "")?).await?;
    let lease = nats.lease(&worker, "orphan", json!({})).await?;
    let hosts = worker.hosts().await?;
    assert_eq!(hosts.len(), 1);
    let id = worker.beat.worker_id.clone();
    worker.crash().await?;
    wait_until_gone(&hosts, Duration::from_secs(5)).await?;
    assert_eq!(nats.lease_folders()?.len(), 1);

    let next = nats.worker(fake(nats.path(), "")?).await?;
    assert_eq!(
        (next.beat.worker_id.clone(), next.beat.capacity.current_leases),
        (id, 0)
    );
    assert!(nats.lease_folders()?.is_empty());
    // The lease is lost, so nobody answers for it, and the broker's cleanup is confirmed.
    let silent = nats
        .request::<serde_json::Value>(
            &lease.scope,
            crate::support::verb_request(&lease, "run_command", json!({})).0,
            &json!({"lease_id": "orphan", "command": ["true"]}),
            Duration::from_millis(500),
        )
        .await;
    assert!(silent.is_err(), "{silent:?}");
    nats.release(&lease).await?;
    Ok(())
}

#[tokio::test]
async fn a_second_worker_on_the_same_folder_does_not_start() -> TestResult {
    let nats = Fixture::start().await?;
    let worker = nats.worker(fake(nats.path(), "")?).await?;
    nats.lease(&worker, "kept", json!({})).await?;
    assert!(nats.worker(fake(nats.path(), "")?).await.is_err());
    assert_eq!((worker.hosts().await?.len(), nats.lease_folders()?.len()), (1, 1));
    Ok(())
}

#[tokio::test]
async fn a_stopped_worker_ends_its_leases_and_their_commands() -> TestResult {
    let nats = Fixture::start().await?;
    let worker = nats.worker(fake(nats.path(), "")?).await?;
    let lease = nats.lease(&worker, "stopped", json!({})).await?;
    let hosts = worker.hosts().await?;
    let command = async {
        let began = Instant::now();
        let answer = nats.run(&lease, &["hang"]).await;
        (answer, began.elapsed())
    };
    let ((answer, took), status) = tokio::join!(command, async {
        tokio::time::sleep(Duration::from_millis(300)).await;
        worker.terminate().await
    });
    assert!(status?.success());
    assert!(
        matches!(answer, Ok(RunCommandResponse::Denied(_)) | Err(_)),
        "{answer:?}"
    );
    assert!(took < WAIT, "{took:?}");
    wait_until_gone(&hosts, Duration::from_millis(200)).await?;
    assert!(nats.lease_folders()?.is_empty());
    Ok(())
}

#[tokio::test]
async fn a_worker_whose_host_cannot_run_a_sandbox_announces_nothing() -> TestResult {
    let nats = Fixture::start().await?;
    for behavior in ["unavailable", "other-size"] {
        let started = nats.worker(fake(nats.path(), behavior)?).await;
        assert!(started.is_err(), "{behavior}");
    }
    Ok(())
}

#[tokio::test]
async fn a_host_that_reports_no_end_loses_its_lease_and_holds_up_nobody() -> TestResult {
    let nats = Fixture::start().await?;
    let worker = nats.worker(fake(nats.path(), "")?).await?;
    let (mute, flood) = tokio::try_join!(
        nats.lease(&worker, "mute", json!({})),
        nats.lease(&worker, "flood", json!({}))
    )?;
    let silent = |command: &str| json!({"command": [command], "timeout_seconds": 1, "stream_output": true});
    let ((), first, second) = tokio::try_join!(
        async {
            tokio::time::sleep(Duration::from_millis(500)).await;
            // Output nobody can publish as fast as it comes does not keep the next command waiting.
            let began = Instant::now();
            assert_eq!(completed(nats.run(&flood, &["print", "through"]).await?)?.1, "through");
            assert!(began.elapsed() < Duration::from_secs(5), "{:?}", began.elapsed());
            Ok(())
        },
        nats.verb::<RunCommandResponse>(&mute, "run_command", silent("mute")),
        nats.verb::<RunCommandResponse>(&flood, "run_command", silent("flood")),
    )?;
    for ended in [first, second] {
        assert!(matches!(ended, RunCommandResponse::Denied(_)), "{ended:?}");
    }
    nats.wait_for_held(0).await?;
    assert!(worker.hosts().await?.is_empty() && nats.lease_folders()?.is_empty());
    Ok(())
}

#[tokio::test]
async fn a_host_never_holds_more_than_two_files_at_once() -> TestResult {
    let nats = Fixture::start().await?;
    let worker = nats.worker(fake(nats.path(), "")?).await?;
    let lease = nats.lease(&worker, "writes", json!({})).await?;
    let folder = nats.lease_folders()?.pop().ok_or("no folder")?.join("state");
    let write = || {
        let files = json!({"files": [{"path": "f", "content": vec![1; 1000]}]});
        nats.verb::<serde_json::Value>(&lease, "write_files", files)
    };
    let writes = async { tokio::join!(write(), write(), write(), write(), write()) };
    tokio::select! {
        answered = writes => return Err(format!("answered: {answered:?}").into()),
        () = tokio::time::sleep(Duration::from_secs(3)) => {}
    }
    assert_eq!(std::fs::read_dir(folder)?.count(), 2);
    // A signal and a command still get through.
    assert_eq!(completed(nats.run(&lease, &["print", "through"]).await?)?.1, "through");
    nats.release(&lease).await
}
