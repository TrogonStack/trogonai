use trogonai_harness_agent::runtime_config::{HistoryStrategy, StepPacing};
use trogonai_harness_config::prompt::{PromptPolicy, PromptScope};
use trogonai_harness_contracts::provider::ToolChoice;
use trogonai_harness_host::memory::OfflineTransport;

use super::*;
use crate::fixture::{Collected, active_session, launch_config_over, server_host, server_state_writing};
use crate::server::ServerState;

fn handles() -> PromptHandles<trogonai_harness_host::memory::OfflineTransport> {
    let mut state = server_state_writing(Collected::default());
    state.active_session = Some(active_session());
    state.prompt_handles().expect("a session to run in")
}

fn sections() -> AgentConfigSections {
    AgentConfigSections {
        host_instructions: String::new(),
        client_system_prompt: None,
        skills_prompt_section: "skills".to_owned(),
        skills_omitted: true,
        explicit_skills_prompt_section: "named skill".to_owned(),
        custom_tool_guidance: "be careful".to_owned(),
    }
}

#[test]
fn a_turn_with_no_external_prompt_speaks_for_the_person_at_the_terminal() {
    let handles = handles();

    let config = build_agent_config(&handles, sections(), None);

    assert_eq!(ReviewOrigin::Root, config.authority.origin);
    assert!(!config.authority.current_prompt_is_root_authority);
    assert!(config.authority.messages.is_empty());
    assert!(!config.authority.evidence_complete);
}

#[test]
fn a_persistent_childs_turn_is_weighed_against_its_managers_words() {
    let handles = handles();
    let external = ExternalPrompt {
        origin: ExternalPromptOrigin::PersistentChild,
        root_user_messages: vec!["tidy the repo".to_owned()],
        evidence_complete: true,
    };

    let config = build_agent_config(&handles, sections(), Some(&external));

    assert_eq!(ReviewOrigin::Subagent, config.authority.origin);
    assert!(config.authority.current_prompt_is_root_authority);
    assert_eq!(vec!["tidy the repo".to_owned()], config.authority.messages);
    assert!(config.authority.evidence_complete);
}

#[test]
fn a_clients_system_prompt_lands_after_the_hosts_own_instructions() {
    let handles = handles();
    let mut sections = sections();
    sections.host_instructions = "host says hello".to_owned();
    let client_prompt = ClientSystemPrompt::parse(Some(&serde_json::json!({
        "systemPrompt": [{"type": "text", "text": "client text"}],
    })))
    .expect("valid params")
    .expect("a client prompt");
    sections.client_system_prompt = Some(client_prompt);

    let config = build_agent_config(&handles, sections, None);

    assert!(
        config
            .preamble
            .system_prompt
            .ends_with("host says hello\n\n<client_instructions>\nclient text\n</client_instructions>")
    );
}

#[test]
fn the_preamble_carries_every_section_it_was_handed() {
    let handles = handles();

    let config = build_agent_config(&handles, sections(), None);

    assert_eq!("skills", config.preamble.skills_section);
    assert!(config.preamble.skills_omitted);
    assert_eq!("named skill", config.preamble.explicit_skills_section);
    assert_eq!("be careful", config.preamble.custom_tool_guidance);
}

#[test]
fn the_turns_settings_come_from_the_sessions_own_settings() {
    let handles = handles();
    handles.session.settings_mut().first_call_tool_choice = ToolChoice::Required;

    let config = build_agent_config(&handles, sections(), None);

    assert_eq!(ToolChoice::Required, config.settings.first_call_tool_choice);
}

#[test]
fn the_sessions_gateway_routing_steers_its_turns() {
    let handles = handles();
    let routing = trogonai_harness_types::ProviderRouting::new(
        trogonai_harness_types::ProviderOrder::from_slugs(["anthropic", "bedrock"]).expect("a valid order"),
        true,
    );
    handles.session.settings_mut().provider_routing = routing.clone();

    let config = build_agent_config(&handles, sections(), None);

    assert_eq!(routing, config.settings.routing);
}

#[test]
fn the_cancel_token_reads_the_sessions_own_flag() {
    let handles = handles();

    let config = build_agent_config(&handles, sections(), None);
    handles
        .session
        .cancel_flag
        .store(true, std::sync::atomic::Ordering::Release);

    assert!(
        config.cancel.is_cancelled(),
        "the runtime has to hear the same cancellation the session does"
    );
}

fn read_two_earlier_sessions(handles: &PromptHandles<trogonai_harness_host::memory::OfflineTransport>) {
    let transcript = |id: &str| trogonai_harness_session::project_transcripts::ProjectTranscript {
        id: trogonai_harness_types::SessionId::new(id).expect("a session name"),
        created_at: trogonai_harness_types::UnixMillis::new(1),
        updated_at: trogonai_harness_types::UnixMillis::new(1),
        turns: Vec::new(),
    };
    *handles.session.earlier_sessions.borrow_mut() = Some(crate::prompt::session_history::EarlierSessions::new(
        vec![transcript("a"), transcript("b")],
        true,
    ));
}

#[test]
fn a_session_that_searches_earlier_ones_shows_each_turn_what_was_asked_in_them() {
    let handles = handles();
    read_two_earlier_sessions(&handles);
    handles.connection.borrow_mut().session_history = true;

    let note = build_agent_config(&handles, sections(), None)
        .session_history_note
        .expect("a note");
    assert!(note.starts_with("You don't remember this project's 2 earlier sessions"));
    assert!(note.contains("\n\n2 earlier sessions in this project"), "{note}");
}

