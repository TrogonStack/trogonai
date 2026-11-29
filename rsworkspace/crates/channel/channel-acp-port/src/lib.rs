//! The ACP side of a chat channel bridge, shared by every channel binary.
//!
//! `trogon-channel` owns everything channel-neutral and knows no agent
//! protocol; each `channel-bridge-*` binary knows one platform. What sits
//! between them, reaching an ACP agent through `acp-nats`, is the same for
//! every platform, so it lives here once instead of being copied into each
//! bridge (see `docs/architecture/multi-channel-agent-routing.md`: "a second
//! channel imports the same brain; it never copies it").
//!
//! - [`AcpPort`] implements [`trogon_channel::AgentPort`] over the acp-nats
//!   `Bridge`.
//! - [`BufferedRenderClient`] is the ACP client half: it collects a session's
//!   streamed text until the turn ends and the bridge sends it.
//! - [`chunk_utf16`] splits a reply to fit a platform's message limit.
//! - [`Pipeline`] carries one inbound message to the agent and its reply back;
//!   a bridge plugs in only its decoder and its outbound API, and
//!   [`Pipeline::consume`] runs it over the inbound stream, one lane per chat.
//! - [`open_inbound`] and [`BridgeRuntime`] are the process around it: binding
//!   the gateway's stream and claim bucket, starting the ACP client and serving
//!   until shutdown, so a bridge binary is its config, decoder and sender.
#![cfg_attr(test, allow(clippy::expect_used, clippy::panic, clippy::unwrap_used))]

mod acp_port;
mod buffered_render_client;
mod chunk;
mod constants;
mod lanes;
mod pipeline;
mod runtime;

pub use acp_port::{AcpBridge, AcpPort, AcpPortError, SessionMethod, SessionMethods};
pub use buffered_render_client::BufferedRenderClient;
pub use chunk::chunk_utf16;
pub use constants::{INBOUND_PROGRESS_INTERVAL, NEW_SESSION_ACKNOWLEDGEMENT};
pub use pipeline::{
    DecodeInbound, Pipeline, PipelineError, SendText, SendTyping, inbound_consumer_config, sender_endpoint,
};
pub use runtime::{BootError, BridgeRuntime, Inbound, InboundSource, RunError, open_inbound};
