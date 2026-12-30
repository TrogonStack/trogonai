//! A single-use form belongs to one in-flight ACP prompt. Only its owner polls
//! the Team RPC future, so ending the prompt also cancels the outstanding operation.

use std::sync::{Mutex, PoisonError};

use agent_client_protocol::v1::schema::{CreateElicitationRequest, CreateElicitationResponse};
use tokio::sync::oneshot;
use uuid::Uuid;

use super::{ReviewFocus, post_form, review_form};

pub(super) type ReviewSlot = FormSlot<Option<ReviewFocus>>;
pub(super) type PostSlot = FormSlot<bool>;

struct Pending<T> {
    nonce: String,
    requested: oneshot::Sender<oneshot::Sender<T>>,
}

pub(super) struct FormSlot<T> {
    pending: Mutex<Option<Pending<T>>>,
    matches: fn(&CreateElicitationRequest, &str, &str) -> bool,
    can_resume: fn(&T) -> bool,
    response: fn(T) -> CreateElicitationResponse,
}

impl Default for ReviewSlot {
    fn default() -> Self {
        Self {
            pending: Mutex::default(),
            matches: review_form::matches_review,
            can_resume: |_| true,
            response: |choice| review_form::review_answer(choice.map(ReviewFocus::as_str)),
        }
    }
}

impl Default for PostSlot {
    fn default() -> Self {
        Self {
            pending: Mutex::default(),
            matches: post_form::matches_post,
            can_resume: |posted| *posted,
            response: post_form::post_answer,
        }
    }
}

pub(super) struct Window<'a, T> {
    slot: &'a FormSlot<T>,
    pub(super) nonce: String,
    pub(super) can_resume: fn(&T) -> bool,
    pub(super) requested: oneshot::Receiver<oneshot::Sender<T>>,
}

impl<T> FormSlot<T> {
    pub(super) fn open(&self) -> Window<'_, T> {
        let nonce = Uuid::new_v4().to_string();
        let (requested, receive) = oneshot::channel();
        *self.pending.lock().unwrap_or_else(PoisonError::into_inner) = Some(Pending {
            nonce: nonce.clone(),
            requested,
        });
        Window {
            slot: self,
            can_resume: self.can_resume,
            nonce,
            requested: receive,
        }
    }

    fn claim(&self, request: &CreateElicitationRequest, session: &str) -> Option<Pending<T>> {
        self.pending
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take_if(|window| (self.matches)(request, session, &window.nonce))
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
        Ok((self.response)(choice))
    }
}

impl<T> Window<'_, T> {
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
            .pending
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .take_if(|pending| pending.nonce == self.nonce)
            .is_some()
    }
}

impl<T> Drop for Window<'_, T> {
    fn drop(&mut self) {
        self.close_unused();
    }
}
