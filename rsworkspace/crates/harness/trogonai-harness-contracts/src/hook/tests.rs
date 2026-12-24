use super::*;

#[test]
fn every_hook_says_what_it_is_for_and_where_it_runs() {
    assert_eq!(HookKind::ALL.len(), 8);
    assert_eq!(
        HookKind::ALL.map(HookKind::lifecycle_event),
        [
            "PreToolUse",
            "Stop",
            "PostTurnEnd",
            "AttentionRequired",
            "TurnStart",
            "SessionStart",
            "SessionEnd",
            "PrepareRequest",
        ],
    );
    for kind in HookKind::ALL {
        assert!(!kind.agent_loop_point().is_empty(), "{kind} names no point");
        assert!(!kind.purpose().is_empty(), "{kind} names no purpose");
    }
}

#[test]
fn only_the_hooks_with_an_answer_can_change_it() {
    let mutating: Vec<HookKind> = HookKind::ALL.into_iter().filter(|kind| kind.can_mutate()).collect();
    assert_eq!(
        mutating,
        vec![HookKind::PreToolUse, HookKind::Stop, HookKind::PrepareRequest]
    );
}

#[test]
fn the_scope_kinds_stay_the_four_surfaces_hooks_shipped_with() {
    assert_eq!(ScopeKind::ALL.len(), 4);
}

#[test]
fn only_a_subagent_scope_can_name_a_subagent() {
    let delegated = Scope::subagent("/work").numbered(7);
    assert_eq!(delegated.kind(), ScopeKind::Subagent);
    assert_eq!(delegated.ordinal(), Some(7));

    for scope in [Scope::interactive("/work"), Scope::ask("/work"), Scope::acp("/work")] {
        assert_eq!(scope.ordinal(), None);
        assert_eq!(scope.workspace_root(), Path::new("/work"));
        assert_eq!(scope.session(), None);
    }
}

#[test]
fn a_subagent_scope_can_leave_the_ordinal_unset() {
    let delegated = Scope::subagent("/work");
    assert_eq!(delegated.kind(), ScopeKind::Subagent);
    assert_eq!(delegated.ordinal(), None);
}

#[test]
fn a_scope_remembers_the_session_it_was_tied_to() {
    let session = SessionId::new("s-1").expect("a session id");
    let scope = Scope::ask("/work").in_session(session.clone());
    assert_eq!(scope.session(), Some(&session));
}

#[test]
fn a_handler_name_is_letters_digits_and_three_punctuation_marks() {
    assert_eq!(
        HandlerName::new("trogonai.guard_tool-1").map(HandlerName::into_string),
        Ok("trogonai.guard_tool-1".to_owned()),
    );
    assert_eq!(HandlerName::new(""), Err(InvalidHandlerNameError::Empty));
    assert_eq!(
        HandlerName::new("guard tool"),
        Err(InvalidHandlerNameError::UnsupportedByte { byte: b' ' }),
    );
    assert_eq!(
        HandlerName::new("guard/tool"),
        Err(InvalidHandlerNameError::UnsupportedByte { byte: b'/' }),
    );
}

#[test]
fn a_handler_name_at_the_ceiling_is_still_registrable() {
    let longest = "a".repeat(MAX_HANDLER_NAME_BYTES);
    assert!(HandlerName::new(longest.clone()).is_ok());

    let one_too_many = format!("{longest}a");
    assert_eq!(
        HandlerName::new(one_too_many),
        Err(InvalidHandlerNameError::TooLong {
            bytes: MAX_HANDLER_NAME_BYTES + 1
        }),
    );
}

#[test]
fn a_failed_handler_is_named_in_the_dispatch_error() {
    let name = HandlerName::new("trogonai.guard").expect("a handler name");
    assert_eq!(
        MutationDispatchError::from_handler(
            name.clone(),
            HandlerError::Failed {
                message: "exit 1".to_owned(),
            },
        ),
        MutationDispatchError::HandlerFailed {
            name: name.clone(),
            message: "exit 1".to_owned(),
        },
    );
    assert_eq!(
        MutationDispatchError::from_handler(name.clone(), HandlerError::Cancelled),
        MutationDispatchError::Cancelled { name },
    );
}

#[test]
fn a_continuation_carries_the_shared_prefix() {
    assert_eq!(
        continuation_message("verify the answer"),
        "Continue the turn. trogonai hook context:\nverify the answer",
    );
}

#[test]
fn visible_stop_segments_join_with_one_newline() {
    assert_eq!(join_visible_segments(Some("first"), Some("second")), "first\nsecond",);
    for absent in [None, Some("")] {
        assert_eq!(join_visible_segments(absent, Some("second")), "second");
        assert_eq!(join_visible_segments(Some("first"), absent), "first");
    }
    assert_eq!(join_visible_segments(None, None), "");
}

struct BlockEverything {
    name: HandlerName,
}

impl Hook for BlockEverything {
    fn name(&self) -> &HandlerName {
        &self.name
    }
}

#[async_trait]
impl PreToolUseHandler for BlockEverything {
    async fn run(&self, input: PreToolUseInput) -> Result<PreToolUseAction, HandlerError> {
        Ok(PreToolUseAction::Block {
            reason: format!("{} is not allowed here", input.tool),
        })
    }
}

#[test]
fn a_handler_is_an_object_the_runtime_can_hold() {
    let handler: Box<dyn PreToolUseHandler> = Box::new(BlockEverything {
        name: HandlerName::new("trogonai.block").expect("a handler name"),
    });
    assert_eq!(handler.name().as_str(), "trogonai.block");

    let decision = futures_executor::block_on(handler.run(PreToolUseInput {
        invocation: Invocation::new(Scope::interactive("/work")).in_turn(trogonai_harness_types::TurnId::new(3)),
        step: StepId::new(1),
        call_id: ToolCallId::new("r-call").expect("a call id"),
        tool: ToolName::new("write_file").expect("a tool name"),
        arguments_json: r#"{"path":"a.txt"}"#.to_owned(),
    }))
    .expect("the handler answers");

    assert_eq!(
        decision,
        PreToolUseAction::Block {
            reason: "write_file is not allowed here".to_owned(),
        },
    );
}
