//! Render caller-specific Team client NATS permission blocks offline.
//!
//! The operator applies the block inside one tenant account. The command
//! needs no broker connection or credentials. ACP client and responder
//! grants reuse the library permission builders. Other grants stay Peer
//! caller and connection scoped.

use std::collections::BTreeSet;
use std::io::{self, Write};

use acp_nats::{AcpPrefix, AcpSessionId};
use acp_nats_agent::AgentPermissions;
use anyhow::{Context, Result, ensure};
use clap::{Parser, ValueEnum};
use serde::Serialize;
use trogon_peer_nats::{PeerAccount, PeerCaller, PeerConnectionId, PeerPermissions, PeerPrincipal, PeerTenant};
use trogon_team_rpc::{
    AcpClientPermissions, channel_publish_subjects, input_publish_subjects, job_publish_subjects,
    private_role_publish_subjects, tool_permission_publish_subjects, work_publish_subjects,
};

/// Offline NATS permission profile for one TenantAccount caller connection.
#[derive(Debug, Parser)]
#[command(name = "team-grants")]
struct Options {
    #[arg(long)]
    tenant: String,
    /// Subject principal bound to this connection by the broker.
    #[arg(long)]
    caller: Option<String>,
    /// Broker-granted reply inbox partition.
    #[arg(long)]
    connection: Option<String>,
    /// Explicit service grant. Repeat for distinct services.
    #[arg(long = "grant", required = true, value_enum)]
    grant: Vec<Grant>,
    /// Dedicated ACP prefix assigned to one Session.
    #[arg(long = "acp-prefix")]
    acp_prefix: Option<String>,
    /// Native ACP Session ID confined by the grant builders.
    #[arg(long = "acp-session")]
    acp_session: Option<String>,
    /// With `--grant acp-client`, publish replies into the derived responder inbox.
    #[arg(long = "acp-replies", action = clap::ArgAction::SetTrue)]
    acp_replies: bool,
    /// With --grant acp-responder, allow elicitation/create for this Session.
    #[arg(long)]
    acp_elicitation: bool,
}

/// Opt-in publish grants composed into the permission block.
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd, ValueEnum)]
enum Grant {
    Peer,
    Channel,
    /// Post as an existing member without channel discovery, reads or membership changes.
    ChannelPost,
    /// General work claims and renewals. Excludes private assignments.
    Work,
    /// Private claims only. Excludes ordinary claims and renewals.
    PrivateRole,
    Job,
    Input,
    /// Exact one-use tool permission worker methods. Never includes Decide.
    ToolPermission,
    /// Session-scoped ACP client grants. Composable with Team client grants.
    AcpClient,
    /// Session-scoped ACP responder grants. Must be selected alone.
    AcpResponder,
}

#[derive(Debug, Eq, PartialEq, Serialize)]
struct PermissionBlock {
    publish: AllowList,
    subscribe: AllowList,
}

#[derive(Debug, Eq, PartialEq, Serialize)]
struct AllowList {
    allow: Vec<String>,
}

fn main() -> Result<()> {
    let block = render(Options::parse())?;
    writeln!(io::stdout().lock(), "{}", serde_json::to_string(&block)?)?;
    Ok(())
}

