#[test]
fn backend_failure_is_not_an_expected_policy_refusal() {
    let response = super::GetAccountLimitsResponse::Denied(trogon_sandbox_contract::LeaseError::Backend {
        message: "synthetic backend failure".to_owned(),
    });
    assert!(matches!(
        super::classify_broker_response(response),
        Err(super::DevError::BrokerBackend)
    ));
}

#[test]
fn only_unauthorized_is_expected_policy_refusal() {
    let response = super::GetAccountLimitsResponse::Denied(trogon_sandbox_contract::LeaseError::Unauthorized {
        reason: "synthetic refusal".to_owned(),
    });
    assert!(matches!(
        super::classify_broker_response(response),
        Err(super::DevError::BrokerRefused)
    ));
}
