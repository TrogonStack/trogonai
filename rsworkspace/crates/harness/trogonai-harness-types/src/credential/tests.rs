use super::*;

fn account(raw: &str) -> CredentialAccountId {
    CredentialAccountId::parse(raw).expect("a printable account id")
}

#[test]
fn a_subscription_speaks_for_its_account_and_for_no_other() {
    let first = CredentialAuthority::derive(CredentialSource::ChatgptSubscription, Some(&account("r-acct")));
    let signed_in_again = CredentialAuthority::derive(CredentialSource::ChatgptSubscription, Some(&account("r-acct")));
    let somebody_else = CredentialAuthority::derive(CredentialSource::ChatgptSubscription, Some(&account("s-acct")));

    assert_eq!(first, signed_in_again);
    assert_ne!(first, somebody_else);
    assert_eq!(
        CredentialAuthority::derive(CredentialSource::GrokSubscription, None),
        None,
        "an authority standing for any account would match every account"
    );
}

#[test]
fn a_gateway_credential_speaks_for_its_slot_and_not_for_its_key() {
    let api_key = CredentialAuthority::derive(CredentialSource::AiGatewayApiKey, None);
    let same_slot = CredentialAuthority::derive(CredentialSource::AiGatewayApiKey, Some(&account("ignored-account")));
    let stored_key = CredentialAuthority::derive(CredentialSource::StoredKey, None);

    assert_eq!(api_key, same_slot, "a rotated key is the same authority");
    assert_ne!(api_key, stored_key);
    for source in [
        CredentialSource::VercelOidcToken,
        CredentialSource::TrogonaiLogin,
        CredentialSource::HostManaged,
    ] {
        assert!(CredentialAuthority::derive(source, None).is_some());
    }
}

#[test]
fn a_slot_authority_is_the_digest_the_journal_fixtures_record() {
    // Recovery checkpoints persist this value, so a domain change orphans every one
    // written before it. The portable journal fixtures hold the same digest.
    let authority = CredentialAuthority::derive(CredentialSource::AiGatewayApiKey, None).expect("a slot authority");
    assert_eq!(
        authority.to_string(),
        "a783c5a6289f498c7585a1450131a999106d3a763a3f94056d4a145d6c09c893"
    );
}

#[test]
fn an_authority_written_down_reads_back_as_the_same_one() {
    let authority = CredentialAuthority::derive(CredentialSource::TrogonaiLogin, None).expect("a slot authority");
    let written = serde_json::to_string(&authority).expect("a digest serializes");

    assert_eq!(authority.to_string(), authority.digest().to_string());
    assert_eq!(
        serde_json::from_str::<CredentialAuthority>(&written).expect("a digest reads back"),
        authority
    );
}

#[test]
fn a_host_managed_lease_carries_no_local_authority() {
    let lease = CredentialLease::HostManaged;

    assert!(lease.secret().is_none());
    assert!(lease.account_id().is_none());
    assert!(lease.tenant().is_none());
    assert_eq!(lease.credential_source(), Some(CredentialSource::HostManaged));
}

#[test]
fn a_lease_that_was_lent_nothing_says_so_rather_than_naming_a_source() {
    let lease = CredentialLease::default();

    assert!(lease.secret().is_none());
    assert!(lease.credential_source().is_none());
}

#[test]
fn an_account_identifier_a_provider_could_not_have_written_is_refused() {
    assert_eq!(CredentialAccountId::parse(""), Err(CredentialAccountIdError));
    assert_eq!(
        CredentialAccountId::parse("acct with space"),
        Err(CredentialAccountIdError)
    );
    assert_eq!(
        CredentialAccountId::parse(&"a".repeat(1_025)),
        Err(CredentialAccountIdError)
    );

    let account = CredentialAccountId::parse("org-01ARZ3NDEKTSV4RRFFQ69G5FAV").expect("a printable account identifier");
    assert_eq!(account.as_str(), "org-01ARZ3NDEKTSV4RRFFQ69G5FAV");
    assert_eq!(
        CredentialAccountId::parse(&"a".repeat(1_024)).map(|id| id.as_str().len()),
        Ok(1_024)
    );
}
