use async_nats::jetstream::{self, kv};
use trogon_nats::{NatsToken, test_support::TlsJetStreamCluster};

use super::*;

fn owner(bucket: &str, role: &str) -> serde_json::Value {
    json!({
        "publish": [
            format!("$JS.API.STREAM.INFO.KV_{bucket}"),
            format!("$JS.API.STREAM.MSG.GET.KV_{bucket}"),
            format!("$KV.{bucket}.>")
        ],
        "subscribe": [format!("_INBOX.teams.{role}.>")]
    })
}

fn policy_owner() -> serde_json::Value {
    // Read live operations without `$KV.TEAM_TOOL_OPERATIONS.>` publish so the
    // policy identity cannot provision or revoke execution-owner records.
    json!({
        "publish": [
            "$JS.API.STREAM.INFO.KV_TEAM_TOOL_OPERATIONS",
            "$JS.API.STREAM.MSG.GET.KV_TEAM_TOOL_OPERATIONS",
            "$JS.API.STREAM.INFO.KV_TEAM_TOOL_GRANTS",
            "$JS.API.STREAM.MSG.GET.KV_TEAM_TOOL_GRANTS",
            "$KV.TEAM_TOOL_GRANTS.>"
        ],
        "subscribe": ["_INBOX.teams.grants.>"]
    })
}

fn revision(outcome: &Outcome) -> u64 {
    match outcome {
        Outcome::Revision { revision, .. } | Outcome::Operation { revision, .. } => *revision,
        Outcome::GrantIssued(receipt) => receipt.revision(),
    }
}

#[tokio::test]
async fn owners_publish_and_revoke_only_their_own_records() -> Result<()> {
    let setup = NatsToken::new("inventory-setup")?;
    let directory = NatsToken::new("directory-owner")?;
    let acp = NatsToken::new("acp-owner")?;
    let cluster = TlsJetStreamCluster::start(&[
        (setup.clone(), json!({"publish":["$JS.API.>"],"subscribe":["_INBOX.>"]})),
        (directory.clone(), owner("TEAM_DIRECTORY", "directory")),
        (acp.clone(), owner("TEAM_ACP_SESSIONS", "acp")),
    ])
    .await;
    let config = cluster.config(&setup).context("setup")?;
    let admin = jetstream::new(trogon_nats::connect_once(&config, config.auth.clone(), NATS_CONNECT_TIMEOUT).await?);
    for name in ["TEAM_DIRECTORY", "TEAM_ACP_SESSIONS"] {
        admin
            .create_key_value(kv::Config {
                bucket: name.into(),
                num_replicas: 3,
                history: 5,
                ..Default::default()
            })
            .await?;
    }
    let register = Command::Directory {
        action: DirectoryAction::Register,
    };
    let provision = Command::Acp {
        action: AcpAction::Provision,
    };
    let directory_js = connect(&cluster.config(&directory).context("directory")?, &register).await?;
    let acp_js = connect(&cluster.config(&acp).context("ACP")?, &provision).await?;
    let mapping = serde_json::to_vec(&directory_json())?;
    let mut session = acp_json();
    session["expires_at_ms"] = json!(4_102_444_800_000_u64);
    let record = serde_json::to_vec(&session)?;
    let registered = dispatch(&directory_js, register.clone(), &mapping).await?;
    let provisioned = dispatch(&acp_js, provision.clone(), &record).await?;
    assert!(matches!(
        registered,
        Outcome::Revision {
            status: "registered",
            revision: 1
        }
    ));
    assert!(matches!(
        provisioned,
        Outcome::Revision {
            status: "provisioned",
            revision: 1
        }
    ));
    assert_eq!(revision(&dispatch(&directory_js, register.clone(), &mapping).await?), 1);
    assert_eq!(revision(&dispatch(&acp_js, provision.clone(), &record).await?), 1);
    for (connection, command, input) in [
        (&directory_js, provision.clone(), &record),
        (&acp_js, register.clone(), &mapping),
    ] {
        assert!(matches!(
            dispatch(connection, command, input).await,
            Err(InventoryError::Open)
        ));
    }
    let revoke = |revision| Command::Directory {
        action: DirectoryAction::Revoke {
            expected_revision: revision,
        },
    };
    assert!(matches!(
        dispatch(&directory_js, revoke(2), &mapping).await,
        Err(InventoryError::Conflict)
    ));
    let withdraw = Command::Acp {
        action: AcpAction::Revoke {
            expected_revision: revision(&provisioned),
        },
    };
    assert!(matches!(
        dispatch(&acp_js, withdraw, &record).await?,
        Outcome::Revision {
            status: "revoked",
            revision: 1
        }
    ));
    assert!(matches!(
        dispatch(&acp_js, provision, &record).await,
        Err(InventoryError::Denied)
    ));
    assert!(matches!(
        dispatch(&directory_js, revoke(revision(&registered)), &mapping).await?,
        Outcome::Revision {
            status: "revoked",
            revision: 1
        }
    ));
    assert!(matches!(
        dispatch(&directory_js, register, &mapping).await,
        Err(InventoryError::Denied)
    ));
    Ok(())
}

