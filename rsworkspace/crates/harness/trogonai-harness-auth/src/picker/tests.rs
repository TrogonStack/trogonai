use super::*;

/// The teams a fetch came back with.
fn teams() -> Vec<Team> {
    vec![
        Team::new("r-team", "acme", "Acme Rockets"),
        Team::new("s-team", "globex", "Globex"),
        Team::new("team_3", "acme-labs", "Initech"),
    ]
}

/// A machine with both an environment key and a signed-in session.
fn two_sources() -> SourceSet {
    SourceSet::empty()
        .with(CredentialSource::AiGatewayApiKey)
        .with(CredentialSource::TrogonaiLogin)
}

#[test]
fn the_first_run_offers_every_way_to_connect_and_nothing_else() {
    let view = PickerView {
        include_skip: true,
        ..PickerView::default()
    };

    assert_eq!(view.choice_count(), connection_choice_count());
    assert_eq!(view.choice_at(0), Some(Choice::Action(AcquisitionAction::Login)));
    if !cfg!(target_arch = "wasm32") {
        assert_eq!(view.choice_at(1), Some(Choice::Action(AcquisitionAction::ChatgptLogin)));
        assert_eq!(view.choice_at(2), Some(Choice::Action(AcquisitionAction::GrokLogin)));
        assert_eq!(view.choice_at(3), Some(Choice::Action(AcquisitionAction::Setup)));
        assert_eq!(view.choice_at(4), None);
    }
    assert_eq!(
        view.choice_label(Choice::Action(AcquisitionAction::Setup)),
        "Add an API key",
        "a person with nothing yet is told what the row gets them"
    );
}

#[test]
fn a_run_that_already_has_a_credential_offers_changing_it() {
    let view = PickerView::default();

    assert_eq!(view.choice_count(), 4);
    assert_eq!(view.choice_at(0), Some(Choice::Action(AcquisitionAction::Connections)));
    if !cfg!(target_arch = "wasm32") {
        assert_eq!(
            view.choice_at(1),
            Some(Choice::Action(AcquisitionAction::SwitchProvider))
        );
    }
    assert_eq!(
        view.choice_at(3),
        Some(Choice::Action(AcquisitionAction::SwitchCredential))
    );
}

#[test]
fn changing_team_is_shown_but_cannot_be_taken_without_signing_in() {
    let view = PickerView::default();
    let change = Choice::Action(AcquisitionAction::ChangeTeam);

    assert!(!view.choice_enabled(change));
    assert_eq!(view.choice_description(change), "sign in first");

    let signed_in = PickerView {
        trogonai_login_session_available: true,
        ..PickerView::default()
    };

    assert!(signed_in.choice_enabled(change));
    assert_eq!(signed_in.choice_description(change), "choose a team");
}

#[test]
fn switching_credentials_leaves_subscription_sources_on_their_own_routes() {
    let sources = SourceSet::empty()
        .with(CredentialSource::TrogonaiLogin)
        .with(CredentialSource::ChatgptSubscription)
        .with(CredentialSource::GrokSubscription);
    let view = PickerView {
        stage: PickerStage::SwitchCredential,
        available_sources: sources,
        active_source: Some(CredentialSource::TrogonaiLogin),
        ..PickerView::default()
    };

    assert_eq!(view.choice_count(), 2);
    assert_eq!(view.choice_at(0), Some(Choice::Source(CredentialSource::TrogonaiLogin)));
    assert_eq!(view.choice_at(1), Some(Choice::Action(AcquisitionAction::Automatic)));
}

#[test]
fn switching_credentials_lists_what_is_there_and_then_the_way_back() {
    let view = PickerView {
        stage: PickerStage::SwitchCredential,
        available_sources: two_sources(),
        active_source: Some(CredentialSource::TrogonaiLogin),
        ..PickerView::default()
    };

    assert_eq!(view.choice_count(), 3);
    assert_eq!(
        view.choice_at(0),
        Some(Choice::Source(CredentialSource::AiGatewayApiKey)),
        "rows are numbered in the order credentials resolve in"
    );
    assert_eq!(view.choice_at(1), Some(Choice::Source(CredentialSource::TrogonaiLogin)));
    assert_eq!(view.choice_at(2), Some(Choice::Action(AcquisitionAction::Automatic)));
    assert_eq!(view.choice_at(3), None);
    assert_eq!(
        view.choice_description(Choice::Source(CredentialSource::TrogonaiLogin)),
        "current"
    );
    assert_eq!(
        view.choice_description(Choice::Source(CredentialSource::AiGatewayApiKey)),
        "available"
    );
}

#[test]
fn a_typed_query_narrows_the_teams_and_the_rows_still_name_the_right_ones() {
    let teams = teams();
    let view = PickerView {
        stage: PickerStage::ChangeTeam,
        teams: &teams,
        team_query: "ACME",
        ..PickerView::default()
    };

    assert_eq!(view.choice_count(), 2);
    assert_eq!(view.choice_at(0), Some(Choice::Team(0)));
    assert_eq!(
        view.choice_at(1),
        Some(Choice::Team(2)),
        "a row names where the team sits in the fetched list, not in the filtered one"
    );
    assert_eq!(view.choice_label(Choice::Team(2)), "Initech");
}

#[test]
fn the_team_a_session_is_already_in_is_marked_however_it_was_named() {
    let teams = teams();
    let by_id = PickerView {
        stage: PickerStage::ChangeTeam,
        teams: &teams,
        current_team: Some("s-team"),
        ..PickerView::default()
    };
    let by_slug = PickerView {
        current_team: Some("globex"),
        ..by_id.clone()
    };

    assert_eq!(by_id.choice_description(Choice::Team(1)), "current");
    assert_eq!(by_slug.choice_description(Choice::Team(1)), "current");
    assert_eq!(by_id.choice_description(Choice::Team(0)), "");
}

