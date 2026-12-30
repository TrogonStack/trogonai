use super::super::constants::SESSION_EVENTS_STREAM;
use super::*;

#[test]
fn series_key_rejects_non_session_streams() {
    let files: SeriesId = format!("{}.OBJ_files", nkeys::KeyPair::new_account().public_key())
        .parse()
        .unwrap();
    assert!(matches!(
        series_key(&files, SESSION_EVENTS_STREAM),
        Err(SessionInvalidationWatchError::Series)
    ));
}

#[test]
fn series_key_rejects_tenant_without_account_checksum() {
    // Valid TenantId shape (length/prefix/alphabet) but CRC fails nkeys checksum.
    let bad: SeriesId = "AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA2.SESSION_EVENTS"
        .parse()
        .unwrap();
    assert!(matches!(
        series_key(&bad, SESSION_EVENTS_STREAM),
        Err(SessionInvalidationWatchError::Series)
    ));
}

#[test]
fn apply_revision_is_monotonic() {
    assert_eq!(apply_revision(0, 0), 0);
    assert_eq!(apply_revision(3, 10), 10);
    assert_eq!(apply_revision(10, 4), 10);
}
