//! The document a subagent tool call is answered with.
//!
//! Every answer, whether a child was started or the request was thrown out, is
//! the same eight fields in the same order. That is deliberate: the model reads
//! them, and so does the runtime itself when a replayed turn asks whether an invocation
//! already ran, so a shape that varied by outcome would be a shape neither
//! reader could check.

use std::fmt::Write as _;

use trogonai_harness_types::SessionId;

use crate::child_limit::ChildLimit;
use crate::lifecycle::State;
use crate::name::OperationId;
use crate::operation::OutcomeCode;
use crate::paging::Cursor;

mod constants;

pub use constants::MAX_ERROR_CODE_BYTES;

/// Why a request was thrown out, in the words the model is shown.
///
/// The bound lives on the value here instead, so a code that is too long to write in one place
/// is too long in the other as well.
#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct ErrorCode(String);

impl ErrorCode {
    /// The code, cut to what will be written.
    #[must_use]
    pub fn new(raw: impl Into<String>) -> Self {
        let mut raw = raw.into();
        if raw.len() > MAX_ERROR_CODE_BYTES {
            raw.truncate(trogonai_harness_text::boundary::backward_boundary(
                &raw,
                MAX_ERROR_CODE_BYTES,
            ));
        }
        Self(raw)
    }

    /// The code as text.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl std::fmt::Display for ErrorCode {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.0)
    }
}

/// Where a request got to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum OutcomeStatus {
    /// The request was thrown out.
    Rejected,
    /// A child was looked at, and it is not in a state worth naming.
    Inspected,
    /// Somebody has to say yes before this goes further.
    AwaitingApproval,
    /// The wait ran out before the child reached what was waited for.
    WaitTimedOut,
    /// The manager did the thing, and this is what the thing was.
    Reached(OutcomeCode),
    /// A child was looked at, and this is where it stands.
    Settled(State),
}

impl OutcomeStatus {
    /// The spelling this status is written under.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Rejected => "rejected",
            Self::Inspected => "inspected",
            Self::AwaitingApproval => "awaiting_approval",
            Self::WaitTimedOut => "wait_timed_out",
            Self::Reached(code) => code.label(),
            Self::Settled(state) => state.label(),
        }
    }
}

/// What an answer reports, and everything that varies with it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OutcomeReport {
    /// The request was carried out, or at least got somewhere.
    Reached {
        /// Where it got to.
        status: OutcomeStatus,
        /// What was asked for, as the JSON the model is shown back.
        requested: String,
        /// Whether `requested` is already the complete document the model
        /// sees, with no scheduler-identity envelope around it.
        ///
        /// `render` below honors that by returning `requested` unchanged when this is `true`,
        /// instead of nesting it under the scheduler-identity envelope used for the
        /// `Command`-dispatch surface (`encode_result`, whose own tests still exercise this
        /// field with `verbatim: false`).
        verbatim: bool,
    },
    /// The request was thrown out.
    Refused {
        /// Why, as a code a caller can branch on.
        code: ErrorCode,
        /// Whether asking again could answer differently.
        retryable: bool,
        /// Optional explanation accompanying the refusal code.
        reason: Option<String>,
        /// The whole document to show the model instead of the
        /// scheduler-identity envelope, when this refusal is itself a
        /// managed dispatch's flat failure body.
        ///
        /// `Reached` already carries the whole body in `requested` and only needs a bit to say
        /// "show it bare"; `Refused` has no such field to repurpose, so this carries the
        /// document itself, `None` on every refusal that is not a managed failure.
        verbatim: Option<String>,
    },
}

/// One answer to one subagent tool call.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Outcome {
    /// The identity this answer is reported under.
    pub operation_id: OperationId,
    /// The child the answer is about, when it is about one.
    pub child_id: Option<SessionId>,
    /// Where the next page starts, when there is one.
    pub cursor: Option<Cursor>,
    /// What happened.
    pub report: OutcomeReport,
}

