use super::*;

fn snapshot_id(region: &str, image: &str, snapshot: &str) -> Boxed<String> {
    Ok(FlySnapshotRef::new(FlyRegion::new(region)?, snapshot, image)?.encode())
}

fn native_request(id: &str) -> Boxed<LeaseRequest> {
    request_with(|wire| {
        wire["spec"]["image"] = json!({"kind": "native_snapshot", "reference": {"provider": "fly", "id": id}});
    })
}

#[tokio::test]
async fn a_native_snapshot_waits_for_the_volume_snapshot_and_names_region_and_image() -> TestResult {
    let env = workspace_env(2000, 1000).await?;
    let lease = lease_id("snapshotted");
    env.provider.lease(&request()?, &lease).await?;
    env.fly.with(|state| {
        state.snapshot_polls_before_ready = 2;
        state.retention_days = Some(7);
        state.snapshot_status = Some("complete".to_owned());
    });
    let outcome = env.provider.native_snapshot(&lease).await.ok_or("not held")?;
    let SnapshotExportOutcome::Native(receipt) = outcome else {
        return Err(format!("unexpected {outcome:?}").into());
    };
    let expected = snapshot_id("iad", IMAGE, "vs_snap1")?;
    assert_eq!(receipt.reference.id.as_str(), expected);
    assert_eq!(receipt.bytes, Some(4096));
    assert!(receipt.reference.expires_at.is_some());
    assert!(env.fly.count("POST", "/exec") >= 2);
    assert!(env.provider.native_snapshot(&lease_id("unknown")).await.is_none());
    Ok(())
}

#[tokio::test]
async fn a_snapshot_that_never_completes_fails_as_transient() -> TestResult {
    for case in 0..7 {
        let env = workspace_env(300, 1000).await?;
        let lease = lease_id("slow-snapshot");
        env.provider.lease(&request()?, &lease).await?;
        env.fly.with(|state| match case {
            0 => state.snapshot_never_ready = true,
            1 => state.snapshot_status = Some("failed".to_owned()),
            2 => state.snapshot_status = Some("pending".to_owned()),
            3 => state.exec_exit.push(("/bin/sync".to_owned(), 1)),
            4 => state.snapshot_create_fails = true,
            5 => state.snapshot_without_id = true,
            _ => state.snapshot_omits_status = true,
        });
        let outcome = within(env.provider.native_snapshot(&lease)).await?.ok_or("not held")?;
        assert!(
            matches!(
                outcome,
                SnapshotExportOutcome::Err(SnapshotExportError::Transient { .. })
            ),
            "case {case}: {outcome:?}"
        );
    }
    Ok(())
}

#[tokio::test]
async fn native_snapshots_are_unsupported_without_a_workspace_volume() -> TestResult {
    let env = Env::start().await?;
    let lease = lease_id("plain");
    env.provider.lease(&request()?, &lease).await?;
    let outcome = env.provider.native_snapshot(&lease).await.ok_or("not held")?;
    assert!(matches!(
        outcome,
        SnapshotExportOutcome::Err(SnapshotExportError::Unsupported { .. })
    ));
    assert_eq!(env.fly.volumes().len(), 0);
    Ok(())
}

#[tokio::test]
async fn a_native_snapshot_restores_into_a_new_volume() -> TestResult {
    let env = workspace_env(1000, 1000).await?;
    let id = snapshot_id("iad", IMAGE, "vs_snap1")?;
    env.provider.lease(&native_request(&id)?, &lease_id("restored")).await?;
    assert_eq!(env.fly.volumes()[0]["snapshot_id"], "vs_snap1");
    Ok(())
}

#[tokio::test]
async fn a_snapshot_from_elsewhere_or_malformed_is_refused_before_allocation() -> TestResult {
    let env = workspace_env(1000, 1000).await?;
    let region = snapshot_id("lhr", IMAGE, "vs_snap1")?;
    let image = snapshot_id("iad", "docker.io/library/debian:12", "vs_snap1")?;
    for id in [
        region.as_str(),
        image.as_str(),
        "not-a-ref",
        "fly1.iad.vs_snap1.zzzz",
        "fly1.iad..0123456789abcdef",
        "fly1.-.vs_snap1.0123456789abcdef",
    ] {
        let denied = env.provider.lease(&native_request(id)?, &lease_id("foreign")).await;
        assert!(denied.is_err(), "{id}");
    }
    assert!(env.fly.calls().is_empty());

    let plain = Env::start().await?;
    let id = snapshot_id("iad", IMAGE, "vs_snap1")?;
    let denied = plain
        .provider
        .lease(&native_request(&id)?, &lease_id("no-volume"))
        .await;
    assert!(denied.is_err());
    assert!(plain.fly.calls().is_empty());
    Ok(())
}