fn render(options: Options) -> Result<PermissionBlock> {
    let grants = unique_grants(&options.grant)?;
    let tenant = PeerTenant::new(&options.tenant)?;
    let wants_acp_client = grants.contains(&Grant::AcpClient);
    let wants_acp_responder = grants.contains(&Grant::AcpResponder);
    let wants_acp = wants_acp_client || wants_acp_responder;

    ensure!(
        !options.acp_replies || wants_acp_client,
        "--acp-replies requires --grant acp-client"
    );
    ensure!(
        wants_acp || (options.acp_prefix.is_none() && options.acp_session.is_none()),
        "ACP flags require --grant acp-client or --grant acp-responder"
    );

    ensure!(
        !options.acp_elicitation || wants_acp_responder,
        "--acp-elicitation requires --grant acp-responder"
    );
    if wants_acp_responder {
        ensure!(options.caller.is_none(), "--grant acp-responder rejects --caller");
        ensure!(
            options.connection.is_none(),
            "--grant acp-responder rejects --connection"
        );
        let (prefix, session) = acp_scope(&options)?;
        let inbox = responder_inbox_prefix(&tenant, &prefix);
        let agent = if options.acp_elicitation {
            AgentPermissions::for_assigned_session_with_elicitation(&prefix, &session, &inbox)?
        } else {
            AgentPermissions::for_assigned_session(&prefix, &session, &inbox)?
        };
        return Ok(PermissionBlock {
            publish: AllowList {
                allow: agent.publish_allow().to_vec(),
            },
            subscribe: AllowList {
                allow: agent.subscribe_allow().to_vec(),
            },
        });
    }

    let caller = PeerCaller::new(options.caller.as_deref().context("--caller is required")?)?;
    let connection = PeerConnectionId::new(options.connection.as_deref().context("--connection is required")?)?;
    let account = PeerAccount::TenantAccount { tenant: tenant.clone() };
    let principal = PeerPrincipal::new(tenant.clone(), caller);
    // Always mint the connection-scoped reply subscription, even when Peer
    // publish methods are not selected.
    let peer = PeerPermissions::for_connection(&account, &principal, &connection)?;

    let mut publish = Vec::new();
    let mut subscribe = peer.subscribe_allow().to_vec();
    for grant in grants {
        match grant {
            Grant::Peer => publish.extend(peer.publish_allow().iter().cloned()),
            Grant::Channel => publish.extend(channel_publish_subjects(&account, &principal)?),
            Grant::ChannelPost => publish.push(
                channel_publish_subjects(&account, &principal)?
                    .into_iter()
                    .find(|subject| subject.ends_with(".PostToChannel"))
                    .context("missing channel post method")?,
            ),
            Grant::Work => {
                // The service also registers ClaimPrivateWork for dedicated workers.
                publish.extend(
                    work_publish_subjects(&account, &principal)?
                        .into_iter()
                        .filter(|subject| {
                            matches!(
                                subject.rsplit('.').next(),
                                Some("ListEligibleWork" | "GetWork" | "ClaimWork" | "RenewWork" | "CompleteWork")
                            )
                        }),
                );
            }
            Grant::PrivateRole => publish.extend(private_role_publish_subjects(&account, &principal)?),
            Grant::Job => publish.extend(job_publish_subjects(&account, &principal)?),
            Grant::Input => publish.extend(input_publish_subjects(&account, &principal)?),
            Grant::ToolPermission => publish.extend(tool_permission_publish_subjects(&account, &principal)?),
            Grant::AcpClient => {
                let (prefix, session) = acp_scope(&options)?;
                let inbox = options.acp_replies.then(|| responder_inbox_prefix(&tenant, &prefix));
                let acp = AcpClientPermissions::for_assigned_session(&prefix, &session, inbox.as_deref())?;
                publish.extend(acp.publish_allow().iter().cloned());
                subscribe.extend(acp.subscribe_allow().iter().cloned());
            }
            Grant::AcpResponder => anyhow::bail!("responder grants require a separate connection"),
        }
    }

    Ok(PermissionBlock {
        publish: AllowList { allow: publish },
        subscribe: AllowList { allow: subscribe },
    })
}

fn unique_grants(grants: &[Grant]) -> Result<BTreeSet<Grant>> {
    ensure!(!grants.is_empty(), "at least one --grant is required");
    let mut selected = BTreeSet::new();
    for grant in grants {
        ensure!(selected.insert(*grant), "duplicate --grant");
    }
    ensure!(
        !(selected.contains(&Grant::Channel) && selected.contains(&Grant::ChannelPost)),
        "cannot combine --grant channel with --grant channel-post"
    );
    ensure!(
        !(selected.contains(&Grant::Work) && selected.contains(&Grant::PrivateRole)),
        "cannot combine --grant work with --grant private-role"
    );
    ensure!(
        !selected.contains(&Grant::AcpResponder) || selected.len() == 1,
        "--grant acp-responder must be alone"
    );
    Ok(selected)
}

fn acp_scope(options: &Options) -> Result<(AcpPrefix, AcpSessionId)> {
    let prefix = options.acp_prefix.as_deref().context("--acp-prefix is required")?;
    let session = options.acp_session.as_deref().context("--acp-session is required")?;
    Ok((AcpPrefix::new(prefix)?, AcpSessionId::new(session)?))
}

/// Dedicated responder `custom_inbox_prefix`. The `acp:responder` token keeps
/// this partition distinct from Peer caller IDs under `_INBOX.<tenant>.`.
fn responder_inbox_prefix(tenant: &PeerTenant, prefix: &AcpPrefix) -> String {
    format!("_INBOX.{}.acp:responder.{}", tenant.as_str(), prefix.as_str())
}

#[cfg(test)]
mod tests;
