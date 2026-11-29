use trogonai_harness_types::Credential;

use super::*;

#[test]
fn host_managed_turns_never_borrow_local_authority() {
    let secret = Credential::new("secret").expect("a credential");
    let lease = active_credential_lease(Some(&secret), Some(CredentialSource::HostManaged), None, None);
    assert_eq!(lease, CredentialLease::HostManaged);
    assert!(lease.secret().is_none());
}

#[test]
fn direct_turns_lend_the_secret_they_carry() {
    let secret = Credential::new("secret").expect("a credential");
    let account = CredentialAccountId::parse("r-acct").expect("an account");
    let team = TeamId::parse("team-a").expect("a team");
    let lease = active_credential_lease(
        Some(&secret),
        Some(CredentialSource::ChatgptSubscription),
        Some(&account),
        Some(&team),
    );
    assert_eq!(lease.secret(), Some(&secret));
    assert_eq!(lease.credential_source(), Some(CredentialSource::ChatgptSubscription));
    assert_eq!(lease.account_id(), Some(&account));
    assert_eq!(lease.tenant(), Some(&team));
}
