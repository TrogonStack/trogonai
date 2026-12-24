use super::*;
use crate::contract::ConfigScope;

fn reduce(state: State, event: Event) -> Transition {
    let mut next = state;
    let effect = apply(&mut next, event);
    Transition { state: next, effect }
}

#[derive(Debug, PartialEq, Eq)]
struct Transition {
    state: State,
    effect: Option<Effect>,
}

fn fixture_server() -> ServerSnapshot {
    ServerSnapshot {
        configured_name: "fixture".to_owned(),
        source: ConfigSource::Profile,
        scope: ConfigScope::Profile,
        transport: McpTransport::Http,
        connection: ConnectionState::Disconnected,
        authentication: AuthenticationState::None,
        ..ServerSnapshot::default()
    }
}

#[test]
fn mcp_sign_in_action_is_available_for_disconnected_remote_servers() {
    let cases = [
        (ConnectionState::Disconnected, AuthenticationState::None, true),
        (ConnectionState::Disconnected, AuthenticationState::Configured, true),
        (ConnectionState::Disconnected, AuthenticationState::Required, true),
        (ConnectionState::Disconnected, AuthenticationState::Authenticated, false),
        (ConnectionState::Ready, AuthenticationState::None, false),
        (ConnectionState::Failed, AuthenticationState::None, false),
        (ConnectionState::Failed, AuthenticationState::Required, true),
        (ConnectionState::Connecting, AuthenticationState::Required, false),
        (ConnectionState::Disabled, AuthenticationState::None, false),
    ];

    for (connection, authentication, expected) in cases {
        let mut server = fixture_server();
        server.connection = connection;
        server.authentication = authentication;
        assert_eq!(
            server_action_available(Action::Authenticate, &server),
            expected,
            "connection={connection:?} authentication={authentication:?}"
        );
    }

    let mut stdio_server = fixture_server();
    stdio_server.transport = McpTransport::Stdio;
    stdio_server.connection = ConnectionState::Disconnected;
    stdio_server.authentication = AuthenticationState::Required;
    assert!(!server_action_available(Action::Authenticate, &stdio_server));
}

#[test]
fn server_selection_stays_coherent_through_details_navigation() {
    let mut state = State::default();
    assert!(apply(&mut state, Event::Open(3)).is_none());
    assert!(apply(&mut state, Event::ShowDetails).is_none());
    assert!(
        apply(
            &mut state,
            Event::Move(Move {
                delta: 1,
                item_count: 3,
                visible_count: 3,
            }),
        )
        .is_none()
    );
    assert_eq!(state.selected_server_index, 1);
    assert!(apply(&mut state, Event::Back).is_none());
    assert_eq!(state.selected_server_index, state.selected_index);
    assert!(apply(&mut state, Event::ShowDetails).is_none());
    assert_eq!(state.selected_server_index, 1);
}

#[test]
fn mcp_menu_opens_without_describing_an_effect() {
    let transition = reduce(State::default(), Event::Open(3));
    assert!(transition.state.active);
    assert_eq!(transition.state.section, Section::Servers);
    assert_eq!(transition.state.load_state, LoadState::Ready);
    assert!(transition.effect.is_none());
}

#[test]
fn mcp_menu_navigation_wraps_and_keeps_the_selection_visible() {
    let mut state = reduce(State::default(), Event::Open(5)).state;
    state = reduce(
        state,
        Event::Move(Move {
            delta: -1,
            item_count: 5,
            visible_count: 2,
        }),
    )
    .state;
    assert_eq!(state.selected_index, 4);
    assert_eq!(state.window_start, 3);
    state = reduce(
        state,
        Event::Move(Move {
            delta: 1,
            item_count: 5,
            visible_count: 2,
        }),
    )
    .state;
    assert_eq!(state.selected_index, 0);
    assert_eq!(state.window_start, 0);
}

#[test]
fn mcp_menu_section_change_describes_one_generated_load_effect() {
    let opened = reduce(State::default(), Event::Open(1)).state;
    let transition = reduce(opened, Event::CycleSection(1));
    assert_eq!(transition.state.section, Section::Tools);
    assert_eq!(transition.state.load_state, LoadState::Loading);
    assert_eq!(transition.state.pending_generation, Some(1));
    match transition.effect {
        Some(Effect::LoadCatalog(request)) => {
            assert_eq!(request.generation, 1);
            assert_eq!(request.section, Section::Tools);
        }
        _ => panic!("expected load_catalog effect"),
    }
}

