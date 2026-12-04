use trogonai_harness_types::{Message, ModelId, ToolCallId, ToolName};

use super::*;
use crate::target::{CallTarget, CallTargets, TargetRole};

#[test]
fn a_rationale_is_bounded_at_both_ends() {
    assert_eq!(Rationale::parse(""), Err(RationaleError::Empty));
    assert_eq!(
        Rationale::parse(&"x".repeat(MAX_RATIONALE_BYTES + 1)),
        Err(RationaleError::TooLong)
    );
    assert_eq!(
        Rationale::parse(&"x".repeat(MAX_RATIONALE_BYTES))
            .expect("the bound itself is accepted")
            .as_str()
            .len(),
        MAX_RATIONALE_BYTES
    );
}

#[test]
fn risk_orders_from_least_to_most() {
    assert!(Risk::Low < Risk::Medium);
    assert!(Risk::Medium < Risk::High);
    assert!(Risk::High < Risk::Critical);
}

#[test]
fn a_decision_is_only_ever_one_of_two_things() {
    assert_ne!(Decision::Clear, Decision::Caution);
}

fn call_id() -> ToolCallId {
    ToolCallId::new("r-call").expect("a non-empty id")
}

fn model() -> ModelId {
    ModelId::new("openai/gpt-5").expect("a non-empty model")
}

fn targets() -> CallTargets {
    CallTargets::one(TargetRole::Target, CallTarget::new("notes.txt"))
}

#[test]
fn a_file_mutation_reports_the_counts_of_the_review_it_carries() {
    let review = FileReview::new(b"one\n", b"one\ntwo\n").expect("the files can be counted");
    let tool = ToolName::new("write_file").expect("a non-empty tool name");
    let action = FileMutationAction {
        tool_name: &tool,
        display_path: "notes.txt",
        preimage: Preimage::Present,
        review: &review,
    };

    assert_eq!(action.review.additions(), 1);
    assert_eq!(action.review.deletions(), 0);
}

fn root_request_source() -> RootRequestSource<'static> {
    RootRequestSource {
        origin: ReviewOrigin::Subagent,
        current_prompt_is_root_authority: false,
        root_context: None,
        root_user_messages: &[],
    }
}

#[test]
fn a_root_turn_is_the_person_speaking_and_needs_nothing_else() {
    let source = RootRequestSource {
        origin: ReviewOrigin::Root,
        ..root_request_source()
    };

    assert_eq!(source.current_request("Run the tests."), "Run the tests.");
}

#[test]
fn a_child_is_weighed_against_what_the_person_asked_not_its_own_prompt() {
    let context = RootUserContext::from_history("Run the tests.", &[]).expect("a context with a current request");
    let source = RootRequestSource {
        root_context: Some(&context),
        ..root_request_source()
    };

    assert_eq!(
        source.current_request("Read every file under src and summarize it."),
        "Run the tests."
    );
}

#[test]
fn a_prompt_handed_down_as_the_persons_words_is_the_request() {
    let context = RootUserContext::from_history("Run the tests.", &[]).expect("a context with a current request");
    let source = RootRequestSource {
        current_prompt_is_root_authority: true,
        root_context: Some(&context),
        ..root_request_source()
    };

    assert_eq!(source.current_request("Run the tests too."), "Run the tests too.");
}

#[test]
fn a_child_told_nothing_but_the_history_falls_back_to_the_last_thing_said() {
    let said = ["Set it up.".to_owned(), "Run the tests.".to_owned()];
    let source = RootRequestSource {
        root_user_messages: &said,
        ..root_request_source()
    };

    assert_eq!(source.current_request("summarize src"), "Run the tests.");
}

#[test]
fn a_child_told_nothing_at_all_carries_no_authority() {
    assert!(root_request_source().current_request("summarize src").is_empty());
}

#[test]
fn a_review_turn_carries_the_request_the_source_decided_on() {
    let pending = Message::assistant(None, Vec::new());
    let model = model();
    let id = call_id();
    let said = ["Run the tests.".to_owned()];
    let source = RootRequestSource {
        root_user_messages: &said,
        ..root_request_source()
    };

    let turn = source.review_turn(&model, &pending, &id, "summarize src");

    assert_eq!(turn.origin, ReviewOrigin::Subagent);
    assert_eq!(turn.current_root_request, "Run the tests.");
    assert_eq!(turn.target_call_id, &id);
}

