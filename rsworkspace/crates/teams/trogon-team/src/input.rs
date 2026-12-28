//! Durable single-choice Session input for a managed Team peer attachment.
//!
//! One stream holds the owner's request and the Person's terminal decision.
//! The trusted host supplies live attachment and Person authorization; this
//! module never looks them up. Expiry is derived on reads and enforced when
//! deciding. Snapshots never authorize progress.

mod answer;
mod codec;
mod constants;
mod domain;
mod error;
mod events;
mod request;
mod state;
mod withdraw;

pub use answer::{AnswerSessionInput, AnswerSessionInputParams};
pub use constants::{INPUT_HISTORY_LIMIT, INPUT_MAX_LIFETIME_MS, REVIEW_QUESTION};
pub use domain::{
    AgentId, AttachmentId, CallerId, InputScope, InputStreamId, ManagedSessionId, PeerMessageId, PersonId, RequestId,
    ReviewChoice, SessionInputDecision, UnixMillis,
};
pub use error::InputError;
pub use events::{InputAnswered, InputEvent, InputRequested, InputWithdrawn};
pub use request::{RequestSessionInput, RequestSessionInputParams};
pub use state::{InputPhase, InputSnapshot, InputState, InputStatus};
pub use withdraw::WithdrawSessionInput;
