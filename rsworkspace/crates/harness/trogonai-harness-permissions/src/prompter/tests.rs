use trogonai_harness_types::{ToolCallId, ToolName};

use crate::prompt::PromptAnswer;

use super::{FileReview, PermissionRequest, PromptFailedError, PromptResponse, Prompter, SessionGrant, ToolCall};

/// A transport that answers whatever it was built with and keeps no grants.
struct Canned(PromptAnswer);

#[async_trait::async_trait(?Send)]
impl Prompter for Canned {
    async fn request(
        &self,
        _request: PermissionRequest,
        _call: &ToolCall,
        _review: Option<&FileReview<'_>>,
        _grant_offer: &[SessionGrant],
    ) -> Result<PromptResponse, PromptFailedError> {
        Ok(PromptResponse::new(self.0, None))
    }
}

/// A transport with somewhere to put a remembered answer.
#[derive(Default)]
struct Remembering {
    kept: std::sync::Mutex<Vec<SessionGrant>>,
}

#[async_trait::async_trait(?Send)]
impl Prompter for Remembering {
    async fn request(
        &self,
        _request: PermissionRequest,
        _call: &ToolCall,
        _review: Option<&FileReview<'_>>,
        _grant_offer: &[SessionGrant],
    ) -> Result<PromptResponse, PromptFailedError> {
        Ok(PromptResponse::new(PromptAnswer::Always, None))
    }

    async fn retain_grant(&self, grant: &SessionGrant) -> Result<bool, PromptFailedError> {
        let mut kept = self.kept.lock().expect("no test panics while holding this");
        if !kept.iter().any(|held| held == grant) {
            kept.push(grant.clone());
        }
        Ok(true)
    }
}

fn a_call() -> ToolCall {
    ToolCall::local(
        ToolCallId::new("r-call".to_owned()).expect("a call id"),
        ToolName::new("write_file".to_owned()).expect("a tool name"),
        "{}".to_owned(),
    )
}

fn a_request() -> PermissionRequest {
    PermissionRequest::new(1, "write_file note.txt").expect("a request")
}

fn a_grant() -> SessionGrant {
    SessionGrant::new("write_file", "/tmp/workspace/note.txt")
}

#[test]
fn a_transport_that_draws_nothing_still_answers() {
    let prompter = Canned(PromptAnswer::Once);
    let answer = futures_executor::block_on(prompter.request(a_request(), &a_call(), None, &[])).expect("an answer");
    assert_eq!(answer.answer(), PromptAnswer::Once);
}

#[test]
fn a_transport_that_keeps_no_grants_says_so_rather_than_failing() {
    let prompter = Canned(PromptAnswer::Always);
    let kept = futures_executor::block_on(prompter.retain_grant(&a_grant()));
    assert_eq!(kept, Ok(false));
}

#[test]
fn a_grant_kept_twice_is_held_once() {
    let prompter = Remembering::default();
    for _ in 0..2 {
        assert_eq!(futures_executor::block_on(prompter.retain_grant(&a_grant())), Ok(true));
    }
    assert_eq!(prompter.kept.lock().expect("no test panics here").len(), 1_usize);
}

#[test]
fn admission_can_hold_any_transport_or_none() {
    let installed: Option<Box<dyn Prompter>> = Some(Box::new(Canned(PromptAnswer::Deny)));
    let answer = futures_executor::block_on(async {
        match installed.as_deref() {
            None => None,
            Some(prompter) => Some(prompter.request(a_request(), &a_call(), None, &[a_grant()]).await),
        }
    });
    assert_eq!(answer, Some(Ok(PromptResponse::new(PromptAnswer::Deny, None))));
}
