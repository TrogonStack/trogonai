use super::*;

fn tenant(value: &str) -> NodeId {
    NodeId {
        value: value.to_owned(),
    }
}

#[test]
fn series_is_the_tenant_token_set_store() {
    let series = TokenSetSeries::for_tenant(&tenant("tenant-node")).expect("series");
    assert_eq!(series.as_str(), "tenant-node.token-sets");
}

#[test]
fn series_refuses_an_ambiguous_tenant() {
    assert_eq!(
        TokenSetSeries::for_tenant(&tenant("tenant.with.dot")),
        Err(TokenSetKeySelectionError::Invalid)
    );
    assert_eq!(
        TokenSetSeries::for_tenant(&tenant("")),
        Err(TokenSetKeySelectionError::Invalid)
    );
}

#[test]
fn key_series_requires_a_positive_generation() {
    let key_ref = KeyRef::new("key-1").expect("key ref");
    assert_eq!(
        TokenSetKeySeries::new(&tenant("tenant-node"), 0, key_ref),
        Err(TokenSetKeySelectionError::Invalid)
    );
}
