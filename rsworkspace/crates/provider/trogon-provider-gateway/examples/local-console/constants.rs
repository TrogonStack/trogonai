use axum::http::StatusCode as Code;
use std::time::Duration;

use super::wire::Account;

pub(super) const BAD: Code = Code::BAD_REQUEST;
pub(super) const DOWN: Code = Code::SERVICE_UNAVAILABLE;
pub(super) const DENIED: Code = Code::FORBIDDEN;
pub(super) const PREFIX: &str = "policy.egress";
pub(super) const SESSION: Duration = Duration::from_secs(8 * 3600);
pub(super) const CLEANUP_FAILED: &str = "Unable to finish provider credential cleanup.";
pub(super) const NAMES: [&str; 2] = ["personal", "work"];
pub(super) const ACCOUNTS: [Account; 2] = [
    Account {
        label: "Personal",
        slot: "default",
        provider: "OpenRouter",
    },
    Account {
        label: "Work",
        slot: "work",
        provider: "OpenRouter",
    },
];
pub(super) const PLAN_LEASE: i64 = 8 * 3600;
pub(super) const STREAM: &str = concat!(
    "data: {\"type\":\"response.created\",\"response\":{\"id\":\"r\",\"object\":\"response\",\"status\":\"in_progress\",\"model\":\"gpt-6\",\"output\":[]}}\n\n",
    "data: {\"type\":\"response.output_text.delta\",\"delta\":\"ready\"}\n\n",
    "data: {\"type\":\"response.completed\",\"response\":{\"id\":\"r\",\"object\":\"response\",\"status\":\"completed\",\"model\":\"gpt-6\",\"output\":[{\"id\":\"m\",\"type\":\"message\",\"role\":\"assistant\",\"status\":\"completed\",\"content\":[{\"type\":\"output_text\",\"text\":\"ready\"}]}],\"usage\":{\"input_tokens\":1,\"output_tokens\":1,\"input_tokens_details\":{\"cached_tokens\":1},\"output_tokens_details\":{\"reasoning_tokens\":1}}}}\n\n"
);

pub(super) const SOURCE: &str = "AGENT_CONNECTION_PERMISSIONS";
pub(super) const WINDOW: usize = 128;
pub(super) const LIMIT: usize = 25;
pub(super) const SOCKET: &str = "/run/spire/agent.sock";
pub(super) const GATEWAY: &str = "spiffe://provider.test/gateway";
pub(super) const CONTROL: &str = "spiffe://provider.test/connector-control";
pub(super) const AGENTS: [&str; 3] = ["worker-a", "worker-b", "worker-c"];
pub(super) const MAX_EVENTS: u64 = 4096;
