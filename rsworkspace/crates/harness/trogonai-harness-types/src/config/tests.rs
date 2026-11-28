use super::*;

#[test]
fn every_backend_round_trips_through_its_label() {
    for backend in [
        BackendKind::MacOs,
        BackendKind::Vercel,
        BackendKind::JustBash,
        BackendKind::None,
        BackendKind::Auto,
    ] {
        assert_eq!(backend.label().parse(), Ok(backend));
    }
}

#[test]
fn a_backend_typed_with_stray_spacing_or_capitals_still_parses() {
    assert_eq!("  MacOS \n".parse(), Ok(BackendKind::MacOs));
    assert_eq!("JUST-BASH".parse(), Ok(BackendKind::JustBash));
    assert_eq!(
        "just_bash".parse::<BackendKind>(),
        Err(UnknownBackendError("just_bash".to_owned())),
    );
    assert_eq!("".parse::<BackendKind>(), Err(UnknownBackendError(String::new())),);
}

#[test]
fn a_credential_source_round_trips_through_its_persisted_name() {
    for source in [
        CredentialSource::VercelOidcToken,
        CredentialSource::AiGatewayApiKey,
        CredentialSource::TrogonaiLogin,
        CredentialSource::StoredKey,
    ] {
        assert_eq!(source.label().parse(), Ok(source));
    }
}

#[test]
fn a_credential_source_trogonai_did_not_write_is_not_guessed_at() {
    assert_eq!(
        "keychain".parse::<CredentialSource>(),
        Err(UnknownCredentialSourceError("keychain".to_owned())),
    );
    assert_eq!(
        "TROGONAI_LOGIN".parse::<CredentialSource>(),
        Err(UnknownCredentialSourceError("TROGONAI_LOGIN".to_owned())),
    );
    assert_eq!(
        " trogonai_login".parse::<CredentialSource>(),
        Err(UnknownCredentialSourceError(" trogonai_login".to_owned())),
    );
}

#[test]
fn a_conversation_starts_out_in_no_established_language() {
    let language = ConversationLanguage::default();
    assert_eq!(language.as_str(), "und");
    assert!(language.is_undetermined());
    assert!(!ConversationLanguage::new("en-US").expect("a tag").is_undetermined());
}

#[test]
fn a_language_tag_is_taken_without_the_whitespace_around_it() {
    assert_eq!(ConversationLanguage::new("  pt-BR\n").expect("a tag").as_str(), "pt-BR",);
}

#[test]
fn a_session_list_omits_an_undetermined_language_and_names_the_rest() {
    assert_eq!(ConversationLanguage::default().session_list_label(), None,);
    assert_eq!(
        ConversationLanguage::new("und-Latn")
            .expect("a script tag")
            .session_list_label()
            .map(Cow::into_owned),
        Some("Latin script".to_owned()),
    );
    assert_eq!(
        ConversationLanguage::new("es")
            .expect("a language tag")
            .session_list_label()
            .map(Cow::into_owned),
        Some("Spanish".to_owned()),
    );
    assert_eq!(
        ConversationLanguage::new("en-US")
            .expect("a language tag")
            .session_list_label()
            .map(Cow::into_owned),
        Some("English".to_owned()),
    );
    assert_eq!(
        ConversationLanguage::new("und-zzzz")
            .expect("a script tag")
            .session_list_label()
            .map(Cow::into_owned),
        Some("und-zzzz".to_owned()),
    );
    assert_eq!(
        ConversationLanguage::new("xx-YY")
            .expect("a language tag")
            .session_list_label()
            .map(Cow::into_owned),
        Some("xx-YY".to_owned()),
    );
}

#[test]
fn a_language_tag_that_is_empty_or_oversized_is_refused() {
    assert_eq!(ConversationLanguage::new("   "), Err(ConversationLanguageError::Empty),);
    let long = "x".repeat(ConversationLanguage::MAX_BYTES + 1);
    assert_eq!(
        ConversationLanguage::new(&long),
        Err(ConversationLanguageError::TooLong {
            length: ConversationLanguage::MAX_BYTES + 1,
            max: ConversationLanguage::MAX_BYTES,
        }),
    );
    assert!(ConversationLanguage::new(&"x".repeat(ConversationLanguage::MAX_BYTES)).is_ok());
}

#[test]
fn the_three_spellings_of_automatic_effort_all_mean_the_same_thing() {
    for spelling in ["auto", "adaptive", "default", "AUTO", "Default"] {
        assert_eq!(spelling.parse(), Ok(ReasoningEffort::Auto));
    }
    assert!(ReasoningEffort::default().is_default());
    assert_eq!(ReasoningEffort::Auto.gateway_value(), None);
    assert_eq!(ReasoningEffort::Auto.label(), "auto");
    assert_eq!(ReasoningEffort::Auto.display_label(), "default");
}

#[test]
fn a_named_effort_keeps_the_case_the_provider_uses() {
    let effort: ReasoningEffort = "xHigh".parse().expect("a name");
    assert_eq!(effort.label(), "xHigh");
    assert_eq!(effort.display_label(), "xHigh");
    assert_eq!(effort.gateway_value(), Some("xHigh"));
    assert!(!effort.is_default());
    assert_ne!(effort, "xhigh".parse().expect("a name"));
}

#[test]
fn an_effort_name_holds_nothing_that_could_change_a_request() {
    assert_eq!(EffortName::new(""), Err(EffortNameError::Empty));
    assert_eq!(
        EffortName::new("high effort"),
        Err(EffortNameError::Unnameable("high effort".to_owned())),
    );
    assert_eq!(
        EffortName::new("high\"}"),
        Err(EffortNameError::Unnameable("high\"}".to_owned())),
    );
    assert!(EffortName::new("gpt-5.1_high").is_ok());

    let long = "x".repeat(EffortName::MAX_BYTES + 1);
    assert_eq!(
        EffortName::new(&long),
        Err(EffortNameError::TooLong {
            length: EffortName::MAX_BYTES + 1,
            max: EffortName::MAX_BYTES,
        }),
    );
}

#[test]
fn an_effort_round_trips_through_the_label_it_is_configured_by() {
    for raw in ["auto", "high", "gpt-5.1_high"] {
        let effort: ReasoningEffort = raw.parse().expect("an effort");
        assert_eq!(effort.label().parse(), Ok(effort));
    }
}

#[test]
fn a_configured_value_survives_a_round_trip_through_json() {
    let effort: ReasoningEffort = "high".parse().expect("an effort");
    let encoded = serde_json::to_string(&effort).expect("an effort encodes");
    assert_eq!(encoded, "\"high\"");
    assert_eq!(
        serde_json::from_str::<ReasoningEffort>(&encoded).expect("an effort decodes"),
        effort,
    );

    assert_eq!(
        serde_json::to_string(&BackendKind::JustBash).expect("a backend encodes"),
        "\"just-bash\"",
    );
    assert_eq!(
        serde_json::to_string(&CredentialSource::VercelOidcToken).expect("a source encodes"),
        "\"vercel_oidc_token\"",
    );
    assert_eq!(
        serde_json::to_string(&ConversationLanguage::default()).expect("a tag encodes"),
        "\"und\"",
    );
    assert!(serde_json::from_str::<ConversationLanguage>("\"\"").is_err());
}