#[test]
fn no_turn_is_sent_to_earlier_sessions_the_setting_or_the_clients_tools_leave_out() {
    let handles = handles();
    read_two_earlier_sessions(&handles);

    assert_eq!(
        None,
        build_agent_config(&handles, sections(), None).session_history_note
    );

    handles.connection.borrow_mut().session_history = true;
    handles.connection.borrow_mut().host_tools_manifest = Some(serde_json::json!({"tools": []}));
    assert_eq!(
        None,
        build_agent_config(&handles, sections(), None).session_history_note
    );
}

#[test]
fn a_session_that_reviews_its_notes_hands_each_turn_the_earlier_sessions() {
    let mut handles = handles();
    handles.workspace_root =
        Some(trogonai_harness_workspace::root::WorkspaceRoot::new(std::env::temp_dir()).expect("a workspace"));
    read_two_earlier_sessions(&handles);
    handles.connection.borrow_mut().project_notes = true;
    handles.connection.borrow_mut().notes_review = true;

    let config = build_agent_config(&handles, sections(), None);

    assert!(config.project_notes.is_some());
    assert_eq!(Some(2), config.notes_review.map(|earlier| earlier.len()));
}

#[test]
fn notes_are_not_reviewed_when_the_setting_or_the_notes_are_off() {
    let handles = handles();
    read_two_earlier_sessions(&handles);
    handles.connection.borrow_mut().notes_review = true;

    assert_eq!(None, build_agent_config(&handles, sections(), None).notes_review);

    handles.connection.borrow_mut().notes_review = false;
    handles.connection.borrow_mut().project_notes = true;
    assert_eq!(None, build_agent_config(&handles, sections(), None).notes_review);
}

#[test]
fn the_preamble_names_the_definition_its_prompt_came_from() {
    let handles = handles();

    let config = build_agent_config(&handles, sections(), None);

    assert_eq!(
        config.preamble.definition,
        Some(handles.cfg.prompt_policy.shared().digest())
    );
}

#[test]
fn a_turn_runs_under_its_models_own_prompt_parts() {
    let mut cfg = crate::fixture::launch_config();
    // The fixture session runs on gpt-4.
    let model = trogonai_harness_types::ModelId::new("gpt-4").expect("valid model id");
    cfg.prompt_policy = PromptPolicy::new("shared prompt").with_variant(
        PromptScope::Model(model),
        PromptPolicy::new("this model's prompt").with_turn_guidance("this model's guidance"),
    );
    let mut state = crate::server::ServerState::new(cfg, Box::new(Collected::default()), crate::fixture::server_host());
    state.active_session = Some(active_session());
    let handles = state.prompt_handles().expect("a session to run in");

    let config = build_agent_config(&handles, sections(), None);

    assert_eq!("this model's prompt", config.preamble.system_prompt);
    assert_eq!("this model's guidance", config.preamble.turn_guidance);
    assert_ne!(
        config.preamble.definition,
        Some(handles.cfg.prompt_policy.shared().digest())
    );
}

#[test]
fn a_turn_paces_its_steps_and_keeps_its_history_as_it_was_launched() {
    let defaults = build_agent_config(&handles(), sections(), None);
    assert_eq!(StepPacing::Announced, defaults.steps.pacing);
    assert_eq!(HistoryStrategy::Shed, defaults.history);

    let launch = launch_config_over(OfflineTransport)
        .with_step_pacing(StepPacing::Silent)
        .with_history_strategy(HistoryStrategy::ReserveTokens(16_384));
    let mut state = ServerState::new(launch, Box::new(Collected::default()), server_host());
    state.active_session = Some(active_session());
    let handles = state.prompt_handles().expect("a session to run in");

    let config = build_agent_config(&handles, sections(), None);

    assert_eq!(StepPacing::Silent, config.steps.pacing);
    assert_eq!(HistoryStrategy::ReserveTokens(16_384), config.history);
}

#[test]
fn a_prompt_policy_given_to_the_session_replaces_the_launch_policy() {
    let handles = handles();
    *handles.session.prompt_policy.borrow_mut() =
        Some(PromptPolicy::new("the embedding host's prompt").with_turn_guidance("its own guidance"));

    let config = build_agent_config(&handles, sections(), None);

    assert_eq!("the embedding host's prompt", config.preamble.system_prompt);
    assert_eq!("its own guidance", config.preamble.turn_guidance);
    assert_ne!(
        config.preamble.definition,
        Some(handles.cfg.prompt_policy.shared().digest())
    );
}

#[test]
fn responses_cache_is_opt_in_and_tracks_the_session_across_reopen() {
    let compact = Some(ResponsesCacheFormat::Compact);
    let hyphenated = Some(ResponsesCacheFormat::Hyphenated);
    assert!(cache_partition(None, "first").is_none());
    let key = cache_partition(compact, "first").unwrap();
    assert_eq!(key.as_str().len(), 32);
    assert_eq!(Some(&key), cache_partition(compact, "first").as_ref());
    assert_ne!(Some(&key), cache_partition(compact, "other").as_ref());
    let other = cache_partition(hyphenated, "first").unwrap();
    assert_eq!(other.as_str().len(), 36);
    assert_eq!(other.as_str().replace('-', ""), key.as_str());
    assert!(
        build_agent_config(&handles(), sections(), None)
            .prompt_cache_key
            .is_none()
    );
}
