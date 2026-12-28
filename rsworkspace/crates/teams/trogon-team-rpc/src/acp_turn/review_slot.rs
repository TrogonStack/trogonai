//! A review form belongs to one in-flight ACP prompt. Only its owner polls
//! the Team RPC future, so ending the prompt also cancels any pending read.

use std::sync::{Mutex, PoisonError};

use agent_client_protocol::v1::schema::{CreateElicitationRequest, CreateElicitationResponse};
use tokio::sync::oneshot;
use uuid::Uuid;

use super::{ReviewFocus, review_form};

type Answer = oneshot::Sender<Option<ReviewFocus>>;

struct Pending {
    nonce: String,
    requested: oneshot::Sender<Answer>,
}

#[derive(Default)]
pub(super) struct ReviewSlot(Mutex<Option<Pending>>);

pub(super) struct Window<'a> {
    slot: &'a ReviewSlot,
    pub(super) nonce: String,
    pub(super) requested: oneshot::Receiver<Answer>,
}

impl ReviewSlot {
    pub(super) fn open(&self) -> Window<'_> {
        let nonce = Uuid::new_v4().to_string();
        let (requested, receive) = oneshot::channel();
        *self.0.lock().unwrap_or_else(PoisonError::into_inner) = Some(Pending {
            nonce: nonce.clone(),
            requested,
        });
        Window {
            slot: self,
            nonce,
            requested: receive,
        }
    }

    fn claim(&self, request: &CreateElicitationRequest, session: &str) -> Option<Pending> {
        self.0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take_if(|window| review_form::matches_review(request, session, &window.nonce))
    }

    pub(super) async fn answer(
        &self,
        request: &CreateElicitationRequest,
        session: &str,
    ) -> agent_client_protocol::Result<CreateElicitationResponse> {
        let unsupported = agent_client_protocol::Error::method_not_found;
        let window = self.claim(request, session).ok_or_else(unsupported)?;
        let (answer, receive) = oneshot::channel();
        window.requested.send(answer).map_err(|_| unsupported())?;
        let choice = receive.await.map_err(|_| unsupported())?;
        Ok(review_form::review_answer(choice.map(ReviewFocus::as_str)))
    }
}

impl Window<'_> {
    // Closing and claiming compete on the same lock. An early EndTurn
    // cannot publish a reply after the Session has asked for a decision.
    pub(super) fn finish_without_answer(&self, result: anyhow::Result<String>) -> anyhow::Result<String> {
        if !self.close_unused() && result.is_ok() {
            return Err(super::AcpTurnError::Cancelled.into());
        }
        result
    }

    fn close_unused(&self) -> bool {
        self.slot
            .0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take_if(|pending| pending.nonce == self.nonce)
            .is_some()
    }
}

impl Drop for Window<'_> {
    fn drop(&mut self) {
        self.close_unused();
    }
}
