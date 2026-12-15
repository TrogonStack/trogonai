#[test]
fn lifecycle_without_sdk_probe_is_rejected_before_startup() {
    assert!(super::test_max_leases(None, None, None, None, true).is_err());
}

#[test]
fn ordinary_fixture_does_not_require_sdk_probe() -> anyhow::Result<()> {
    assert_eq!(super::test_max_leases(None, None, None, None, false)?, None);
    Ok(())
}

#[test]
fn lifecycle_accepts_existing_sdk_probe() -> anyhow::Result<()> {
    let probe = tempfile::NamedTempFile::new()?;
    assert_eq!(
        super::test_max_leases(None, None, Some(probe.path().as_os_str()), None, true)?,
        None
    );
    Ok(())
}

#[test]
fn fixture_prerequisites_have_typed_errors() -> anyhow::Result<()> {
    let file = tempfile::NamedTempFile::new()?;
    let directory = tempfile::tempdir()?;
    let inputs = [
        (
            super::parse_test_max_leases(Some(<std::ffi::OsStr as std::os::unix::ffi::OsStrExt>::from_bytes(&[
                0xff,
            ]))),
            0,
        ),
        (super::parse_test_max_leases(Some(std::ffi::OsStr::new("4"))), 1),
        (super::parse_test_max_leases(Some(std::ffi::OsStr::new("65536"))), 2),
        (super::test_max_leases(None, None, None, None, true), 3),
        (
            super::test_max_leases(Some(std::ffi::OsStr::new("3")), None, None, None, false),
            4,
        ),
        (
            super::test_max_leases(
                Some(std::ffi::OsStr::new("3")),
                Some(file.path().as_os_str()),
                None,
                None,
                false,
            ),
            5,
        ),
        (
            super::test_max_leases(
                Some(std::ffi::OsStr::new("3")),
                Some(file.path().as_os_str()),
                Some(file.path().as_os_str()),
                None,
                false,
            ),
            6,
        ),
    ];
    for (result, expected) in inputs {
        let Err(error) = result else {
            anyhow::bail!("invalid fixture prerequisite accepted");
        };
        assert!(matches!(
            (error, expected),
            (super::TestFixtureError::CapacityEncoding, 0)
                | (super::TestFixtureError::CapacityLimit, 1)
                | (super::TestFixtureError::CapacityParse(_), 2)
                | (super::TestFixtureError::LifecycleProbe, 3)
                | (super::TestFixtureError::Manifest, 4)
                | (super::TestFixtureError::Probe, 5)
                | (super::TestFixtureError::Custody, 6)
        ));
    }
    assert!(
        super::test_max_leases(
            Some(std::ffi::OsStr::new("3")),
            Some(file.path().as_os_str()),
            Some(file.path().as_os_str()),
            Some(directory.path().as_os_str()),
            false
        )
        .is_ok()
    );
    Ok(())
}

#[test]
fn first_party_requires_pinned_worker_before_startup() {
    assert!(super::worker_program(None, true, false).is_err());
    assert!(super::worker_program(None, false, true).is_err());
    assert!(super::worker_program(None, false, false).is_ok());
    assert!(super::worker_program(Some(std::ffi::OsStr::new("pinned")), true, true).is_ok());
}

#[test]
fn managed_prelude_keeps_sixty_cpu_seconds_for_public_and_authentication_callers() {
    assert_eq!(super::PUBLIC_PRELUDE_CPU_SECONDS, 60);
    assert_eq!(super::managed_prelude_cpu_seconds(None), 60);
    for probe in [
        "darwin-worker.mjs",
        "/tmp/acceptance/darwin-worker.mjs",
        "darwin-preview.mjs",
        "/tmp/acceptance/darwin-preview.mjs",
        "darwin-disconnect.mjs",
        "darwin-restart.mjs",
        "/opt/probes/not-darwin-cold.mjs",
    ] {
        assert_eq!(
            super::managed_prelude_cpu_seconds(Some(std::ffi::OsStr::new(probe))),
            60,
            "public or authentication probe {probe} changed the prelude CPU budget"
        );
    }
}

#[test]
fn managed_snapshot_prelude_uses_the_selected_cold_profile() {
    assert_eq!(super::SNAPSHOT_PRELUDE_CPU_SECONDS, 120);
    for probe in ["darwin-cold.mjs", "/tmp/acceptance/darwin-cold.mjs"] {
        assert_eq!(
            super::managed_prelude_cpu_seconds(Some(std::ffi::OsStr::new(probe))),
            120,
            "snapshot probe {probe} did not select the 120 CPU-second prelude"
        );
    }
}

#[test]
fn empty_pinned_worker_directory_is_rejected_before_startup() -> anyhow::Result<()> {
    for (first_party, host_mounts) in [(true, false), (false, true), (false, false)] {
        assert!(matches!(
            super::worker_program(Some(std::ffi::OsStr::new("")), first_party, host_mounts),
            Err(super::TestFixtureError::PinnedWorker)
        ));
    }
    assert_eq!(
        super::worker_program(Some(std::ffi::OsStr::new("pinned")), true, false)?,
        std::path::Path::new("pinned").join("trogon-sandbox-darwin-worker")
    );
    assert!(super::worker_program(None, false, false).is_ok());
    Ok(())
}