impl Outcome {
    /// Throws a request out under the identity its invocation is reported as.
    #[must_use]
    pub fn refused(invocation_id: &str, code: impl Into<String>, retryable: bool) -> Self {
        Self {
            operation_id: OperationId::for_invocation(invocation_id),
            child_id: None,
            cursor: None,
            report: OutcomeReport::Refused {
                code: ErrorCode::new(code),
                retryable,
                reason: None,
                verbatim: None,
            },
        }
    }

    /// Throws a request out at one of the root's [`ChildLimit`]s, telling the
    /// model what to do instead of sending it again.
    ///
    /// Never retryable: each limit is lifted only by something else happening
    /// first, and a model told to retry one retries without end.
    #[must_use]
    pub fn limit_refused(invocation_id: &str, limit: ChildLimit) -> Self {
        Self::refused(invocation_id, limit.code(), false).with_reason(Some(limit.guidance().to_owned()))
    }

    /// The same refusal, about a child and a place in its pages.
    #[must_use]
    pub fn about(mut self, child_id: Option<SessionId>, cursor: Option<Cursor>) -> Self {
        self.child_id = child_id;
        self.cursor = cursor;
        self
    }

    /// The same refusal, carrying the sentence a caller would show alongside
    /// its generic code. A no-op on a [`OutcomeReport::Reached`] outcome,
    /// which has no refusal to attach a reason to.
    #[must_use]
    pub fn with_reason(mut self, reason: Option<String>) -> Self {
        if let OutcomeReport::Refused { reason: slot, .. } = &mut self.report {
            *slot = reason;
        }
        self
    }

    /// The same refusal, shown to the model exactly as `body`, bypassing the
    /// scheduler-identity envelope. A no-op on a [`OutcomeReport::Reached`]
    /// outcome, which is made verbatim at construction instead (see its own
    /// `verbatim` field).
    #[must_use]
    pub fn with_verbatim(mut self, body: impl Into<String>) -> Self {
        if let OutcomeReport::Refused { verbatim: slot, .. } = &mut self.report {
            *slot = Some(body.into());
        }
        self
    }

    /// The answer a host shows for a receipt the runtime already rendered with
    /// [`Outcome::render`], such as the envelope `execute_owned` returns.
    ///
    /// A success passes through unchanged, so its fields sit where the tool
    /// contract puts them and its `status` names the operation that ran. A
    /// refusal is rebuilt from the envelope's code, retry flag and reason.
    #[must_use]
    pub fn from_rendered(invocation_id: &str, envelope: impl Into<String>) -> Self {
        let envelope = envelope.into();
        let value = match read_answer(invocation_id, &envelope) {
            AnswerRead::Reached(value) => value,
            AnswerRead::Refused(refusal) | AnswerRead::Unreadable(refusal) => return refusal,
        };
        let operation_id = value
            .get("operation_id")
            .and_then(serde_json::Value::as_str)
            .and_then(|text| OperationId::new(text).ok())
            .unwrap_or_else(|| OperationId::for_invocation(invocation_id));
        let child_id = value
            .get("child_id")
            .and_then(serde_json::Value::as_str)
            .and_then(|text| SessionId::new(text).ok());
        Self::shown_as(operation_id, child_id, envelope)
    }

    /// The answer a host shows for a managed dispatch's flat
    /// `{"ok":...,"result":...,"error_code":...}` body.
    ///
    /// The body is shown as it stands on both arms, with no scheduler-identity
    /// envelope around it. Only a body that cannot be read is replaced.
    #[must_use]
    pub fn from_managed(invocation_id: &str, body: impl Into<String>) -> Self {
        let body = body.into();
        match read_answer(invocation_id, &body) {
            AnswerRead::Reached(_) => Self::shown_as(OperationId::for_invocation(invocation_id), None, body),
            AnswerRead::Refused(refusal) => refusal.with_verbatim(body),
            AnswerRead::Unreadable(refusal) => refusal,
        }
    }

