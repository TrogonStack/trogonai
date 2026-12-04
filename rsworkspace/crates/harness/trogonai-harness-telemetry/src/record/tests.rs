use super::NetworkCallRecord;

#[test]
fn a_failure_name_keeps_only_the_leading_identifier() {
    assert_eq!(
        NetworkCallRecord::failure_name("Timeout(30s)").as_deref(),
        Some("Timeout")
    );
    assert_eq!(
        NetworkCallRecord::failure_name("too_large { limit: 5 }").as_deref(),
        Some("too_large")
    );
}

#[test]
fn a_failure_name_is_never_longer_than_the_limit_or_empty() {
    let long = "a".repeat(500);
    assert_eq!(
        NetworkCallRecord::failure_name(&long).map(|name| name.len()),
        Some(NetworkCallRecord::FAILURE_NAME_LIMIT)
    );
    assert_eq!(NetworkCallRecord::failure_name(" leading space"), None);
    assert_eq!(NetworkCallRecord::failure_name(""), None);
}
