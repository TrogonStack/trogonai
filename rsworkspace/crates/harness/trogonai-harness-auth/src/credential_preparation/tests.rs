use super::*;
use crate::credential_types::LoadFailure;
use crate::oauth::OAuthError;
use crate::transport::TransportError;
use trogonai_harness_types::Credential;

const NOW: UnixMillis = UnixMillis::new(100);

fn token(raw: &str) -> Credential {
    Credential::new(raw).expect("a non-empty credential")
}

#[test]
fn requested_source_follows_provider_authority() {
    let cases = [
        (ProviderId::Gateway, None, None),
        (
            ProviderId::Gateway,
            Some(CredentialSource::TrogonaiLogin),
            Some(CredentialSource::TrogonaiLogin),
        ),
        (
            ProviderId::Gateway,
            Some(CredentialSource::StoredKey),
            Some(CredentialSource::StoredKey),
        ),
        (
            ProviderId::Gateway,
            Some(CredentialSource::AiGatewayApiKey),
            Some(CredentialSource::AiGatewayApiKey),
        ),
        (
            ProviderId::Gateway,
            Some(CredentialSource::VercelOidcToken),
            Some(CredentialSource::VercelOidcToken),
        ),
        (ProviderId::Gateway, Some(CredentialSource::ChatgptSubscription), None),
        (ProviderId::Gateway, Some(CredentialSource::GrokSubscription), None),
        (
            ProviderId::Codex,
            Some(CredentialSource::TrogonaiLogin),
            Some(CredentialSource::ChatgptSubscription),
        ),
        (
            ProviderId::Grok,
            Some(CredentialSource::TrogonaiLogin),
            Some(CredentialSource::GrokSubscription),
        ),
    ];

    for (provider, preferred, required) in cases {
        assert_eq!(
            requested_source(provider, preferred),
            required,
            "provider={provider:?} preferred={preferred:?}"
        );
    }
}

#[test]
fn preparation_blocks_an_unavailable_explicit_source() {
    let mut resolution = Resolution {
        trogonai_login_status: TrogonaiLoginReadStatus::Unavailable,
        ..Resolution::default()
    };
    assert_eq!(
        prepare_resolved_credential(ProviderId::Gateway, NOW, &mut resolution),
        Err(CredentialPreparationError::StorageUnavailable)
    );
}

#[test]
fn preparation_moves_one_fresh_provider_authorized_credential() {
    let mut resolution = Resolution {
        credential: Some(SelectedCredential {
            token: token("fresh-token"),
            source: CredentialSource::TrogonaiLogin,
            team_id: Some("rust-fixture-team".into()),
            ..SelectedCredential::new(token("unused"), CredentialSource::TrogonaiLogin)
        }),
        ..Resolution::default()
    };
    let prepared = prepare_resolved_credential(ProviderId::Gateway, NOW, &mut resolution)
        .expect("a usable credential")
        .expect("preparation should succeed");
    assert!(resolution.credential.is_none());
    assert_eq!(prepared.source, CredentialSource::TrogonaiLogin);
    assert_eq!(prepared.token.expose(), "fresh-token");
    assert_eq!(prepared.gateway_team(), Some("rust-fixture-team"));
}

#[test]
fn preparation_rejects_refresh_due_and_provider_mismatched_credentials() {
    let cases = [
        (
            ProviderId::Gateway,
            SelectedCredential {
                token: token("expired-token"),
                source: CredentialSource::TrogonaiLogin,
                team_id: Some("rust-fixture-team".into()),
                refresh_after: Some(NOW),
                ..SelectedCredential::new(token("unused"), CredentialSource::TrogonaiLogin)
            },
        ),
        (
            ProviderId::Codex,
            SelectedCredential::new(token("gateway-token"), CredentialSource::AiGatewayApiKey),
        ),
    ];

    for (provider, credential) in cases {
        let mut resolution = Resolution {
            credential: Some(credential),
            ..Resolution::default()
        };
        assert!(
            prepare_resolved_credential(provider, NOW, &mut resolution)
                .expect("blocked credentials are not errors")
                .is_none()
        );
    }
}

#[test]
fn preparation_preserves_failure_categories_across_providers() {
    let cases = [
        (
            CredentialError::StorageUnavailable,
            CredentialPreparationError::StorageUnavailable,
        ),
        (
            CredentialError::OAuth(OAuthError::Transport(TransportError::Failed("connection reset".into()))),
            CredentialPreparationError::TemporarilyUnavailable,
        ),
        (
            CredentialError::SessionCleanupUncertain,
            CredentialPreparationError::PersistenceUncertain,
        ),
    ];

    for provider in [ProviderId::Gateway, ProviderId::Codex, ProviderId::Grok] {
        for (original, expected) in &cases {
            let login_source = ProviderEntry::of(provider)
                .map(|entry| entry.login_source)
                .unwrap_or(CredentialSource::Configured);
            let mut resolution = Resolution {
                failure: Some(LoadFailure {
                    source: login_source,
                    error: original.clone(),
                }),
                ..Resolution::default()
            };
            assert_eq!(
                prepare_resolved_credential(provider, NOW, &mut resolution),
                Err(*expected),
                "provider={provider:?} error={original:?}"
            );
        }

        let login_source = ProviderEntry::of(provider)
            .map(|entry| entry.login_source)
            .unwrap_or(CredentialSource::Configured);
        let mut rejected = Resolution {
            failure: Some(LoadFailure {
                source: login_source,
                error: CredentialError::OAuth(OAuthError::InvalidGrant),
            }),
            ..Resolution::default()
        };
        assert!(
            prepare_resolved_credential(provider, NOW, &mut rejected)
                .expect("invalid credentials ask for sign-in")
                .is_none()
        );
    }
}

#[test]
fn preparation_failure_text_names_storage_and_sign_in_distinctly() {
    assert_eq!(
        preparation_failure_text_for_error(ProviderId::Gateway, CredentialPreparationError::StorageUnavailable),
        "Vercel AI Gateway: Saved credential storage is unavailable. Check the saved credential, then retry."
    );
    assert_eq!(
        preparation_failure_text(ProviderId::Codex, &CredentialError::OAuth(OAuthError::InvalidGrant)),
        "Codex subscription requires a new sign-in."
    );
}
