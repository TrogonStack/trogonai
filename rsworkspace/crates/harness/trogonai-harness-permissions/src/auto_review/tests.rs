use std::sync::Arc;

use trogonai_harness_types::{Message, ModelId, ToolCallId};

use super::*;
use crate::classification::{
    Action, CommandAction, Decision, ProvenBindings, Rationale, ReviewOrigin, ReviewTurnContext, Risk,
};
use crate::command_effect::TargetOs;
use crate::prior_tool_results::PriorToolResults;
use crate::target::{CallTarget, CallTargets, TargetRole};

struct Always(Option<Decision>);

#[async_trait]
impl AutomaticReviewer for Always {
    async fn review<'a>(&self, _request: &ReviewRequest<'a>) -> Option<Verdict> {
        Some(Verdict {
            risk: Risk::Low,
            decision: self.0?,
            rationale: Rationale::parse("the human asked for it").expect("a bounded rationale"),
        })
    }
}

#[test]
fn a_reviewer_is_held_as_one_value_and_holding_none_is_review_being_off() {
    let pending = Message::assistant(None, Vec::new());
    let model = ModelId::new("openai/gpt-5").expect("a non-empty model");
    let id = ToolCallId::new("r-call").expect("a non-empty id");
    let targets = CallTargets::one(TargetRole::Target, CallTarget::new("notes.txt"));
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

    let off: Option<Arc<dyn AutomaticReviewer>> = None;
    assert!(off.is_none(), "no reviewer is automatic review being off");

    let on: Arc<dyn AutomaticReviewer> = Arc::new(Always(Some(Decision::Clear)));
    let verdict = futures_executor::block_on(on.review(&request)).expect("a verdict");
    assert_eq!(verdict.decision, Decision::Clear);

    let silent: Arc<dyn AutomaticReviewer> = Arc::new(Always(None));
    assert_eq!(futures_executor::block_on(silent.review(&request)), None);
}