#[tokio::test]
async fn execution_and_policy_owners_are_isolated() -> Result<()> {
    let setup = NatsToken::new("tool-inventory-setup")?;
    let execution = NatsToken::new("execution-owner")?;
    let policy = NatsToken::new("policy-owner")?;
    let cluster = TlsJetStreamCluster::start(&[
        (setup.clone(), json!({"publish":["$JS.API.>"],"subscribe":["_INBOX.>"]})),
        (execution.clone(), owner("TEAM_TOOL_OPERATIONS", "operations")),
        (policy.clone(), policy_owner()),
    ])
    .await;
    let config = cluster.config(&setup).context("setup")?;
    let admin = jetstream::new(trogon_nats::connect_once(&config, config.auth.clone(), NATS_CONNECT_TIMEOUT).await?);
    for name in ["TEAM_TOOL_OPERATIONS", "TEAM_TOOL_GRANTS"] {
        admin
            .create_key_value(kv::Config {
                bucket: name.into(),
                num_replicas: 3,
                history: 5,
                ..Default::default()
            })
            .await?;
    }

    let provision = Command::Operations {
        action: OperationsAction::Provision,
    };
    let issue = Command::Grants {
        action: GrantsAction::Issue,
    };
    let execution_js = connect(&cluster.config(&execution).context("execution")?, &provision).await?;
    let policy_js = connect(&cluster.config(&policy).context("policy")?, &issue).await?;
    let operation = serde_json::to_vec(&operation_json())?;

    let provisioned = dispatch(&execution_js, provision.clone(), &operation).await?;
    let Outcome::Operation {
        status: "provisioned",
        revision: operation_revision,
        operation_id,
    } = provisioned
    else {
        anyhow::bail!("expected operation provision receipt");
    };
    assert_eq!(operation_revision, 1);
    assert_eq!(operation_id.len(), 64);

    // Execution owner cannot open the grants bucket.
    assert!(matches!(
        dispatch(
            &execution_js,
            issue.clone(),
            serde_json::to_vec(&grant_issue_json(&operation_id))?.as_slice()
        )
        .await,
        Err(InventoryError::Open)
    ));
    // Policy can confirm an identical live read, but cannot create a new key.
    let mut foreign = operation_json();
    foreign["tool_call_id"] = json!("policy-forged");
    assert!(matches!(
        dispatch(&policy_js, provision.clone(), serde_json::to_vec(&foreign)?.as_slice()).await,
        Err(InventoryError::Denied | InventoryError::Unavailable)
    ));

    let issued = dispatch(
        &policy_js,
        issue.clone(),
        serde_json::to_vec(&grant_issue_json(&operation_id))?.as_slice(),
    )
    .await?;
    let Outcome::GrantIssued(receipt) = issued else {
        anyhow::bail!("expected grant issuance receipt");
    };
    assert_eq!(receipt.person_id(), "person");
    assert_eq!(receipt.revision(), 1);
    // Grant expiry is capped by the live operation deadline.
    assert_eq!(receipt.expires_at(), 4_102_444_800_000);

    let mut receipt_bytes = serde_json::to_vec(&receipt)?;
    let revoke = Command::Grants {
        action: GrantsAction::Revoke,
    };
    assert!(matches!(
        dispatch(&policy_js, revoke.clone(), &receipt_bytes).await?,
        Outcome::Revision {
            status: "revoked",
            revision: 1
        }
    ));
    assert!(matches!(
        dispatch(&policy_js, revoke.clone(), &receipt_bytes).await,
        Err(InventoryError::NotFound)
    ));

    // Identical operation facts remain idempotent after the grant is gone.
    assert_eq!(
        revision(&dispatch(&execution_js, provision.clone(), &operation).await?),
        operation_revision
    );

    // A new operation identity is required after grant revoke (retained tombstones).
    let mut renewed = operation_json();
    renewed["tool_call_id"] = json!("tool-call-2");
    let renewed_bytes = serde_json::to_vec(&renewed)?;
    let renewed = dispatch(&execution_js, provision, &renewed_bytes).await?;
    let Outcome::Operation {
        operation_id: renewed_id,
        revision: renewed_revision,
        ..
    } = renewed
    else {
        anyhow::bail!("expected renewed operation");
    };

    // Requested grant expiry is capped by the live operation deadline.
    let mut late = grant_issue_json(&renewed_id);
    late["expires_at"] = json!(4_102_444_800_001_u64);
    let capped = dispatch(&policy_js, issue, serde_json::to_vec(&late)?.as_slice()).await?;
    let Outcome::GrantIssued(capped_receipt) = capped else {
        anyhow::bail!("expected capped grant");
    };
    assert_eq!(capped_receipt.expires_at(), 4_102_444_800_000);

    // Exact receipt only: a zero/wildcard revision must not revoke.
    receipt_bytes = serde_json::to_vec(&capped_receipt)?;
    let mut forged = serde_json::from_slice::<serde_json::Value>(&receipt_bytes)?;
    forged["revision"] = json!(0);
    assert!(matches!(
        dispatch(&policy_js, revoke, serde_json::to_vec(&forged)?.as_slice()).await,
        Err(InventoryError::InvalidInput | InventoryError::Conflict | InventoryError::NotFound)
    ));

    let withdraw = Command::Operations {
        action: OperationsAction::Revoke {
            expected_revision: renewed_revision,
        },
    };
    assert!(matches!(
        dispatch(&execution_js, withdraw, &renewed_bytes).await?,
        Outcome::Revision {
            status: "revoked",
            revision: _
        }
    ));
    Ok(())
}
