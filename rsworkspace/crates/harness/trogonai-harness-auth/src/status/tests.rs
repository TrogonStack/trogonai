use super::*;

#[test]
fn a_source_nobody_found_is_named_rather_than_left_blank() {
    assert_eq!(AuthStatus::new().active_source_label(), "missing");
    assert!(!AuthStatus::new().refreshable());
}

#[test]
fn only_a_signed_in_session_can_renew_itself_without_asking() {
    assert!(AuthStatus::from_source(CredentialSource::TrogonaiLogin).refreshable());
    for source in [
        CredentialSource::AiGatewayApiKey,
        CredentialSource::VercelOidcToken,
        CredentialSource::StoredKey,
    ] {
        assert!(
            !AuthStatus::from_source(source).refreshable(),
            "{source:?} has nothing to refresh from"
        );
    }
}

#[test]
fn a_credential_that_answered_needs_no_instructions() {
    let status = AuthStatus::from_source(CredentialSource::TrogonaiLogin);
    assert_eq!(status.missing_help(MissingHelpSurface::Cli), None);
    assert_eq!(status.missing_help(MissingHelpSurface::Interactive), None);
}

#[test]
fn the_way_back_in_is_worded_for_the_place_it_is_read() {
    let status = AuthStatus::new();
    assert_eq!(
        status.missing_help(MissingHelpSurface::Cli),
        Some(MISSING_CREDENTIAL_MESSAGE)
    );
    assert_eq!(
        status.missing_help(MissingHelpSurface::Interactive),
        Some(MISSING_INTERACTIVE_CREDENTIAL_MESSAGE)
    );
}

#[test]
fn a_store_that_could_not_be_read_says_that_instead_of_listing_ways_in() {
    let status = AuthStatus::new().with_stored_key_status(StoredKeyReadStatus::Unavailable);
    for surface in [MissingHelpSurface::Cli, MissingHelpSurface::Interactive] {
        assert_eq!(status.missing_help(surface), Some(UNREADABLE_STORE_MESSAGE));
    }
}

#[test]
fn a_store_that_answered_nothing_is_not_a_store_that_broke() {
    let status = AuthStatus::new().with_stored_key_status(StoredKeyReadStatus::NotFound);
    assert_eq!(
        status.missing_help(MissingHelpSurface::Cli),
        Some(MISSING_CREDENTIAL_MESSAGE)
    );
}

#[test]
fn a_doctor_line_says_what_is_configured_and_what_it_can_do() {
    assert_eq!(
        AuthStatus::from_source(CredentialSource::TrogonaiLogin).doctor_detail(),
        "trogonai-agent login is configured; refreshable=true"
    );
    assert_eq!(
        AuthStatus::from_source(CredentialSource::AiGatewayApiKey)
            .with_team("acme")
            .doctor_detail(),
        "AI_GATEWAY_API_KEY is configured; refreshable=false; team=acme"
    );
}

#[test]
fn an_aged_out_credential_says_so_before_it_says_whether_it_can_renew() {
    assert_eq!(
        AuthStatus::from_source(CredentialSource::TrogonaiLogin)
            .expired()
            .with_team("acme")
            .doctor_detail(),
        "trogonai-agent login is configured; session expired; refreshable=true; team=acme"
    );
}

#[test]
fn a_doctor_line_with_nothing_signed_in_is_the_way_back_in() {
    assert_eq!(AuthStatus::new().doctor_detail(), MISSING_CREDENTIAL_MESSAGE);
    assert_eq!(
        AuthStatus::new()
            .with_stored_key_status(StoredKeyReadStatus::Unavailable)
            .doctor_detail(),
        UNREADABLE_STORE_MESSAGE
    );
}

#[test]
fn a_status_carries_nothing_that_could_be_a_secret() {
    let status = AuthStatus::from_source(CredentialSource::StoredKey)
        .with_team("acme")
        .expired();
    assert_eq!(status.active_source(), Some(CredentialSource::StoredKey));
    assert_eq!(status.team(), Some("acme"));
    assert!(status.is_expired());
    assert_eq!(status.stored_key_status(), StoredKeyReadStatus::NotAttempted);
}

