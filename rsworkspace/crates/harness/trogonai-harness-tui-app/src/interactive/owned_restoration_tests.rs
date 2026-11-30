#[test]
fn active_failed_turn_restores_its_draft_through_native_event_collection() {
    with_native_writable_tool_result_runtime(|runtime| {
        let live = runtime.live_turn_state();
        (live.restore_composer_if_empty.as_ref().unwrap())("retain the failed draft");
        native_worker::collect(runtime, &NoopNotifications).unwrap();
        assert_eq!(
            runtime.frame.lock().unwrap().composer,
            "retain the failed draft"
        );
        (live.restore_composer_if_empty.as_ref().unwrap())("do not replace the new draft");
        native_worker::collect(runtime, &NoopNotifications).unwrap();
        assert_eq!(
            runtime.frame.lock().unwrap().composer,
            "retain the failed draft"
        );
    });
}

fn prompt_on(model: &str, effort: ReasoningEffort, fast_mode: bool) -> QueuedPrompt {
    let mut prompt = QueuedPrompt::new(
        "a turn",
        PromptRoute {
            model: ModelId::new(model).expect("model id"),
            authorization: trogonai_harness_types::ProviderAuthorization::HostManaged,
            credential_source: None,
        },
        PermissionSnapshot {
            mode: PermissionMode::Ask,
        },
    );
    prompt.agent_settings.effort = effort;
    prompt.agent_settings.fast_mode = fast_mode;
    prompt
}

fn recorded_preferences(
    runtime: &NativeAppRuntimeComposition<'_>,
) -> trogonai_harness_session::DurableSessionPreferences {
    runtime
        .writable
        .lock()
        .unwrap()
        .as_ref()
        .expect("a writable session")
        .state()
        .preferences
        .clone()
}

#[test]
fn a_turn_records_the_model_effort_and_fast_mode_it_runs_under() {
    with_native_writable_tool_result_runtime(|runtime| {
        let owned = runtime.owned_turn_runtime();
        let effort: ReasoningEffort = "high".parse().expect("an effort");

        owned.record_turn_preferences(&prompt_on("chosen/model", effort.clone(), true));

        // What `/model` and `/effort` chose is what the session records, so
        // resuming it brings them back.
        let recorded = recorded_preferences(runtime);
        assert_eq!(recorded.model.as_str(), "chosen/model");
        assert_eq!(recorded.effort, effort);
        assert!(recorded.fast_mode);
    });
}

#[test]
fn a_turn_under_what_the_session_records_writes_nothing() {
    with_native_writable_tool_result_runtime(|runtime| {
        let owned = runtime.owned_turn_runtime();
        let before = recorded_preferences(runtime);
        let updated_at = runtime
            .writable
            .lock()
            .unwrap()
            .as_ref()
            .expect("a writable session")
            .state()
            .updated_at;

        owned.record_turn_preferences(&prompt_on(
            before.model.as_str(),
            before.effort.clone(),
            before.fast_mode,
        ));

        let writable = runtime.writable.lock().unwrap();
        let state = writable.as_ref().expect("a writable session").state();
        assert_eq!(state.preferences, before);
        // A frame would have moved the session's last-written time.
        assert_eq!(state.updated_at, updated_at);
    });
}
