//! Explaining eligible unavailable servers alongside usable discovery results.

use crate::health::AuthenticationState;
pub use crate::model_scalar_json::encoded_json_scalar;
use crate::server_runtime::access_guard::OperationAccessGuard;
use crate::server_runtime::catalog::ServerState;
use crate::server_runtime::health_snapshot::server_health_facts;
use crate::server_runtime::published_tools::is_identifier_byte;
use crate::server_runtime::server::McpServer;
use crate::server_runtime::server_health::constants::WORKLOAD_GRANT_REFUSED;

/// The caller that can perform a remedy advertised beside an unavailable server.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum GuidanceSurface {
    /// A standalone native command.
    #[default]
    Cli,
    /// The native interactive application.
    Interactive,
    /// An ACP client that configures session MCP servers.
    Acp,
}

/// Presentation authority for unavailable-server guidance.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct GuidancePolicy {
    /// Which supported recovery action to suggest.
    pub surface: GuidanceSurface,
    /// Whether a human notice may accompany model-facing facts.
    pub notices: bool,
}

impl Default for GuidancePolicy {
    fn default() -> Self {
        Self {
            surface: GuidanceSurface::Cli,
            notices: true,
        }
    }
}

/// Adds eligible unavailable servers without replacing useful tool matches.
pub fn append_unavailable_guidance<'a>(
    result: &mut crate::runtime::SearchResult,
    servers: impl IntoIterator<Item = &'a McpServer>,
    access: &OperationAccessGuard<'_>,
    server_filter: Option<&str>,
    policy: GuidancePolicy,
    max_bytes: usize,
) {
    let mut entries = Vec::new();
    let mut notices = Vec::new();
    let mut total = 0;
    for server in servers {
        if server_filter.is_some_and(|filter| filter != server.config.name)
            || !server.is_published()
            || crate::startup_admission::decide(
                server.config.enabled,
                server.config.required,
                server.config.workspace_admission,
                crate::startup_admission::Phase::All,
            ) != crate::startup_admission::Decision::Connect
            || !access.allows(crate::access_policy::Target::ToolServer(&server.config.name))
            || access.authorize_owned_server(server).is_err()
        {
            continue;
        }
        let remedy = remedy(server);
        if remedy.is_none() && server.state != ServerState::Failed {
            continue;
        }
        total += 1;
        if entries.len() >= 32 {
            continue;
        }
        let name = trogonai_harness_text::TerminalSafe::encode(server.config.name.as_bytes(), 256).into_string();
        let command_name = if server
            .config
            .name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"._-".contains(&byte))
        {
            name.as_str()
        } else {
            "<server-name>"
        };
        let message = match remedy {
            Some(Remedy::Environment) => format!(
                "MCP server '{name}' is unavailable. Set {} before starting Trogonai.",
                trogonai_harness_text::TerminalSafe::encode(
                    server.config.bearer_token_env.as_deref().unwrap_or_default().as_bytes(),
                    256
                )
                .into_string()
            ),
            Some(Remedy::WorkloadGrant) => format!("MCP server '{name}' {WORKLOAD_GRANT_REFUSED}"),
            Some(Remedy::Interactive) => match policy.surface {
                GuidanceSurface::Cli => {
                    format!("MCP server '{name}' requires authentication. Run trogonai-agent mcp auth {command_name}.")
                }
                GuidanceSurface::Interactive => {
                    format!("MCP server '{name}' requires authentication. Run /mcp auth {command_name} --open.")
                }
                GuidanceSurface::Acp => format!(
                    "MCP server '{name}' requires authentication. Provide an Authorization header in the ACP client's mcpServers configuration, then reopen the session."
                ),
            },
            None => match policy.surface {
                GuidanceSurface::Cli => format!(
                    "MCP server '{name}' is unavailable. Check its configuration, then run trogonai-agent mcp list again."
                ),
                GuidanceSurface::Interactive => {
                    format!("MCP server '{name}' is unavailable. Check its configuration, then run /mcp reload.")
                }
                GuidanceSurface::Acp => {
                    format!("MCP server '{name}' is unavailable. Check its configuration, then reopen the ACP session.")
                }
            },
        };
        let mut entry = serde_json::Map::new();
        entry.insert(
            "authentication_required".to_owned(),
            serde_json::Value::Bool(remedy.is_some()),
        );
        entry.insert(
            "server".to_owned(),
            serde_json::Value::String(trogonai_harness_text::ModelScalar::encode(&name).into_string()),
        );
        entry.insert(
            "message".to_owned(),
            serde_json::Value::String(trogonai_harness_text::ModelScalar::encode(&message).into_string()),
        );
        if let Some(Remedy::Environment) = remedy {
            entry.insert(
                "environment".to_owned(),
                serde_json::Value::String(
                    trogonai_harness_text::ModelScalar::encode(
                        &trogonai_harness_text::TerminalSafe::encode(
                            server.config.bearer_token_env.as_deref().unwrap_or_default().as_bytes(),
                            256,
                        )
                        .into_string(),
                    )
                    .into_string(),
                ),
            );
        }
        entries.push(serde_json::Value::Object(entry));
        notices.push(message);
    }
    if total == 0 {
        return;
    }
    if let Ok(mut model) = serde_json::from_str::<serde_json::Value>(&result.model_output) {
        while !entries.is_empty() {
            model["unavailable_servers"] = serde_json::Value::Array(entries.clone());
            if let Some(first) = entries.iter().find(|entry| entry["authentication_required"] == true) {
                model["authentication_required"] = first.clone();
            } else if let Some(object) = model.as_object_mut() {
                object.remove("authentication_required");
            }
            if total > entries.len() {
                model["unavailable_servers_omitted"] = (total - entries.len()).into();
            }
            let candidate = model.to_string();
            if candidate.len() <= max_bytes {
                result.model_output = candidate;
                break;
            }
            entries.pop();
        }
    }
    if policy.notices {
        let notice = trogonai_harness_text::TerminalSafe::encode(notices.join("\n").as_bytes(), 4096).into_string();
        result.notice = Some(match result.notice.take() {
            Some(previous) => format!("{previous}\n{notice}"),
            None => notice,
        });
    }
}