#[test]
fn mcp_menu_ignores_stale_effect_completion() {
    let opened = reduce(State::default(), Event::Open(1)).state;
    let loading = reduce(opened, Event::CycleSection(1)).state;
    let stale = reduce(
        loading.clone(),
        Event::CatalogLoaded {
            generation: 99,
            item_count: 3,
        },
    );
    assert_eq!(stale.state, loading);
    assert!(stale.effect.is_none());
    let completed = reduce(
        loading,
        Event::CatalogLoaded {
            generation: 1,
            item_count: 3,
        },
    );
    assert_eq!(completed.state.load_state, LoadState::Ready);
    assert_eq!(completed.state.screen, Screen::Browse);
    assert!(completed.state.pending_generation.is_none());
}

#[test]
fn mcp_menu_close_cancels_only_its_pending_generation() {
    let opened = reduce(State::default(), Event::Open(1)).state;
    let loading = reduce(opened, Event::CycleSection(1)).state;
    let transition = reduce(loading, Event::Close);
    assert!(!transition.state.active);
    match transition.effect {
        Some(Effect::Cancel(generation)) => assert_eq!(generation, 1),
        _ => panic!("expected cancel effect"),
    }
}

#[test]
fn mcp_menu_insert_is_available_only_from_an_explicit_preview() {
    let opened = reduce(State::default(), Event::Open(1)).state;
    assert!(
        reduce(opened.clone(), Event::RequestAction(Action::InsertPreview))
            .effect
            .is_none()
    );
    let mut preview = opened;
    preview.screen = Screen::Preview;
    let transition = reduce(preview, Event::RequestAction(Action::InsertPreview));
    match transition.effect {
        Some(Effect::Action(request)) => {
            assert_eq!(request.action, Action::InsertPreview);
        }
        _ => panic!("expected action effect"),
    }
}

#[test]
fn mcp_menu_preview_opens_only_after_the_matching_preview_result() {
    let mut state = reduce(State::default(), Event::Open(1)).state;
    state.section = Section::Resources;
    let loading = reduce(state, Event::BeginPreview);
    match loading.effect {
        Some(Effect::LoadPreview(request)) => assert_eq!(request.generation, 1),
        _ => panic!("expected load_preview effect"),
    }
    let completed = reduce(loading.state, Event::PreviewLoaded(1));
    assert_eq!(completed.state.screen, Screen::Preview);
}

#[test]
fn mcp_menu_destructive_actions_require_a_matching_confirmation() {
    let opened = reduce(State::default(), Event::Open(1)).state;
    assert!(
        reduce(opened.clone(), Event::RequestAction(Action::Remove))
            .effect
            .is_none()
    );
    let confirming = reduce(opened, Event::ShowConfirmation(Action::Remove)).state;
    let requested = reduce(confirming, Event::RequestAction(Action::Remove));
    match requested.effect {
        Some(Effect::Action(request)) => assert_eq!(request.action, Action::Remove),
        _ => panic!("expected action effect"),
    }
}

#[test]
fn mcp_add_form_transport_and_field_movement_are_pure_and_bounded() {
    let mut state = reduce(State::default(), Event::Open(0)).state;
    state = reduce(state, Event::ShowAdd).state;
    assert_eq!(state.screen, Screen::Add);
    assert_eq!(state.add_transport, AddTransport::Local);
    state = reduce(state, Event::CycleAddTransport).state;
    assert_eq!(state.add_transport, AddTransport::Http);
    state = reduce(
        state,
        Event::MoveAddField {
            delta: -1,
            field_count: 2,
        },
    )
    .state;
    assert_eq!(state.add_field_index, 1);
}

#[test]
fn mcp_menu_records_matching_cancellation_as_a_value() {
    let mut state = reduce(State::default(), Event::Open(1)).state;
    state = reduce(state, Event::CycleSection(1)).state;
    let cancelled = reduce(state, Event::EffectCancelled(1)).state;
    assert_eq!(cancelled.load_state, LoadState::Cancelled);
    assert!(cancelled.pending_generation.is_none());
}

#[test]
fn mcp_menu_preserves_the_selected_server_across_catalog_sections() {
    let mut state = reduce(State::default(), Event::Open(3)).state;
    state = reduce(
        state,
        Event::Move(Move {
            delta: 1,
            item_count: 3,
            visible_count: 3,
        }),
    )
    .state;
    assert_eq!(state.selected_server_index, 1);
    state = reduce(state, Event::CycleSection(1)).state;
    state = reduce(state, Event::CycleSection(-1)).state;
    assert_eq!(state.section, Section::Servers);
    assert_eq!(state.selected_index, 1);
}

#[test]
fn mcp_menu_filtering_is_bounded_and_resets_navigation() {
    let mut state = reduce(State::default(), Event::Open(1)).state;
    state = reduce(state, Event::CycleSection(1)).state;
    state = reduce(state, Event::BeginFilter).state;
    assert!(state.filter_active);
    for byte in b"query" {
        state = reduce(state, Event::AppendFilterByte(*byte)).state;
    }
    assert_eq!(state.query_text(), "query");
    state.selected_index = 4;
    state.window_start = 3;
    state = reduce(state, Event::DeleteFilterByte).state;
    assert_eq!(state.query_text(), "quer");
    assert_eq!(state.selected_index, 0);
    state = reduce(state, Event::ClearFilter).state;
    assert!(!state.filter_active);
    assert_eq!(state.query_len, 0);
}

