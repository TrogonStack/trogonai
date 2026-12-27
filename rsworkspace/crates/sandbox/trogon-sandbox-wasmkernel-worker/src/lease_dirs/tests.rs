use super::*;

type TestResult = Result<(), Box<dyn std::error::Error>>;

#[tokio::test]
async fn a_folder_goes_once_and_only_its_own() -> TestResult {
    let root = tempfile::tempdir()?;
    let dirs = LeaseDirs::open(root.path())?;
    let (one, other) = (DispatchAttemptId::new("one")?, DispatchAttemptId::new("other")?);
    let state = dirs.create(&one)?;
    let kept = dirs.create(&other)?;
    fs::write(state.join("save-1.kwsnap.zst"), "memory")?;
    dirs.remove(&one).await?;
    dirs.remove(&one).await?;
    assert!(!state.exists() && kept.exists());
    assert_eq!(
        fs::metadata(root.path().join(LEASES_DIR))?.permissions().mode() & 0o777,
        0o700
    );
    Ok(())
}

#[tokio::test(start_paused = true)]
async fn a_folder_stays_while_a_host_holds_it() -> TestResult {
    let root = tempfile::tempdir()?;
    let dirs = LeaseDirs::open(root.path())?;
    let attempt = DispatchAttemptId::new("attempt")?;
    let state = dirs.create(&attempt)?;
    let host = File::open(&state)?;
    host.try_lock()?;
    let removal = tokio::spawn({
        let (dirs, attempt) = (dirs.clone(), attempt.clone());
        async move { dirs.remove(&attempt).await }
    });
    std::thread::sleep(GONE_CHECK_INTERVAL * 4);
    assert!(state.exists(), "removed under a running host");
    drop(host);
    removal.await??;
    assert!(!state.exists());
    Ok(())
}

#[tokio::test]
async fn folders_the_ledger_does_not_know_are_removed() -> TestResult {
    let root = tempfile::tempdir()?;
    let dirs = LeaseDirs::open(root.path())?;
    let (known, unknown) = (DispatchAttemptId::new("known")?, DispatchAttemptId::new("unknown")?);
    let (known_state, unknown_state) = (dirs.create(&known)?, dirs.create(&unknown)?);
    dirs.remove_others(&[known]).await?;
    assert!(known_state.exists() && !unknown_state.exists());
    Ok(())
}

#[test]
fn a_folder_others_can_enter_is_refused() -> TestResult {
    let root = tempfile::tempdir()?;
    let folder = root.path().join(LEASES_DIR);
    fs::create_dir(&folder)?;
    fs::set_permissions(&folder, fs::Permissions::from_mode(0o755))?;
    assert!(matches!(LeaseDirs::open(root.path()), Err(LeaseDirsError::NotPrivate)));
    Ok(())
}