/// What would make a server that refused reachable.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum Remedy {
    /// Somebody has to sign in interactively.
    Interactive,
    /// A named environment variable has to carry a token.
    Environment,
    /// The server refused the agent's workload authorization grant. Nobody
    /// can sign in to fix that: the platform that signs the grant, or the
    /// administrator of the server's authorization server, has to.
    WorkloadGrant,
}

/// Whether `query` names `identity` as a whole token, without case sensitivity.
#[must_use]
pub fn query_contains_complete_identity(query: &str, identity: &str) -> bool {
    if identity.is_empty() || identity.len() > query.len() {
        return false;
    }
    let query_bytes = query.as_bytes();
    let identity_bytes = identity.as_bytes();
    for start in 0..=query.len() - identity.len() {
        let end = start + identity.len();
        if !query_bytes[start..end]
            .iter()
            .zip(identity_bytes)
            .all(|(left, right)| left.eq_ignore_ascii_case(right))
        {
            continue;
        }
        if start > 0 && is_identifier_byte(query_bytes[start - 1]) {
            continue;
        }
        if end < query.len() && is_identifier_byte(query_bytes[end]) {
            continue;
        }
        return true;
    }
    false
}

fn remedy(server: &McpServer) -> Option<Remedy> {
    // Who can fix a refusal of a server that takes credentials at all.
    let credential_remedy = || {
        if server.config.uses_workload_grant() {
            Remedy::WorkloadGrant
        } else {
            Remedy::Interactive
        }
    };
    let facts = server_health_facts(server, false);
    if facts.connection.authentication_state(facts.config) == AuthenticationState::Required {
        return Some(credential_remedy());
    }
    if server.state != ServerState::Failed {
        return None;
    }
    if server.config.auth.is_some() {
        return Some(credential_remedy());
    }
    server.config.bearer_token_env.as_ref().map(|_| Remedy::Environment)
}

/// The listing to send instead, when a failed server needs authenticating.
///
/// `None` means no reachable server failed for want of credentials, so whatever
/// listing was going to be sent stands.
#[must_use]
pub fn render_authentication_required<'servers>(
    servers: impl IntoIterator<Item = &'servers McpServer>,
    access: &OperationAccessGuard<'_>,
    query: &str,
) -> Option<String> {
    servers
        .into_iter()
        .filter(|server| {
            access.allows(crate::access_policy::Target::ToolServer(&server.config.name))
                && query_contains_complete_identity(query, &server.config.name)
        })
        .find_map(|server| remedy(server).map(|remedy| render(server, remedy)))
}

fn render(server: &McpServer, remedy: Remedy) -> String {
    let mut out = String::from("{\"tools\":[],\"count\":0,\"authentication_required\":{\"server\":");
    out.push_str(&encoded_json_scalar(&server.config.name));
    match remedy {
        Remedy::Interactive => {
            out.push_str(",\"interactive\":true,\"message\":");
            out.push_str(&encoded_json_scalar(&format!(
                "Run /mcp auth {} --open in an interactive Trogonai session.",
                server.config.name
            )));
        }
        Remedy::WorkloadGrant => {
            out.push_str(",\"interactive\":false,\"message\":");
            out.push_str(&encoded_json_scalar(&format!("The server {WORKLOAD_GRANT_REFUSED}")));
        }
        Remedy::Environment => {
            out.push_str(",\"interactive\":false,\"environment\":");
            let variable = server.config.bearer_token_env.as_deref().unwrap_or_default();
            out.push_str(&encoded_json_scalar(variable));
            out.push_str(",\"message\":\"Set this environment variable before starting Trogonai.\"");
        }
    }
    out.push_str("}}");
    out
}

#[cfg(test)]
mod tests;
