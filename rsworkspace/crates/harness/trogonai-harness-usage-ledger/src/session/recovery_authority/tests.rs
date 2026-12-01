use super::*;

#[test]
fn potentially_sent_recovery_rejects_missing_or_changed_credential_authority() {
    let identity = CredentialAuthority::derive(
        CredentialSource::ChatgptSubscription,
        Some(&CredentialAccountId::parse("r-acct").expect("an account")),
    )
    .expect("an authority");

    assert!(!should_reject_recovery_authority(
        false,
        false,
        1,
        Some(CredentialSource::ChatgptSubscription),
        Some(identity),
        Some(CredentialSource::ChatgptSubscription),
        Some(&CredentialAccountId::parse("r-acct").expect("an account")),
    ));
    assert!(should_reject_recovery_authority(
        false,
        false,
        1,
        Some(CredentialSource::ChatgptSubscription),
        Some(identity),
        Some(CredentialSource::ChatgptSubscription),
        Some(&CredentialAccountId::parse("s-acct").expect("another account")),
    ));

    let gateway_identity = CredentialAuthority::derive(CredentialSource::AiGatewayApiKey, None).expect("authority");
    assert!(!should_reject_recovery_authority(
        false,
        false,
        1,
        Some(CredentialSource::AiGatewayApiKey),
        Some(gateway_identity),
        Some(CredentialSource::AiGatewayApiKey),
        None,
    ));
    assert!(should_reject_recovery_authority(
        false,
        false,
        1,
        Some(CredentialSource::AiGatewayApiKey),
        Some(gateway_identity),
        Some(CredentialSource::StoredKey),
        None,
    ));

    assert!(!should_reject_recovery_authority(
        false,
        false,
        0,
        None,
        None,
        Some(CredentialSource::ChatgptSubscription),
        Some(&CredentialAccountId::parse("r-acct").expect("an account")),
    ));

    assert!(should_reject_recovery_authority(
        true,
        false,
        1,
        Some(CredentialSource::ChatgptSubscription),
        Some(identity),
        Some(CredentialSource::ChatgptSubscription),
        Some(&CredentialAccountId::parse("r-acct").expect("an account")),
    ));
    assert!(should_reject_recovery_authority(true, false, 1, None, None, None, None));
}