#[test]
fn an_unreadable_store_is_not_the_same_as_an_absent_one() {
    let absent = AuthStatus::new().with_stored_key_status(StoredKeyReadStatus::NotFound);
    assert_eq!(
        absent.missing_help(MissingHelpSurface::Cli),
        Some(MISSING_CREDENTIAL_MESSAGE)
    );

    let unreadable = AuthStatus::new()
        .with_stored_key_status(StoredKeyReadStatus::Unavailable)
        .with_failure(Some(crate::credential_failure::classify_credential_failure(
            CredentialSource::StoredKey,
            &crate::credentials::CredentialError::Secrets(trogonai_harness_host::SecretError::Unreadable),
        )));
    assert_eq!(
        unreadable.missing_help(MissingHelpSurface::Cli),
        Some(UNREADABLE_STORE_MESSAGE)
    );
    assert_eq!(
        unreadable.missing_help(MissingHelpSurface::Interactive),
        Some(UNREADABLE_STORE_MESSAGE)
    );
    assert_eq!(unreadable.doctor_detail(), UNREADABLE_STORE_MESSAGE);

    let resolved = AuthStatus::from_source(CredentialSource::TrogonaiLogin)
        .with_stored_key_status(StoredKeyReadStatus::Unavailable);
    assert!(resolved.missing_help(MissingHelpSurface::Cli).is_none());
}

#[test]
fn each_explicit_key_source_names_its_recovery() {
    let cases = [
        (
            CredentialSource::VercelOidcToken,
            "VERCEL_OIDC_TOKEN",
            "Set VERCEL_OIDC_TOKEN before starting trogonai",
        ),
        (
            CredentialSource::AiGatewayApiKey,
            "AI_GATEWAY_API_KEY",
            "Set AI_GATEWAY_API_KEY before starting trogonai",
        ),
        (CredentialSource::StoredKey, "stored API key", "/provider"),
    ];
    for (source, label, recovery) in cases {
        let status = AuthStatus::new().with_required_source(Some(source));
        for surface in [MissingHelpSurface::Cli, MissingHelpSurface::Interactive] {
            let help = status.missing_help(surface).expect("explicit source help");
            assert!(help.contains(label), "{source:?} help mentions {label}");
            assert!(help.contains(recovery), "{source:?} help mentions recovery");
            assert!(help.contains("no other credential was selected"));
            if source != CredentialSource::AiGatewayApiKey {
                assert!(!help.contains("AI_GATEWAY_API_KEY"));
            }
        }
    }
}

#[test]
fn a_selected_stored_key_read_failure_does_not_suggest_another_key() {
    let status = AuthStatus::new()
        .with_required_source(Some(CredentialSource::StoredKey))
        .with_stored_key_status(StoredKeyReadStatus::Unavailable)
        .with_failure(Some(crate::credential_failure::classify_credential_failure(
            CredentialSource::StoredKey,
            &crate::credentials::CredentialError::Secrets(trogonai_harness_host::SecretError::Unreadable),
        )));
    for surface in [MissingHelpSurface::Cli, MissingHelpSurface::Interactive] {
        let help = status.missing_help(surface).expect("selected stored key help");
        assert!(help.contains("could not be read"));
        assert!(help.contains("/provider"));
        assert!(!help.contains("AI_GATEWAY_API_KEY"));
    }

    let automatic = AuthStatus::new().with_stored_key_status(StoredKeyReadStatus::Unavailable);
    assert_eq!(
        automatic.missing_help(MissingHelpSurface::Cli),
        Some(UNREADABLE_STORE_MESSAGE)
    );

    let configured = AuthStatus::from_source(CredentialSource::AiGatewayApiKey);
    assert!(configured.missing_help(MissingHelpSurface::Cli).is_none());
}

#[test]
fn an_unavailable_explicit_trogonai_login_is_distinct_from_automatic_absence() {
    for read_status in [TrogonaiLoginReadStatus::Absent, TrogonaiLoginReadStatus::Unavailable] {
        let status = AuthStatus::new()
            .with_required_source(Some(CredentialSource::TrogonaiLogin))
            .with_trogonai_login_status(read_status);
        let help = status
            .missing_help(MissingHelpSurface::Cli)
            .expect("trogonai-agent login help");
        assert!(help.contains("Run trogonai-agent login"));
        assert!(help.contains("no other credential was selected"));
        let interactive = status
            .missing_help(MissingHelpSurface::Interactive)
            .expect("trogonai-agent login interactive help");
        assert!(interactive.contains("Run /login"));
        assert!(interactive.contains("no other credential was selected"));
    }
}
