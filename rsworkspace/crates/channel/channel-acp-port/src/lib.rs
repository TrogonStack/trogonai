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
//! - [`BridgeSettings`] is what every bridge reads from its environment, and
//!   [`BridgeRuntime`] is the process around the pipeline: connecting, seeding,
//!   binding the gateway's stream and claim bucket, starting the ACP client and
//!   serving until shutdown. A bridge binary is its [`Platform`], its decoder
//!   and its outbound sender.
#![cfg_attr(test, allow(clippy::expect_used, clippy::panic, clippy::unwrap_used))]

mod acp_port;
mod bot_token;
mod buffered_render_client;
mod chunk;
mod constants;
mod dead_letters;
mod delivery_limit;
mod group_admission;
mod idle_threads;
mod intake;
mod lanes;
mod live_reply;
mod media_tool;
mod outbound;
mod pipeline;
mod runtime;
mod settings;
mod thread_idle_ttl;
mod turn;
mod turn_limit;

pub(crate) use acp_port::{AcpBridge, AcpPort, SessionMethods};
pub use bot_token::{BlankBotTokenError, BotToken};
pub use buffered_render_client::{BufferedRenderClient, Progress};
pub use chunk::chunk_utf16;
pub use constants::{
    HEADER_DELIVERIES, HEADER_ERROR, HEADER_SOURCE_SEQUENCE, HEADER_SOURCE_STREAM, HEADER_SOURCE_SUBJECT,
    INBOUND_PROGRESS_INTERVAL, NEW_SESSION_ACKNOWLEDGEMENT, TOOLS_FAILED_REPLY, TOOLS_ONLY_REPLY,
};
pub use dead_letters::{DeadLetters, EnsureDeadLettersError, one_line};
pub use delivery_limit::DeliveryLimit;
pub use group_admission::{GroupAdmission, GroupAdmissionError};
pub use live_reply::interval_after;
pub use media_tool::{MediaTool, MediaToolError};
pub use outbound::{EditText, SendText, SendTyping};
pub use pipeline::{DecodeInbound, Pipeline, PipelineError, sender_endpoint};
pub use runtime::{BootError, BridgeRuntime, Inbound, RunError, SeedError, ServeError, open_inbound, seed_principals};
pub use settings::{BridgeSettings, Platform, SeedUserError, SettingsError, UserIdFormat, non_blank_var};
pub use thread_idle_ttl::ThreadIdleTtl;
pub use turn_limit::TurnLimit;
