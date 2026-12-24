//! Trusted fill over NATS request-reply.
//!
//! The repository has no browser or site-automation component an agent can
//! drive (a search of the harness tools, the MCP crates and the workspace finds
//! only browser sign-in flows for the product's own users). So this adapter
//! asks a trusted-fill worker, subscribed to [`TRUSTED_FILL_SUBJECT`], to act
//! on the website. The contract is `trusted_fill.proto`. The request carries
//! the `SecretRef` the worker resolves itself, the login username, the
//! website, the browser session, the idempotency key and the contact fields. A
//! contact fill also carries the origin the use request named, which the
//! worker holds the page to. It never carries a password.

use std::time::Duration;

use futures::FutureExt;
use futures::future::BoxFuture;
use trogon_agent_vault_domain::domain::{
    IdempotencyKey, Origin, SecretRef, SecretVersion, SessionId, UseFailureReason, UseKind, Website,
};
use trogon_nats::RequestClient;
use trogonai_proto::agent_vault::TrustedFillReplyCase;
use trogonai_proto::agent_vault::TrustedFillRequestCase;
use trogonai_proto::agent_vault::processor_v1alpha1 as proto;

use super::{DEFAULT_REPLY_TIMEOUT, request_reply};
use crate::ports::{Profile, TrustedFillProcessor};

/// The subject a trusted-fill worker answers on, as a queue group.
pub use crate::constants::TRUSTED_FILL_SUBJECT;

/// Asks a trusted-fill worker to sign in or fill a contact form.
#[derive(Clone)]
pub struct NatsTrustedFill<C> {
    client: C,
    subject: String,
    timeout: Duration,
}

impl<C: RequestClient> NatsTrustedFill<C> {
    pub fn new(client: C) -> Self {
        Self {
            client,
            subject: TRUSTED_FILL_SUBJECT.to_owned(),
            timeout: DEFAULT_REPLY_TIMEOUT,
        }
    }

    pub fn with_subject(mut self, subject: impl Into<String>) -> Self {
        self.subject = subject.into();
        self
    }

    pub fn with_timeout(mut self, timeout: Duration) -> Self {
        self.timeout = timeout;
        self
    }

    async fn run(&self, action: TrustedFillRequestCase, kind: UseKind) -> Result<(), UseFailureReason> {
        let request = proto::TrustedFillRequest { action: Some(action) };
        let reply: Option<proto::TrustedFillReply> =
            request_reply(&self.client, &self.subject, self.timeout, &request).await;
        // A worker that cannot be reached left the form unfinished.
        let unfinished = UseFailureReason::FillIncomplete;
        match reply.and_then(|reply| reply.outcome) {
            Some(TrustedFillReplyCase::Done(_)) => Ok(()),
            Some(TrustedFillReplyCase::Failed(failed)) => {
                let reason = UseFailureReason::try_from(&failed.reason).unwrap_or(unfinished);
                Err(if reason.applies_to(kind) { reason } else { unfinished })
            }
            None => Err(unfinished),
        }
    }
}

impl<C: RequestClient> TrustedFillProcessor for NatsTrustedFill<C> {
    fn sign_in<'a>(
        &'a self,
        secret_ref: &'a SecretRef,
        secret_version: SecretVersion,
        profile: &'a Profile,
        website: &'a Website,
        session_id: &'a SessionId,
        key: &'a IdempotencyKey,
        allowed_origin: Option<&'a Origin>,
    ) -> BoxFuture<'a, Result<(), UseFailureReason>> {
        async move {
            let Profile::Login { username, .. } = profile else {
                return Err(UseFailureReason::ItemUnavailable);
            };
            #[allow(clippy::needless_update)]
            let action = TrustedFillRequestCase::SignIn(Box::new(proto::TrustedFillSignInRequest {
                secret_ref: secret_ref.as_str().to_owned(),
                username: username.clone(),
                website: website.as_str().to_owned(),
                session_id: session_id.as_str().to_owned(),
                idempotency_key: key.as_str().to_owned(),
                secret_version: secret_version.get(),
                allowed_origin: allowed_origin.map(|origin| origin.as_str().to_owned()),
                ..Default::default()
            }));
            self.run(action, UseKind::LoginSignIn).await
        }
        .boxed()
    }

    fn fill_contact<'a>(
        &'a self,
        profile: &'a Profile,
        allowed_origin: &'a Origin,
        submit: bool,
        session_id: &'a SessionId,
        key: &'a IdempotencyKey,
    ) -> BoxFuture<'a, Result<(), UseFailureReason>> {
        async move {
            let Profile::Contact {
                full_name,
                email,
                phone,
                address,
                ..
            } = profile
            else {
                return Err(UseFailureReason::ItemUnavailable);
            };
            let action = TrustedFillRequestCase::FillContact(Box::new(proto::TrustedFillContactRequest {
                full_name: full_name.clone(),
                email: email.clone(),
                phone: phone.clone(),
                postal_address: address.as_ref().map(crate::address::to_wire).into(),
                session_id: session_id.as_str().to_owned(),
                idempotency_key: key.as_str().to_owned(),
                allowed_origin: Some(allowed_origin.as_str().to_owned()),
                submit: submit.then_some(true),
            }));
            self.run(action, UseKind::ContactFill).await
        }
        .boxed()
    }
}
