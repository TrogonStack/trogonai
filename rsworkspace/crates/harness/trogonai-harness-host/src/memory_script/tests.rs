use super::*;

fn inputs() -> ScriptInputs {
    ScriptInputs::new(std::time::UNIX_EPOCH, 7)
}

#[test]
fn a_scripted_program_pauses_on_each_call_and_returns_the_answers_it_got() {
    let sandbox = ScriptedSandbox::new(vec![
        ScriptedAction::Call(ToolRequest::new("mcp__docs__search", r#"{"q":"a"}"#)),
        ScriptedAction::Call(ToolRequest::new("mcp__docs__get", r#"{"id":1}"#)),
        ScriptedAction::ReturnAnswers,
    ]);
    let step =
        futures_executor::block_on(sandbox.start("return 1", ScriptLimits::default(), inputs(), CancelToken::new()))
            .expect("started");
    let ScriptStep::Paused(first) = step else {
        panic!("expected the first call");
    };
    assert_eq!(
        first.request(),
        &ScriptRequest::CallTool(ToolRequest::new("mcp__docs__search", r#"{"q":"a"}"#))
    );
    let step = futures_executor::block_on(first.answer(ToolAnswer::Value("[1,2]".into())));
    let ScriptStep::Paused(second) = step else {
        panic!("expected the second call");
    };
    let step = futures_executor::block_on(second.answer(ToolAnswer::Refused("denied".into())));
    let ScriptStep::Finished { result: json, .. } = step else {
        panic!("expected a result");
    };
    assert_eq!(json, r#"[{"value":[1,2]},{"refused":"denied"}]"#);
}

#[test]
fn a_cancelled_run_stops_at_its_next_pause() {
    let cancel = CancelToken::new();
    let sandbox = ScriptedSandbox::new(vec![
        ScriptedAction::Call(ToolRequest::new("mcp__docs__search", "{}")),
        ScriptedAction::ReturnAnswers,
    ]);
    let step = futures_executor::block_on(sandbox.start("x", ScriptLimits::default(), inputs(), cancel.clone()))
        .expect("started");
    let ScriptStep::Paused(pending) = step else {
        panic!("expected a call");
    };
    cancel.cancel();
    let step = futures_executor::block_on(pending.answer(ToolAnswer::Value("1".into())));
    assert!(matches!(
        step,
        ScriptStep::Stopped {
            stop: ScriptStopError::Cancelled,
            ..
        }
    ));
}

#[test]
fn concurrent_calls_can_be_deferred_and_answered_out_of_order() {
    let sandbox = ScriptedSandbox::new(vec![
        ScriptedAction::Concurrently(vec![
            ToolRequest::new("mcp__docs__a", "{}"),
            ToolRequest::new("mcp__docs__b", "{}"),
        ]),
        ScriptedAction::ReturnAnswers,
    ]);
    let step = futures_executor::block_on(sandbox.start("x", ScriptLimits::default(), inputs(), CancelToken::new()))
        .expect("started");
    let ScriptStep::Paused(first) = step else {
        panic!("expected the first call");
    };
    assert!(first.can_defer());
    let (a, step) = futures_executor::block_on(first.defer()).expect("deferrable");
    let ScriptStep::Paused(second) = step else {
        panic!("expected the second call before any answer");
    };
    let (b, step) = futures_executor::block_on(second.defer()).expect("deferrable");
    let ScriptStep::Waiting(waiting) = step else {
        panic!("expected the run to wait on both");
    };
    let step = futures_executor::block_on(waiting.answer(b, ToolAnswer::Value("2".into())));
    let ScriptStep::Waiting(waiting) = step else {
        panic!("expected the run to wait on the first");
    };
    let step = futures_executor::block_on(waiting.answer(a, ToolAnswer::Value("1".into())));
    let ScriptStep::Finished { result: json, .. } = step else {
        panic!("expected a result");
    };
    assert_eq!(json, r#"[{"value":1},{"value":2}]"#);
}

#[test]
fn a_plain_call_cannot_be_deferred() {
    let sandbox = ScriptedSandbox::new(vec![ScriptedAction::Call(ToolRequest::new("mcp__docs__a", "{}"))]);
    let step = futures_executor::block_on(sandbox.start("x", ScriptLimits::default(), inputs(), CancelToken::new()))
        .expect("started");
    let ScriptStep::Paused(pending) = step else {
        panic!("expected a call");
    };
    assert!(!pending.can_defer());
    assert!(futures_executor::block_on(pending.defer()).is_err());
}

#[test]
fn a_zero_limit_is_refused_by_name() {
    let zero = ScriptLimits::new(std::time::Duration::ZERO, 1, 1);
    assert_eq!(
        zero.err().map(|e| e.to_string()),
        Some("the script deadline limit must not be zero".to_owned())
    );
}

#[test]
fn the_payload_bytes_are_pinned() {
    assert_eq!(inputs_json(inputs()), r#"{"startedAtMs":0,"seed":"7"}"#);
    assert_eq!(
        answers_json(&[
            ToolAnswer::Value("not json".into()),
            ToolAnswer::Value(r#"{"b":1,"a":2}"#.into()),
            ToolAnswer::Refused("denied".into()),
        ]),
        r#"[{"value":"not json"},{"value":{"b":1,"a":2}},{"refused":"denied"}]"#
    );
}

#[test]
fn a_race_goes_on_with_the_first_answer_and_a_timed_run_ends_unless_its_wait_is_excused() {
    let clock = crate::memory::FixedClock::new();
    let call = |name: &str| ToolRequest::new(name, "{}");
    let run = |excused: bool| {
        let sandbox = ScriptedSandbox::new(vec![
            ScriptedAction::Race(vec![call("slow"), call("quick")]),
            ScriptedAction::ReturnAnswers,
        ])
        .timed_by(Arc::new(clock.clone()));
        futures_executor::block_on(async {
            let mut step = sandbox
                .start("x", ScriptLimits::default(), inputs(), CancelToken::new())
                .await
                .expect("started");
            let mut open = Vec::new();
            while let ScriptStep::Paused(pending) = step {
                let (deferred, next) = pending.defer().await.expect("a deferrable call");
                open.push(deferred);
                step = next;
            }
            let ScriptStep::Waiting(waiting) = step else {
                panic!("expected a wait, got {step:?}");
            };
            let waited = ScriptLimits::default().deadline();
            clock.advance(waited);
            let waiting = if excused { waiting.not_counting(waited) } else { waiting };
            let quick = open.pop().expect("the second call");
            waiting.answer(quick, ToolAnswer::Value("2".into())).await
        })
    };
    assert!(matches!(run(true), ScriptStep::Finished { result, .. } if result == r#"[{"value":2}]"#));
    assert!(matches!(
        run(false),
        ScriptStep::Stopped {
            stop: ScriptStopError::DeadlineExceeded,
            ..
        }
    ));
}
