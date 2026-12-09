//! Requests an egress proxy holds while its decider makes up its mind: the
//! ticket a question offers and what the proxy answers a later verdict.

mod held_verdict_reply;
mod hold_id;
mod hold_id_error;
mod hold_ticket;

pub use held_verdict_reply::HeldVerdictReply;
pub use hold_id::HoldId;
pub use hold_id_error::HoldIdError;
pub use hold_ticket::HoldTicket;
