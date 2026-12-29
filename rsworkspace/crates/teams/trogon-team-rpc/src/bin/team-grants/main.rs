//! Render caller-specific Team client NATS permission blocks offline.
//!
//! The operator applies the block inside one tenant account. The command
//! needs no connection or credentials and grants no ACP or admin access.

use std::collections::BTreeSet;
use std::io::{self, Write};

use anyhow::{Result, ensure};
use clap::{Parser, ValueEnum};
use serde::Serialize;
use trogon_peer_nats::{PeerAccount, PeerCaller, PeerConnectionId, PeerPermissions, PeerPrincipal, PeerTenant};
use trogon_team_rpc::{
    channel_publish_subjects, input_publish_subjects, job_publish_subjects, private_role_publish_subjects,
    work_publish_subjects,
};

/// Offline NATS permission profile for one TenantAccount caller connection.
#[derive(Debug, Parser)]
#[command(name = "team-grants")]
struct Options {
    #[arg(long)]
    tenant: String,
    /// Subject principal bound to this connection by the broker.
    #[arg(long)]
    caller: String,
    /// Broker-granted reply inbox partition.
    #[arg(long)]
    connection: String,
    /// Explicit service grant. Repeat for distinct services.
    #[arg(long = "grant", required = true, value_enum)]
    grant: Vec<Grant>,
}

/// Opt-in publish grants composed into the permission block.
#[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd, ValueEnum)]
enum Grant {
    Peer,
    Channel,
    /// General work claims and renewals. Excludes private assignments.
    Work,
    /// Private claims only. Excludes ordinary claims and renewals.
    PrivateRole,
    Job,
    Input,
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
    let tenant = PeerTenant::new(options.tenant)?;
    let caller = PeerCaller::new(options.caller)?;
    let connection = PeerConnectionId::new(options.connection)?;
    let account = PeerAccount::TenantAccount { tenant: tenant.clone() };
    let principal = PeerPrincipal::new(tenant, caller);
    // Always mint the connection-scoped reply subscription, even when Peer
    // publish methods are not selected.
    let peer = PeerPermissions::for_connection(&account, &principal, &connection)?;

    let mut publish = Vec::new();
    for grant in grants {
        match grant {
            Grant::Peer => publish.extend(peer.publish_allow().iter().cloned()),
            Grant::Channel => publish.extend(channel_publish_subjects(&account, &principal)?),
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
        }
    }

    Ok(PermissionBlock {
        publish: AllowList { allow: publish },
        subscribe: AllowList {
            allow: peer.subscribe_allow().to_vec(),
        },
    })
}

fn unique_grants(grants: &[Grant]) -> Result<BTreeSet<Grant>> {
    ensure!(!grants.is_empty(), "at least one --grant is required");
    let mut selected = BTreeSet::new();
    for grant in grants {
        ensure!(selected.insert(*grant), "duplicate --grant");
    }
    ensure!(
        !(selected.contains(&Grant::Work) && selected.contains(&Grant::PrivateRole)),
        "cannot combine --grant work with --grant private-role"
    );
    Ok(selected)
}

#[cfg(test)]
mod tests;