#[test]
fn mcp_argument_form_completion_keeps_form_state_and_can_be_cancelled() {
    let mut state = reduce(State::default(), Event::Open(1)).state;
    state = reduce(state, Event::CycleSection(1)).state;
    state = reduce(
        state,
        Event::CatalogLoaded {
            generation: 1,
            item_count: 1,
        },
    )
    .state;
    state = reduce(state, Event::ShowArguments(2)).state;
    assert_eq!(state.screen, Screen::Arguments);
    state = reduce(
        state,
        Event::MoveArgument {
            delta: 1,
            field_count: 2,
        },
    )
    .state;
    assert_eq!(state.argument_index, 1);
    let loading = reduce(state, Event::RequestCompletion);
    match loading.effect {
        Some(Effect::CompleteArgument(request)) => assert_eq!(request.generation, 2),
        _ => panic!("expected complete_argument effect"),
    }
    let completed = reduce(loading.state, Event::CompletionLoaded(2)).state;
    assert_eq!(completed.screen, Screen::Arguments);
    assert_eq!(completed.load_state, LoadState::Ready);
    let loading_again = reduce(completed, Event::RequestCompletion);
    let backed = reduce(loading_again.state, Event::Back);
    assert_eq!(backed.state.screen, Screen::Browse);
    match backed.effect {
        Some(Effect::Cancel(generation)) => assert_eq!(generation, 3),
        _ => panic!("expected cancel effect"),
    }
}

#[test]
fn mcp_preview_scrolling_stays_within_its_visual_rows() {
    let mut state = reduce(State::default(), Event::Open(1)).state;
    state.screen = Screen::Preview;
    state = reduce(state, Event::ScrollPreview { delta: 1, row_count: 3 }).state;
    assert_eq!(state.window_start, 1);
    state = reduce(state, Event::ScrollPreview { delta: 1, row_count: 3 }).state;
    state = reduce(state, Event::ScrollPreview { delta: 1, row_count: 3 }).state;
    assert_eq!(state.window_start, 2);
    state = reduce(
        state,
        Event::ScrollPreview {
            delta: -1,
            row_count: 3,
        },
    )
    .state;
    assert_eq!(state.window_start, 1);
}

#[test]
fn text_matches_query_follows_the_menu_filter_rules() {
    assert!(text_matches_query("Fixture", ""));
    assert!(text_matches_query("Fixture", "fix"));
    assert!(!text_matches_query("Fixture", "missing"));
}

fn named(name: &str, connection: ConnectionState, authentication: AuthenticationState) -> ServerSnapshot {
    ServerSnapshot {
        configured_name: name.to_owned(),
        connection,
        authentication,
        ..fixture_server()
    }
}

fn mixed_servers() -> Vec<ServerSnapshot> {
    let mut pending = named("proj", ConnectionState::Disconnected, AuthenticationState::None);
    pending.source = ConfigSource::Workspace;
    pending.workspace_admission = Some(WorkspaceAdmission::Pending);
    vec![
        named("linear", ConnectionState::Failed, AuthenticationState::Required),
        named("context7", ConnectionState::Ready, AuthenticationState::None),
        pending,
        named("old", ConnectionState::Disabled, AuthenticationState::None),
        named("Docs", ConnectionState::Ready, AuthenticationState::None),
    ]
}

#[test]
fn the_server_list_puts_working_servers_first_and_each_group_by_name() {
    let servers = mixed_servers();
    let order = ServerOrder::of(&servers);
    let names: Vec<&str> = order
        .snapshot_indices()
        .iter()
        .map(|index| servers[*index].configured_name.as_str())
        .collect();
    assert_eq!(names, ["context7", "Docs", "old", "linear", "proj"]);
    assert_eq!(order.attention_start(), Some(3));
    assert_eq!(order.len(), 5);
}

#[test]
fn a_server_the_user_switched_off_or_rejected_does_not_need_attention() {
    let mut rejected = named("no", ConnectionState::Failed, AuthenticationState::Required);
    rejected.workspace_admission = Some(WorkspaceAdmission::Rejected);
    assert!(!server_needs_attention(&rejected));
    assert!(!server_needs_attention(&named(
        "off",
        ConnectionState::Disabled,
        AuthenticationState::Required
    )));
    assert!(!server_needs_attention(&named(
        "starting",
        ConnectionState::Connecting,
        AuthenticationState::None
    )));
}

