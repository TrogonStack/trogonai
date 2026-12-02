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
