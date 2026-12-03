use super::*;

#[test]
fn splits_the_registry_from_the_prefix() {
    let target: PublishTarget = "oci.localhost:8200/trogon-sandbox".parse().expect("parses");
    assert_eq!(target.registry(), "oci.localhost:8200");
    assert_eq!(target.repository("lease-a"), "trogon-sandbox/lease-a");
}

#[test]
fn a_nested_prefix_is_kept() {
    let target: PublishTarget = "r.io/a/b/".parse().expect("parses");
    assert_eq!(target.repository("x"), "a/b/x");
}

#[test]
fn a_bare_registry_is_refused() {
    assert_eq!(
        "oci.localhost:8200".parse::<PublishTarget>(),
        Err(PublishTargetError::NoPrefix("oci.localhost:8200".to_string()))
    );
}

#[test]
fn an_empty_part_is_refused() {
    assert!("/prefix".parse::<PublishTarget>().is_err());
    assert!("host/".parse::<PublishTarget>().is_err());
}