#[test]
fn a_list_without_failing_servers_has_no_attention_group() {
    let servers = [
        named("b", ConnectionState::Ready, AuthenticationState::None),
        named("a", ConnectionState::Ready, AuthenticationState::None),
    ];
    let order = ServerOrder::of(&servers);
    assert_eq!(order.attention_start(), None);
    assert_eq!(order.snapshot_indices(), [1, 0]);
    assert!(ServerOrder::of(&[]).is_empty());
}

#[test]
fn a_selected_position_maps_back_to_the_server_it_shows() {
    let servers = mixed_servers();
    let order = ServerOrder::of(&servers);
    let mut state = State::default();
    let _ = apply(&mut state, Event::Open(order.len()));
    let step = |delta| {
        Event::Move(Move {
            delta,
            item_count: order.len(),
            visible_count: 10,
        })
    };
    for _ in 0..3 {
        let _ = apply(&mut state, step(1));
    }
    let selected = order.snapshot_index(state.selected_index).unwrap();
    assert_eq!(servers[selected].configured_name, "linear");
    let _ = apply(&mut state, step(-1));
    let selected = order.snapshot_index(state.selected_index).unwrap();
    assert_eq!(servers[selected].configured_name, "old");
    assert_eq!(order.snapshot_index(order.len()), None);
}

fn opened_details() -> State {
    let opened = reduce(State::default(), Event::Open(1)).state;
    reduce(opened, Event::ShowDetails).state
}

#[test]
fn a_question_on_its_row_chooses_with_left_and_right_and_starts_on_yes() {
    let asked = reduce(opened_details(), Event::ShowConfirmation(Action::Remove)).state;
    assert_eq!(asked.confirmation_answer, ConfirmationAnswer::Yes);
    let no = reduce(asked, Event::AnswerConfirmation(ConfirmationAnswer::No)).state;
    assert_eq!(no.confirmation_answer, ConfirmationAnswer::No);
    let yes = reduce(no, Event::AnswerConfirmation(ConfirmationAnswer::Yes)).state;
    assert_eq!(yes.confirmation_answer, ConfirmationAnswer::Yes);
}

#[test]
fn enter_on_no_goes_back_to_the_server_like_esc_and_runs_nothing() {
    let asked = reduce(opened_details(), Event::ShowConfirmation(Action::Remove)).state;
    let no = reduce(asked, Event::AnswerConfirmation(ConfirmationAnswer::No)).state;
    let accepted = reduce(no, Event::AcceptConfirmation);
    assert_eq!(accepted.effect, None);
    assert_eq!(accepted.state.screen, Screen::Details);
    assert_eq!(accepted.state.confirmation_action, None);
    let again = reduce(accepted.state, Event::ShowConfirmation(Action::TrustReject)).state;
    assert_eq!(again.confirmation_answer, ConfirmationAnswer::Yes);
}

#[test]
fn enter_on_yes_requests_the_action_and_esc_returns_to_the_server() {
    let asked = reduce(opened_details(), Event::ShowConfirmation(Action::Remove)).state;
    match reduce(asked.clone(), Event::AcceptConfirmation).effect {
        Some(Effect::Action(request)) => assert_eq!(request.action, Action::Remove),
        other => panic!("expected the action, got {other:?}"),
    }
    assert_eq!(reduce(asked, Event::Back).state.screen, Screen::Details);
}

#[test]
fn an_approval_keeps_its_screen_and_ignores_the_arrows() {
    let asked = reduce(opened_details(), Event::ShowConfirmation(Action::TrustApproveAll)).state;
    let arrowed = reduce(asked.clone(), Event::AnswerConfirmation(ConfirmationAnswer::No)).state;
    assert_eq!(arrowed.confirmation_answer, ConfirmationAnswer::Yes);
    match reduce(arrowed, Event::AcceptConfirmation).effect {
        Some(Effect::Action(request)) => {
            assert_eq!(request.action, Action::TrustApproveAll);
        }
        other => panic!("expected the action, got {other:?}"),
    }
    assert_eq!(reduce(asked, Event::Back).state.screen, Screen::Browse);
}

#[test]
fn browser_authentication_requires_explicit_confirmation_and_escape_keeps_details() {
    let details = opened_details();
    assert!(
        reduce(details.clone(), Event::RequestAction(Action::Authenticate))
            .effect
            .is_none()
    );
    let asked = reduce(details, Event::ShowConfirmation(Action::Authenticate)).state;
    let cancelled = reduce(asked.clone(), Event::Back);
    assert_eq!(cancelled.state.screen, Screen::Details);
    assert!(cancelled.effect.is_none());
    assert!(
        matches!(reduce(asked, Event::AcceptConfirmation).effect, Some(Effect::Action(request)) if request.action == Action::Authenticate)
    );
}
