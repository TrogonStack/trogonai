use std::num::NonZeroU32;

use super::*;

#[async_trait(?Send)]
impl crate::runtime_deps::FailedPromptRestorer for Rig {
    async fn restore_failed_prompt(&self, prompt: &str) {
        self.restored_prompts.lock().unwrap().push(prompt.to_owned());
    }
}

fn rig_with_capacity(window: Option<u32>, output: Option<u32>) -> Rig {
    let mut rig = Rig::new();
    rig.catalog.capabilities = Some(Capabilities::resolve(
        "rust/fixture1",
        Some(&trogonai_harness_gateway::GatewayMetadata {
            context_window: window.and_then(NonZeroU32::new),
            max_output_tokens: output.and_then(NonZeroU32::new),
            ..trogonai_harness_gateway::GatewayMetadata::default()
        }),
    ));
    rig
}

#[test]
fn protected_input_above_known_capacity_never_reaches_the_provider() {
    let rig = rig_with_capacity(Some(2_000), Some(400));
    let config = a_config();
    let mut job = a_named_job();
    job.prompt = "preserve the complete current request ".repeat(3_000) + "END";
    let original = job.clone();
    let provider = Answering::with(vec![answering(Some("must not be asked"), FinishReason::Stop)]);

    let result = rig.run(&config, &job, &Serving(provider.clone()));

    assert!(
        provider.requests().is_empty(),
        "input above the known usable ceiling was sent to the provider"
    );
    let error = result.expect_err("capacity exhaustion must be explicit");
    assert!(matches!(
        error,
        TurnExecutionError::Attempting(AttemptLoopError::ContextCapacityExceeded)
    ));
    assert_eq!(rig.ended(), [TurnPresentationOutcome::Failed]);
    assert!(job.prompt == original.prompt, "the request must remain intact");
    assert_eq!(job.history, original.history, "history must remain intact");
    assert!(rig.closing.finished.lock().unwrap().is_empty());
    assert!(
        rig.restored_prompts.lock().unwrap().as_slice() == [original.prompt],
        "the complete failed prompt must be recoverable by the caller"
    );
}

#[test]
fn input_that_remains_above_capacity_after_shedding_keeps_canonical_history() {
    let rig = rig_with_capacity(Some(20_000), Some(2_000));
    let config = a_config();
    let mut job = a_job_with_history();
    job.prompt = "keep the full current request ".repeat(6_000) + "END";
    let original = job.clone();
    let provider = Answering::with(vec![answering(Some("must not be asked"), FinishReason::Stop)]);

    let error = rig
        .run(&config, &job, &Serving(provider.clone()))
        .expect_err("one history shed cannot make the current prompt fit");

    assert!(provider.requests().is_empty());
    assert!(matches!(
        error,
        TurnExecutionError::Attempting(AttemptLoopError::ContextCapacityExceeded)
    ));
    assert_eq!(rig.ended(), [TurnPresentationOutcome::Failed]);
    assert_eq!(job.history, original.history);
    assert!(job.prompt == original.prompt);
    assert!(
        rig.traced().matches("step_begin").count() >= 3,
        "the initial projection and both attempts must be observed"
    );
    assert!(rig.restored_prompts.lock().unwrap().as_slice() == [original.prompt]);
}

fn measured_tokens(request: &ProviderRequest) -> usize {
    let body = trogonai_harness_gateway::request_body(request).expect("serializable request");
    crate::prompt_context::measure_provider_request(
        &body,
        crate::prompt_context::ProviderRequestMeasurementInput {
            messages: &request.messages,
            verified_image_count: 0,
        },
    )
    .expect("measurable request")
    .estimated_input_tokens
}

#[test]
fn requests_at_and_below_the_usable_ceiling_are_admitted_above_the_compaction_trigger() {
    let config = a_config();
    let mut job = a_named_job();
    job.prompt = "current work ".repeat(1_000);
    let provider = Answering::with(vec![answering(Some("measured"), FinishReason::Stop)]);
    let rig = rig_with_capacity(None, Some(400));
    rig.run(&config, &job, &Serving(provider.clone()))
        .expect("unknown capacity permits measurement");
    let tokens = measured_tokens(&provider.requests()[0]);

    let rig = rig_with_capacity(Some(u32::try_from(tokens + 399).unwrap()), Some(400));
    let provider = Answering::with(vec![answering(Some("must not be asked"), FinishReason::Stop)]);
    assert!(matches!(
        rig.run(&config, &job, &Serving(provider.clone())),
        Err(TurnExecutionError::Attempting(
            AttemptLoopError::ContextCapacityExceeded
        ))
    ));
    assert!(provider.requests().is_empty());
    assert_eq!(rig.ended(), [TurnPresentationOutcome::Failed]);

    for usable in [tokens, tokens + tokens / 10] {
        let rig = rig_with_capacity(Some(u32::try_from(usable + 400).unwrap()), Some(400));
        let provider = Answering::with(vec![answering(Some("fits"), FinishReason::Stop)]);

        rig.run(&config, &job, &Serving(provider.clone()))
            .expect("the actual capacity ceiling is not the compaction trigger");

        let requests = provider.requests();
        assert_eq!(requests.len(), 1);
        let measured = measured_tokens(&requests[0]);
        assert!(measured <= usable);
        assert!(measured > usable * 4 / 5);
        assert_eq!(rig.ended(), [TurnPresentationOutcome::Completed]);
        assert!(rig.restored_prompts.lock().unwrap().is_empty());
    }
}

