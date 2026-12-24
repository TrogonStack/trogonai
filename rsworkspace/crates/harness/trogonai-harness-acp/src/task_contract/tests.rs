use super::*;

#[test]
fn a_request_without_a_contract_names_none() {
    assert_eq!(contract_from_params(None), Ok(None));
    let params = serde_json::json!({"_meta": {"trogonai": {"hooks": {}}}});
    assert_eq!(contract_from_params(Some(&params)), Ok(None));
}

#[test]
fn a_named_contract_is_read_as_ask_reads_one() {
    let params = serde_json::json!({"_meta": {"trogonai": {"contract": {
        "id": "fix", "goal": "g", "checks": [{"id": "t", "run": ["cargo", "test"]}]
    }}}});
    let contract = contract_from_params(Some(&params)).unwrap().unwrap();
    assert_eq!(contract.id().as_str(), "fix");
}

#[test]
fn a_malformed_contract_is_refused_with_its_reason() {
    let params = serde_json::json!({"_meta": {"trogonai": {"contract": {"goal": "g", "checks": []}}}});
    let error = contract_from_params(Some(&params)).unwrap_err();
    assert!(error.contains("at least one check"), "{error}");
}
