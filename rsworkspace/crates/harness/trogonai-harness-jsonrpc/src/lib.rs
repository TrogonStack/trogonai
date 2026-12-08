#![cfg_attr(test, allow(clippy::expect_used, clippy::panic, clippy::unwrap_used))]

//! JSON-RPC 2.0 over a child process's pipes.
//!
//! More than one protocol the runtime speaks is JSON-RPC to a program it
//! started: the Model Context Protocol frames each message as one line, the
//! Language Server Protocol puts a `Content-Length` header in front of it. What
//! they share is here, and only that: how frames are cut out of a byte stream
//! and written back, what shape a message has, how long a request may take, and
//! the order a child is taken down in.
//!
//! What a protocol does with a message once it has one (which notifications
//! matter, which questions the server may put back, what a request is for) stays
//! with that protocol. A dispatcher that routes for one protocol is built from
//! these pieces rather than shared between them.

#![forbid(unsafe_code)]

pub mod connection;
pub mod deadline;
pub mod frame;
pub mod message;
pub mod teardown;

pub use connection::{ConnectionState, Seams, WritePhase};
pub use deadline::Deadline;
pub use frame::{
    ContentLengthFraming, Encoded, FrameReadError, FrameReader, Framing, MAX_HEADER_BYTES, NewlineFraming, write_frame,
};
pub use message::{
    ClassifyError, INTERNAL_ERROR, InvalidEnvelopeError, METHOD_NOT_FOUND, Message, ResponseId, classify,
    error_response, request_id_of, result_response, validate_response_envelope,
};
pub use teardown::{Shutdown, close_child};
