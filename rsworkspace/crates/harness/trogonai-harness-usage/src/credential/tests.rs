use super::*;

fn selected(source: CredentialSource) -> SelectedCredential {
    SelectedCredential::new(Bearer::new("tok_1").unwrap(), source)
}

#[test]
fn a_sign_in_falls_back_to_the_local_record_exactly_when_its_usage_cannot_be_read() {
    for source in [
        CredentialSource::VercelOidcToken,
        CredentialSource::AiGatewayApiKey,
        CredentialSource::TrogonaiLogin,
        CredentialSource::StoredKey,
        CredentialSource::ChatgptSubscription,
        CredentialSource::GrokSubscription,
        CredentialSource::HostManaged,
        CredentialSource::Configured,
    ] {
        assert_eq!(
            Credential::from_selected(&selected(source)).is_none(),
            crate::local::LocalSignIn::of(source, trogonai_harness_types::ProviderId::Gateway).is_some(),
            "{source:?}"
        );
    }
}

#[test]
fn each_sign_in_reads_the_usage_its_provider_reports() {
    let mut login = selected(CredentialSource::TrogonaiLogin);
    login.team_id = Some("r-team".to_owned());
    login.team_slug = Some("team-one".to_owned());
    login.account_id = Some("r-acct".to_owned());
    let member = Credential::from_selected(&login).unwrap();
    assert_eq!(member.scope, Scope::Member);
    assert_eq!(member.team.as_deref(), Some("r-team"));
    assert_eq!(member.subject, "r-acct");
    assert_eq!(member.account_id, None);
    assert_eq!(member.label, "team-one (trogonai-agent login)");

    let mut teamless = selected(CredentialSource::TrogonaiLogin);
    teamless.team_id = Some("s-team".to_owned());
    let by_id = Credential::from_selected(&teamless).unwrap();
    assert_eq!(by_id.subject, "s-team");
    assert_eq!(by_id.label, "s-team (trogonai-agent login)");
    let nobody = Credential::from_selected(&selected(CredentialSource::TrogonaiLogin)).unwrap();
    assert_eq!(nobody.subject, "");
    assert_eq!(nobody.label, "no team (trogonai-agent login)");

    let stored = Credential::from_selected(&selected(CredentialSource::StoredKey)).unwrap();
    assert_eq!(
        (stored.scope, stored.subject.as_str(), stored.label.as_str()),
        (Scope::ApiKey, "tok_1", "API key (stored)")
    );
    let env = Credential::from_selected(&selected(CredentialSource::AiGatewayApiKey)).unwrap();
    assert_eq!(env.label, "API key (AI_GATEWAY_API_KEY)");
    assert_eq!(env.team, None);

    let mut chatgpt = selected(CredentialSource::ChatgptSubscription);
    chatgpt.account_id = Some("acct_c".to_owned());
    let codex = Credential::from_selected(&chatgpt).unwrap();
    assert_eq!(codex.scope, Scope::Codex);
    assert_eq!(codex.subject, "acct_c");
    assert_eq!(codex.account_id.as_deref(), Some("acct_c"));
    assert_eq!(codex.label, "codex (ChatGPT)");

    let grok = Credential::from_selected(&selected(CredentialSource::GrokSubscription)).unwrap();
    assert_eq!(grok.scope, Scope::Grok);
    assert_eq!(grok.subject, "tok_1");
    assert_eq!(grok.account_id, None);
    assert_eq!(grok.label, "grok (xAI)");

    for source in [
        CredentialSource::VercelOidcToken,
        CredentialSource::HostManaged,
        CredentialSource::Configured,
    ] {
        assert_eq!(Credential::from_selected(&selected(source)), None);
    }
    let empty = SelectedCredential::new(Bearer::empty(), CredentialSource::StoredKey);
    assert_eq!(Credential::from_selected(&empty), None);
}

#[test]
fn a_missing_sign_in_says_whether_a_message_would_renew_it() {
    assert_eq!(Unavailable::missing(None), Unavailable::NoGatewaySignIn);
    assert_eq!(
        Unavailable::missing(Some(CredentialSource::TrogonaiLogin)),
        Unavailable::NoGatewaySignIn
    );
    assert_eq!(
        Unavailable::missing(Some(CredentialSource::StoredKey)),
        Unavailable::NoGatewaySignIn
    );
    assert_eq!(
        Unavailable::missing(Some(CredentialSource::ChatgptSubscription)),
        Unavailable::RefreshNeeded
    );
    assert_eq!(
        Unavailable::missing(Some(CredentialSource::GrokSubscription)),
        Unavailable::RefreshNeeded
    );
    assert_eq!(
        Unavailable::missing(Some(CredentialSource::Configured)),
        Unavailable::UnsupportedProvider
    );
}
