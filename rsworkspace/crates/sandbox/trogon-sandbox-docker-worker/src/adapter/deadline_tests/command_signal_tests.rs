use super::*;

/// A command that ends at its deadline must have its output collected while its descendant scan runs, so a slow scan
/// cannot push the reply past the caller's grace period. The scan still runs and signals any marked descendants.
#[tokio::test]
async fn a_command_that_ended_at_its_deadline_is_collected_while_the_descendant_scan_runs() -> TestResult {
    let server = JetStreamTestServer::start().await;
    let api = DockerApi::start(SignalReply::Success).await?;
    *locked(&api.remote.inspection_exit) = Some(0);
    *locked(&api.remote.stdout) = b"late-output-sentinel\n".to_vec();
    api.remote.hold_signal_start.store(true, Ordering::SeqCst);
    api.remote.marked_descendant.store(true, Ordering::SeqCst);
    let (provider, lease) = provider(&api, server.client().await).await?;
    let release = api.remote.release.clone();
    let closer = tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(1100)).await;
        release.cancel();
    });
    let mut run = Box::pin(foreground(&provider, &lease));
    let result = tokio::time::timeout(Duration::from_secs(3), &mut run).await;
    let prompt = result.is_ok();
    let scan_started = tokio::time::timeout(Duration::from_secs(2), api.remote.signal_start_entered.notified())
        .await
        .is_ok();
    let descendant_while_held = api.remote.marked_descendant.load(Ordering::SeqCst);
    api.remote.allow_signal_start.cancel();
    let output = match result {
        Ok(result) => result?,
        Err(_) => {
            api.remote.release.cancel();
            closer.abort();
            let _ = run.await;
            let _ = api.shutdown().await;
            return Err("the reply waited for the descendant scan past its deadline".into());
        }
    };
    closer.await?;
    let scans = api.remote.marker_attempts.load(Ordering::SeqCst);
    let descendant_killed = until(|| async {
        (!api.remote.marked_descendant.load(Ordering::SeqCst)
            && api.remote.signal_exit_reads.load(Ordering::SeqCst) > 0)
            .then_some(())
    })
    .await;
    api.shutdown().await?;
    descendant_killed?;
    assert!(prompt, "the reply must not wait for the descendant scan");
    assert!(scan_started, "the ended command must still be scanned for descendants");
    assert!(
        descendant_while_held,
        "the descendant is signaled only after the scan runs"
    );
    assert_eq!(scans, 1);
    assert_eq!(output.exit_code, 0);
    assert_eq!(output.timed_out, CommandTimeoutStatus::WithinDeadline);
    assert_eq!(output.stdout, b"late-output-sentinel\n");
    Ok(())
}

/// A user kill of an ended exec must still scan for marked descendants before answering; the reply certifies the
/// signal was delivered to the whole family, not only to the already-ended main process.
#[tokio::test]
async fn kill_command_on_an_ended_exec_still_scans_for_descendants() -> TestResult {
    let server = JetStreamTestServer::start().await;
    let api = DockerApi::start(SignalReply::Success).await?;
    let (provider, lease) = provider(&api, server.client().await).await?;
    let execution = detached(&provider, &lease, 60).await?;
    api.remote.started.notified().await;
    *locked(&api.remote.inspection_exit) = Some(0);
    api.remote.marked_descendant.store(true, Ordering::SeqCst);
    let response = provider
        .kill_command_for_lease(&lease, &execution, UnixSignal::Kill)
        .await;
    let scans = api.remote.marker_attempts.load(Ordering::SeqCst);
    let descendant_killed = !api.remote.marked_descendant.load(Ordering::SeqCst);
    settle_remote(&provider, &lease, &execution, &api).await?;
    api.shutdown().await?;
    assert_eq!(response, KillCommandResponse::Signaled);
    assert!(
        descendant_killed,
        "the scan must signal the marked descendant before kill_command answers"
    );
    assert_eq!(
        scans, 1,
        "an ended exec must still be scanned for descendants before kill_command answers"
    );
    Ok(())
}