#[test]
fn a_row_selected_on_another_screen_leaves_this_one_at_the_top() {
    let view = PickerView {
        stage: PickerStage::SwitchCredential,
        available_sources: two_sources(),
        selected_choice: Some(Choice::Action(AcquisitionAction::ChangeTeam)),
        ..PickerView::default()
    };

    assert_eq!(view.selected_index(), 0);
    assert!(!view.choice_is_selected(Choice::Action(AcquisitionAction::Automatic)));
}

#[test]
fn the_row_a_person_is_on_is_the_one_the_screen_reports() {
    let view = PickerView {
        stage: PickerStage::SwitchCredential,
        available_sources: two_sources(),
        selected_choice: Some(Choice::Action(AcquisitionAction::Automatic)),
        ..PickerView::default()
    };

    assert_eq!(view.selected_index(), 2);
    assert!(view.choice_is_selected(Choice::Action(AcquisitionAction::Automatic)));
}

#[test]
fn waiting_on_a_sign_in_is_a_screen_with_no_rows_to_move_between() {
    let view = PickerView {
        stage: PickerStage::SignIn,
        ..PickerView::default()
    };

    assert_eq!(view.choice_count(), 0);
    assert_eq!(view.choice_at(0), None);
}

#[test]
fn a_run_with_nothing_signed_in_cannot_say_whether_it_has_a_team() {
    let view = View {
        active_source: None,
        available_inactive_sources: SourceSet::empty(),
        selected_team: None,
        refreshable: false,
        stored_key_status: StoredKeyReadStatus::NotAttempted,
        onboarding_skipped: false,
    };

    assert_eq!(view.gateway_team_status(), GatewayTeamStatus::Unknown);
    assert_eq!(view.active_source_label(), MISSING_SOURCE_LABEL);
}

#[test]
fn a_signed_in_run_says_whether_a_team_was_picked() {
    let unset = View {
        active_source: Some(CredentialSource::TrogonaiLogin),
        available_inactive_sources: SourceSet::empty(),
        selected_team: None,
        refreshable: true,
        stored_key_status: StoredKeyReadStatus::NotAttempted,
        onboarding_skipped: false,
    };
    let set = View {
        selected_team: Some("r-team".to_owned()),
        ..unset.clone()
    };

    assert_eq!(unset.gateway_team_status(), GatewayTeamStatus::Unset);
    assert_eq!(unset.gateway_team_status().label(), "unset");
    assert_eq!(set.gateway_team_status(), GatewayTeamStatus::Set);
    assert_eq!(set.gateway_team_status().label(), "set");
}

#[test]
fn a_set_is_walked_in_the_order_credentials_resolve_in() {
    let set: SourceSet = [CredentialSource::StoredKey, CredentialSource::VercelOidcToken]
        .into_iter()
        .collect();

    assert_eq!(set.count(), 2);
    assert_eq!(
        set.iter().collect::<Vec<_>>(),
        vec![CredentialSource::VercelOidcToken, CredentialSource::StoredKey]
    );
    assert_eq!(set.at(1), Some(CredentialSource::StoredKey));
    assert_eq!(set.at(2), None);
    assert!(!set.contains(CredentialSource::TrogonaiLogin));
}

#[test]
fn a_typed_query_takes_printable_bytes_and_ignores_the_rest() {
    let mut query = TeamQuery::new();

    assert!(query.is_empty());
    assert_eq!(query.push(b'v'), Keystroke::Accepted);
    assert_eq!(query.push(0x1b), Keystroke::Ignored);
    assert_eq!(query.push(0x7f), Keystroke::Ignored);
    assert_eq!(query.push(b'c'), Keystroke::Accepted);

    assert_eq!(query.as_str(), "vc");
    assert!(!query.is_empty());
}

#[test]
fn a_query_stops_taking_bytes_rather_than_growing_without_end() {
    let mut query = TeamQuery::new();
    for _ in 0..MAX_TEAM_QUERY_BYTES {
        assert_eq!(query.push(b'a'), Keystroke::Accepted);
    }

    assert_eq!(query.push(b'a'), Keystroke::Ignored);
    assert_eq!(query.as_str().len(), MAX_TEAM_QUERY_BYTES);
}

#[test]
fn backspace_undoes_one_key_press_and_not_one_byte() {
    let mut query = TeamQuery::new();
    for byte in "vé".as_bytes() {
        assert_eq!(query.push(*byte), Keystroke::Accepted);
    }

    assert_eq!(query.delete(), Keystroke::Accepted);
    assert_eq!(query.as_str(), "v");
    assert_eq!(query.delete(), Keystroke::Accepted);
    assert_eq!(query.delete(), Keystroke::Ignored);
    assert!(query.is_empty());
}

#[test]
fn half_a_character_matches_nothing_rather_than_being_handed_out() {
    let mut query = TeamQuery::new();
    assert_eq!(query.push(b'v'), Keystroke::Accepted);
    assert_eq!(query.push("é".as_bytes()[0]), Keystroke::Accepted);

    assert_eq!(query.as_str(), "v");

    assert_eq!(query.push("é".as_bytes()[1]), Keystroke::Accepted);
    assert_eq!(query.as_str(), "vé");
}

#[test]
fn leaving_the_team_picker_forgets_what_was_typed() {
    let mut query = TeamQuery::new();
    assert_eq!(query.push(b'v'), Keystroke::Accepted);

    query.clear();

    assert!(query.is_empty());
    assert_eq!(query.as_str(), "");
}