    /// A success shown to the model exactly as `body`.
    fn shown_as(operation_id: OperationId, child_id: Option<SessionId>, body: String) -> Self {
        Self {
            operation_id,
            child_id,
            cursor: None,
            report: OutcomeReport::Reached {
                // Never rendered: a verbatim report shows the body's own status.
                status: OutcomeStatus::Inspected,
                requested: body,
                verbatim: true,
            },
        }
    }

    /// Whether this answer reports the request as carried out.
    #[must_use]
    pub const fn ok(&self) -> bool {
        matches!(self.report, OutcomeReport::Reached { .. })
    }

    /// The document the model is shown.
    #[must_use]
    pub fn render(&self) -> String {
        match &self.report {
            OutcomeReport::Reached {
                requested,
                verbatim: true,
                ..
            } => return requested.clone(),
            OutcomeReport::Refused {
                verbatim: Some(body), ..
            } => return body.clone(),
            _ => {}
        }
        let (status, error_code, retryable, requested) = match &self.report {
            OutcomeReport::Reached { status, requested, .. } => (*status, None, false, requested.clone()),
            OutcomeReport::Refused {
                code,
                retryable,
                reason,
                ..
            } => {
                let mut requested = String::new();
                write_optional_string(&mut requested, reason.as_deref());
                (OutcomeStatus::Rejected, Some(code.as_str()), *retryable, requested)
            }
        };
        let mut out = String::new();
        write!(out, "{{\"ok\":{},\"operation_id\":", self.ok()).expect("a String never fails");
        write_json_string(&mut out, self.operation_id.as_str());
        out.push_str(",\"child_id\":");
        write_optional_string(&mut out, self.child_id.as_ref().map(SessionId::as_str));
        out.push_str(",\"status\":");
        write_json_string(&mut out, status.label());
        out.push_str(",\"error_code\":");
        write_optional_string(&mut out, error_code);
        write!(out, ",\"retryable\":{retryable},\"requested\":").expect("a String never fails");
        out.push_str(&requested);
        out.push_str(",\"cursor\":");
        let cursor = self.cursor.map(|cursor| cursor.to_string());
        write_optional_string(&mut out, cursor.as_deref());
        out.push('}');
        out
    }
}

/// What a host made of a body some other layer already wrote.
enum AnswerRead {
    /// The body says the request was carried out.
    Reached(serde_json::Value),
    /// The body is a well-formed refusal, rebuilt here.
    Refused(Outcome),
    /// The body is not an answer at all.
    Unreadable(Outcome),
}

fn read_answer(invocation_id: &str, body: &str) -> AnswerRead {
    let Ok(value) = serde_json::from_str::<serde_json::Value>(body) else {
        return AnswerRead::Unreadable(Outcome::refused(invocation_id, "invalid_json", true));
    };
    let Some(ok) = value.get("ok").and_then(serde_json::Value::as_bool) else {
        return AnswerRead::Unreadable(Outcome::refused(invocation_id, "invalid_envelope", true));
    };
    if ok {
        return AnswerRead::Reached(value);
    }
    let code = value
        .get("error_code")
        .and_then(serde_json::Value::as_str)
        .unwrap_or("host_failure");
    let retryable = value
        .get("retryable")
        .and_then(serde_json::Value::as_bool)
        .unwrap_or(false);
    // A managed body names its reason `result`; one rendered by `render` names it `requested`.
    let reason = value
        .get("result")
        .and_then(serde_json::Value::as_str)
        .or_else(|| value.get("requested").and_then(serde_json::Value::as_str))
        .map(str::to_owned);
    AnswerRead::Refused(Outcome::refused(invocation_id, code, retryable).with_reason(reason))
}

fn write_optional_string(out: &mut String, value: Option<&str>) {
    match value {
        Some(text) => write_json_string(out, text),
        None => out.push_str("null"),
    }
}

fn write_json_string(out: &mut String, value: &str) {
    let encoded = serde_json::Value::String(value.to_owned());
    write!(out, "{encoded}").expect("a String never fails");
}

#[cfg(test)]
mod tests;
