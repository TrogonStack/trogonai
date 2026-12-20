use super::*;

#[tokio::test]
async fn a_workspace_volume_is_created_mounted_and_deleted_with_the_lease() -> TestResult {
    let env = workspace_env(1000, 1000).await?;
    let lease = lease_id("volumed");
    let request = request_with(|wire| wire["spec"]["working_dir"] = json!("/work"))?;
    env.provider.lease(&request, &lease).await?;
    let machine = env.fly.machines()[0].clone();
    assert_eq!(
        machine["config"]["mounts"],
        json!([{"volume": "vol_w0", "path": "/work"}])
    );
    assert_eq!(env.fly.volumes().len(), 1);
    env.provider.cancel(&lease).await?;
    assert!(env.fly.machines().is_empty());
    assert!(env.fly.volumes().is_empty());

    env.provider.lease(&self::request()?, &lease_id("default-cwd")).await?;
    assert_eq!(env.fly.machines()[0]["config"]["mounts"][0]["path"], "/workspace");
    Ok(())
}

#[tokio::test]
async fn a_workspace_volume_needs_an_absolute_working_directory_below_the_root() -> TestResult {
    let env = workspace_env(1000, 1000).await?;
    for cwd in ["relative", "/", "/with\u{0}nul"] {
        let request = request_with(|wire| wire["spec"]["working_dir"] = json!(cwd));
        let Ok(request) = request else { continue };
        assert!(env.provider.lease(&request, &lease_id("cwd")).await.is_err());
    }
    assert!(env.fly.calls().is_empty());
    let plain = Env::start().await?;
    let relative = request_with(|wire| wire["spec"]["working_dir"] = json!("relative"))?;
    plain.provider.lease(&relative, &lease_id("plain")).await?;
    Ok(())
}

#[tokio::test]
async fn failures_while_a_workspace_volume_exists_delete_the_volume() -> TestResult {
    for case in 0..6 {
        let env = workspace_env(1000, 300).await?;
        env.fly.with(|state| match case {
            0 => state.boot_fails = true,
            1 => state.create_status = Some(500),
            2 => state.volume_create_lost = true,
            3 => state.volume_state = Some("failed".to_owned()),
            4 => state.volume_state = Some("pending".to_owned()),
            _ => state.volume_create_fails = true,
        });
        let denied = env.provider.lease(&request()?, &lease_id("volume-fail")).await;
        assert!(denied.is_err(), "case {case}");
        assert!(env.fly.volumes().is_empty(), "case {case}");
        assert!(env.fly.machines().is_empty(), "case {case}");
    }
    Ok(())
}

#[tokio::test]
async fn a_volume_delete_is_retried_and_a_stubborn_one_is_left_for_the_sweep() -> TestResult {
    let env = workspace_env(1000, 1000).await?;
    let lease = lease_id("retry");
    env.provider.lease(&request()?, &lease).await?;
    env.fly.with(|state| state.volume_delete_failures = 1);
    env.provider.cancel(&lease).await?;
    assert!(env.fly.volumes().is_empty());

    env.fly.with(|state| {
        state.create_status = Some(500);
        state.volume_delete_failures = 10;
    });
    let denied = within(env.provider.lease(&request()?, &lease_id("stubborn"))).await?;
    assert!(denied.is_err());
    assert_eq!(env.fly.volumes().len(), 1);
    env.fly.with(|state| {
        state.volume_delete_failures = 0;
        state.create_status = None;
    });
    env.provider.recover().await?;
    assert!(env.fly.volumes().is_empty());
    Ok(())
}

#[tokio::test]
async fn recover_sweeps_only_this_workers_orphaned_volumes() -> TestResult {
    let env = workspace_env(1000, 1000).await?;
    let owner = std::fs::read_to_string(env.dir.path().join("state/owner"))?;
    let prefix = format!("sbxw_{}_", &owner[..8]);
    env.fly.with(|state| {
        for (id, name, status) in [
            ("vol_a1", format!("{prefix}aaaa"), "created"),
            ("vol_a2", format!("{prefix}bbbb"), "pending_destroy"),
            ("vol_a3", format!("{prefix}cccc"), "destroyed"),
            ("vol_b1", "sbxw_other_dddd".to_owned(), "created"),
            ("vol_b2", "user-data".to_owned(), "created"),
        ] {
            state
                .volumes
                .push(json!({"id": id, "name": name, "region": "iad", "state": status}));
        }
    });
    assert_eq!(env.provider.recover().await?, 0);
    let left: Vec<String> = env
        .fly
        .volumes()
        .iter()
        .filter_map(|volume| volume["id"].as_str().map(str::to_owned))
        .collect();
    assert_eq!(left, vec!["vol_a2", "vol_a3", "vol_b1", "vol_b2"]);
    Ok(())
}

#[tokio::test]
async fn a_workspace_volume_cannot_combine_with_an_operator_volume_or_a_warm_pool() -> TestResult {
    let settings = workspace_settings(1000)?;
    let with_volume = Env::with_parts(|parts| {
        parts.workspace_volume = Some(settings);
        parts.max_leases = 1;
        parts.volume = Some(volume_binding()?);
        Ok(())
    })
    .await;
    assert!(with_volume.is_err());
    let with_pool = Env::with_parts(|parts| {
        parts.workspace_volume = Some(settings);
        parts.warm_pool_size = 1;
        Ok(())
    })
    .await;
    assert!(with_pool.is_err());
    Ok(())
}

#[tokio::test]
async fn a_lost_volume_create_that_cannot_be_reclaimed_fails_the_lease() -> TestResult {
    let env = workspace_env(1000, 1000).await?;
    env.fly.with(|state| {
        state
            .volumes
            .push(json!({"id": "vol_user", "name": "user-data", "region": "iad", "state": "created"}));
        state.volume_create_lost = true;
        state.volume_delete_failures = 10;
    });
    let denied = within(env.provider.lease(&request()?, &lease_id("lost-volume"))).await?;
    assert!(denied.is_err());
    assert_eq!(env.fly.volumes().len(), 2);
    Ok(())
}
