//! Team membership RPC on a shared account (ADRs 0016 and 0082).
//!
//! Broker grants must restrict each connection to the caller's own
//! `{tenant}.teams.v1.{kind}.{id}.TeamService.{method}` subjects and
//! `_INBOX.{tenant}.{kind}.{id}.{connection}.*` subscriptions.
//! Bind each instance to one tenant. Only the delivered subject identifies
//! the caller, and replies cannot be redirected to another principal.

mod acp_client_permissions;
mod acp_turn;
mod admission;
mod channel_client;
mod connection;
mod connector;
mod constants;
mod enrolled;
mod fault;
mod managed_prompt;
mod review_input;
mod server;
mod tool_execution;
mod work_pool;

pub use acp_client_permissions::{AcpClientPermissions, AcpClientPermissionsError};
pub use acp_turn::{AcpTurn, ReviewFocus, request_registered_post};
pub use channel_client::{
    ChannelRpcClient, InputRpcClient, JobRpcClient, ToolPermissionRpcClient, WorkRpcClient, channel_publish_subjects,
    input_publish_subjects, job_publish_subjects, private_role_publish_subjects, tool_permission_publish_subjects,
    work_publish_subjects,
};
pub use connection::{authenticated_client, authenticated_worker};
pub use connector::{
    ClaimedAssignment, ExpectedAssignment, ExpectedReply, acknowledge as acknowledge_managed_batch,
    reserve_managed_turn, run_attached, run_attached_post, run_attached_reply, run_claimed,
};
pub use constants::{
    TEAM_CHANNEL_AGENT_METHODS, TEAM_CHANNEL_SERVICE_NAME, TEAM_INPUT_AGENT_METHODS, TEAM_INPUT_PERSON_METHODS,
    TEAM_INPUT_SERVICE_NAME, TEAM_JOB_AGENT_METHODS, TEAM_JOB_SERVICE_NAME, TEAM_TOOL_PERMISSION_AGENT_METHODS,
    TEAM_TOOL_PERMISSION_PERSON_METHODS, TEAM_TOOL_PERMISSION_SERVICE_NAME, TEAM_WORK_AGENT_METHODS,
    TEAM_WORK_SERVICE_NAME,
};
pub use enrolled::{
    DirectAssignment, DirectRecovery, TrustedPeerRun, TrustedPeerRunError, recover_enrolled_sender_once,
    run_enrolled_attached, run_enrolled_once, run_enrolled_sender_once,
};
pub use review_input::{ReviewPromptStrategy, ReviewScope, prompt_managed_turn};
pub use server::{TeamRpcServeError, serve_team_rpc};
pub use tool_execution::{
    ExactToolExecutionOwner, RegisteredChannelPost, ToolExecutionScope, TrustedExecutionLease, TrustedToolCall,
    consume_one_use_tool_permission,
};
pub use work_pool::{ClaimNextError, PrivateRole, claim_next_for_role, wait_for_private_role, wait_for_role};
