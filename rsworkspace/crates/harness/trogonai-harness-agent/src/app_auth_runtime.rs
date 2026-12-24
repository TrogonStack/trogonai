//! Notices for sign-in failures shown to a person.

use trogonai_harness_auth::PrepareError;
use trogonai_harness_types::{NoticeTone, SemanticNotice};

use crate::constants::TOPIC;

/// What a person is told when a sign-in could not be started.
#[must_use]
pub fn login_error_notice(error: &PrepareError) -> SemanticNotice {
    let (tone, body) = match error {
        PrepareError::OAuth(trogonai_harness_auth::OAuthError::AccessDenied) => (
            NoticeTone::Error,
            "Vercel sign-in was denied. The current credential is unchanged.",
        ),
        PrepareError::OAuth(trogonai_harness_auth::OAuthError::ExpiredToken) => (
            NoticeTone::Warning,
            "The Vercel sign-in code expired. The current credential is unchanged; run /login to try again.",
        ),
        _ => (
            NoticeTone::Error,
            "Vercel sign-in failed. The current credential is unchanged.",
        ),
    };
    notice(tone, body)
}

/// What a person is told when a sign-in ended without a session.
#[must_use]
pub fn sign_in_failure_notice(error: &trogonai_harness_auth::SignInError) -> SemanticNotice {
    let (tone, body) = match error {
        trogonai_harness_auth::SignInError::Poll(trogonai_harness_auth::PollError::OAuth(
            trogonai_harness_auth::OAuthError::AccessDenied,
        )) => (
            NoticeTone::Error,
            "Vercel sign-in was denied. The current credential is unchanged.",
        ),
        trogonai_harness_auth::SignInError::Poll(
            trogonai_harness_auth::PollError::OAuth(trogonai_harness_auth::OAuthError::ExpiredToken)
            | trogonai_harness_auth::PollError::TimedOut,
        ) => (
            NoticeTone::Warning,
            "The Vercel sign-in code expired. The current credential is unchanged; run /login to try again.",
        ),
        _ => (
            NoticeTone::Error,
            "Vercel sign-in failed. The current credential is unchanged.",
        ),
    };
    notice(tone, body)
}

fn notice(tone: NoticeTone, body: impl Into<String>) -> SemanticNotice {
    SemanticNotice::new(TOPIC, tone, body)
}