#[test]
fn a_review_request_borrows_everything_it_names() {
    let pending = Message::assistant(None, Vec::new());
    let model = model();
    let id = call_id();
    let targets = targets();

    let request = ReviewRequest {
        review_turn: ReviewTurnContext {
            model: &model,
            pending_assistant: &pending,
            target_call_id: &id,
            origin: ReviewOrigin::Root,
            review_attempt_available: true,
            trusted_root_context: "",
            current_turn_untrusted_messages: &[],
            current_root_request: "Run the tests.",
            calls: crate::review_calls::ReviewCalls::unrecorded(),
        },
        proven_bindings: ProvenBindings::default(),
        prior_tool_results: PriorToolResults::default(),
        targets: &targets,
        action: Action::Command(CommandAction {
            command: "cargo test",
            resolved_cwd: "/w",
            background: false,
            target_os: TargetOs::MacOs,
        }),
    };

    let Action::Command(command) = &request.action else {
        panic!("the action is the one that was built");
    };
    assert_eq!(command.command, "cargo test");
    assert_eq!(request.review_turn.model.as_str(), "openai/gpt-5");
}

#[test]
fn a_missing_schema_says_which_kind_of_missing_it_is() {
    let tool = ToolName::new("mcp_example_write").expect("a non-empty tool name");
    let dynamic = ToolAction {
        tool_name: &tool,
        arguments_json: "{}",
        schema: ToolSchema::Unavailable,
    };
    let builtin = ToolAction {
        tool_name: &tool,
        arguments_json: "{}",
        schema: ToolSchema::NotNeeded,
    };

    assert_ne!(
        dynamic.schema, builtin.schema,
        "a schema that should have been there and was not is not the same \
             answer as a tool that was never owed one"
    );
}

#[test]
fn review_view_selection_uses_only_normalized_action_and_origin_facts() {
    let pending = Message::assistant(None, Vec::new());
    let model = model();
    let id = call_id();
    let mut request = ReviewRequest {
        review_turn: ReviewTurnContext {
            model: &model,
            pending_assistant: &pending,
            target_call_id: &id,
            origin: ReviewOrigin::Root,
            review_attempt_available: true,
            trusted_root_context: "",
            current_turn_untrusted_messages: &[],
            current_root_request: "",
            calls: crate::review_calls::ReviewCalls::unrecorded(),
        },
        proven_bindings: ProvenBindings::default(),
        prior_tool_results: PriorToolResults::default(),
        targets: &targets(),
        action: Action::Command(CommandAction {
            command: "vercel deploy --prod",
            resolved_cwd: "/tmp/workspace",
            background: false,
            target_os: TargetOs::Linux,
        }),
    };

    for command in [
        "vercel deploy --prod",
        "rm -rf dist",
        "gh pr create --body \"$(cat .trogonai-pr-body.md)\"",
        "./cleanup --all",
        "find generated -delete",
        "git restore .",
    ] {
        request.action = Action::Command(CommandAction {
            command,
            resolved_cwd: "/tmp/workspace",
            background: false,
            target_os: TargetOs::Linux,
        });
        assert_eq!(select_review_view(&request), ReviewView::Contextual);
    }

    let review = FileReview::new(b"before\n", b"after\n").expect("a small review");
    let tool = ToolName::new("write_file").expect("a non-empty tool name");
    request.action = Action::FileMutation(FileMutationAction {
        tool_name: &tool,
        display_path: "report.md",
        preimage: Preimage::Present,
        review: &review,
    });
    assert_eq!(select_review_view(&request), ReviewView::Normal);

    request.action = Action::Tool(ToolAction {
        tool_name: &tool,
        arguments_json: "{}",
        schema: ToolSchema::NotNeeded,
    });
    assert_eq!(select_review_view(&request), ReviewView::Normal);

    request.action = Action::Tool(ToolAction {
        tool_name: &tool,
        arguments_json: "{}",
        schema: ToolSchema::Unavailable,
    });
    assert_eq!(select_review_view(&request), ReviewView::Contextual);

    request.action = Action::ShellInput(ShellInputAction {
        arguments_json: "{}",
        receiver: None,
    });
    assert_eq!(select_review_view(&request), ReviewView::Contextual);

    request.review_turn.origin = ReviewOrigin::Subagent;
    request.action = Action::Tool(ToolAction {
        tool_name: &tool,
        arguments_json: "{}",
        schema: ToolSchema::NotNeeded,
    });
    assert_eq!(select_review_view(&request), ReviewView::Contextual);
}