#[test]
fn a_capacity_failure_after_tool_execution_keeps_the_partial_result() {
    let rig = rig_with_capacity(Some(8_000), Some(400));
    let config = a_config();
    let job = a_named_job();
    let partial = "partial result for the current task ".repeat(3_000);
    let provider = Answering::with(vec![
        ProviderCompletion {
            tool_calls: vec![crate::tool_batch::tests::call("q-call", "peek_file")],
            ..answering(Some(&partial), FinishReason::ToolCalls)
        },
        answering(Some("must not be asked"), FinishReason::Stop),
    ]);

    assert!(matches!(
        rig.run(&config, &job, &Serving(provider.clone())),
        Err(TurnExecutionError::Attempting(
            AttemptLoopError::ContextCapacityExceeded
        ))
    ));

    assert_eq!(provider.requests().len(), 1);
    assert_eq!(rig.ended(), [TurnPresentationOutcome::Failed]);
    let finished = rig.closing.finished.lock().unwrap();
    assert_eq!(finished.len(), 1);
    let HistoryTurn::Assistant(answer) = &finished[0].turn else {
        panic!("the failed turn must retain its execution");
    };
    assert_eq!(answer.user.text, job.prompt);
    assert_eq!(answer.execution.tool_steps.len(), 1);
    let completed = &answer.execution.tool_steps[0];
    assert!(completed.assistant.as_deref() == Some(partial.as_str()));
    assert_eq!(completed.tool_results.len(), 1);
    assert_eq!(completed.tool_results[0].call.as_str(), "q-call");
    assert_eq!(completed.tool_results[0].output, "read it");
    assert_eq!(
        completed.tool_results[0].status,
        trogonai_harness_types::PersistedToolStatus::Success
    );
    let restored =
        trogonai_harness_session::parse_durable_turn(&trogonai_harness_session::durable_turn_json(&finished[0].turn))
            .expect("partial execution must survive durable encoding");
    let HistoryTurn::Assistant(restored) = restored else {
        panic!("the retained turn must reopen as assistant execution");
    };
    assert_eq!(restored.execution.tool_steps.len(), 1);
    let restored = &restored.execution.tool_steps[0];
    assert!(restored.assistant.as_deref() == Some(partial.as_str()));
    assert_eq!(restored.tool_calls, completed.tool_calls);
    assert_eq!(restored.tool_results.len(), 1);
    assert_eq!(restored.tool_results[0].call, completed.tool_results[0].call);
    assert_eq!(restored.tool_results[0].output, "read it");
    assert_eq!(
        restored.tool_results[0].status,
        trogonai_harness_types::PersistedToolStatus::Success
    );
}

#[test]
fn unknown_capacity_does_not_invent_a_hard_input_ceiling() {
    let rig = rig_with_capacity(None, Some(400));
    let config = a_config();
    let mut job = a_named_job();
    job.prompt = "current request without a known model window ".repeat(6_000);
    let provider = Answering::with(vec![answering(Some("answered"), FinishReason::Stop)]);

    rig.run(&config, &job, &Serving(provider.clone()))
        .expect("unknown capacity must not invent a ceiling");

    assert_eq!(provider.requests().len(), 1);
    assert_eq!(rig.ended(), [TurnPresentationOutcome::Completed]);
}

#[test]
fn an_empty_length_retry_reserves_its_output_before_sending_near_capacity_input() {
    let config = a_config();
    let mut job = a_named_job();
    job.prompt = "current work ".repeat(1_000);
    let probe = Answering::with(vec![answering(Some("measured"), FinishReason::Stop)]);
    rig_with_capacity(None, None)
        .run(&config, &job, &Serving(probe.clone()))
        .unwrap();
    let tokens = measured_tokens(&probe.requests()[0]);
    let window = u32::try_from(tokens + tokens / 16).unwrap();
    let rig = rig_with_capacity(Some(window), None);
    let provider = Answering::with(vec![
        answering(None, FinishReason::Length),
        answering(
            Some("input must not occupy the retry's output allowance"),
            FinishReason::Stop,
        ),
    ]);
    let result = rig.run(&config, &job, &Serving(provider.clone()));
    assert_eq!(
        provider.requests().len(),
        1,
        "the retry's answer needs input budget reserved before sending"
    );
    assert!(matches!(
        result,
        Err(TurnExecutionError::Attempting(
            AttemptLoopError::ContextCapacityExceeded
        ))
    ));
    assert_eq!(rig.ended(), [TurnPresentationOutcome::Failed]);
}
