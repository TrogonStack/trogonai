#[test]
fn lifecycle_without_sdk_probe_is_rejected_before_startup() {
    assert!(super::test_max_leases(None, None, None, None, true).is_err());
}

#[test]
fn ordinary_fixture_does_not_require_sdk_probe() {
    assert_eq!(super::test_max_leases(None, None, None, None, false).unwrap(), None);
}

#[test]
fn lifecycle_accepts_existing_sdk_probe() {
    let probe = tempfile::NamedTempFile::new().unwrap();
    assert_eq!(
        super::test_max_leases(None, None, Some(probe.path().as_os_str()), None, true).unwrap(),
        None
    );
}

#[test]
fn fixture_prerequisites_have_typed_errors() {
    let file = tempfile::NamedTempFile::new().unwrap();
    let directory = tempfile::tempdir().unwrap();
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
        let error = result.unwrap_err();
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
}

#[test]
fn first_party_requires_pinned_worker_before_startup() {
    assert!(super::worker_program(None, true, false).is_err());
    assert!(super::worker_program(None, false, true).is_err());
    assert!(super::worker_program(None, false, false).is_ok());
    assert!(super::worker_program(Some(std::ffi::OsStr::new("pinned")), true, true).is_ok());
}

#[test]
fn empty_pinned_worker_directory_is_rejected_before_startup() {
    for (first_party, host_mounts) in [(true, false), (false, true), (false, false)] {
        assert!(matches!(
            super::worker_program(Some(std::ffi::OsStr::new("")), first_party, host_mounts),
            Err(super::TestFixtureError::PinnedWorker)
        ));
    }
    assert_eq!(
        super::worker_program(Some(std::ffi::OsStr::new("pinned")), true, false).unwrap(),
        std::path::Path::new("pinned").join("trogon-sandbox-darwin-worker")
    );
    assert!(super::worker_program(None, false, false).is_ok());
}
