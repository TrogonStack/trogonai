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

fn reader(bucket: &str, role: &str) -> serde_json::Value {
    json!({
        "publish": [
            format!("$JS.API.STREAM.INFO.KV_{bucket}"),
            format!("$JS.API.STREAM.MSG.GET.KV_{bucket}")
        ],
        "subscribe": [format!("_INBOX.teams.{role}.>")]
    })
}

#[tokio::test]
async fn owners_publish_and_revoke_only_their_own_records() -> Result<()> {
    let setup = NatsToken::new("inventory-setup")?;
    let directory = NatsToken::new("directory-owner")?;
    let acp = NatsToken::new("acp-owner")?;
    let directory_reader = NatsToken::new("directory-reader")?;
    let acp_reader = NatsToken::new("acp-reader")?;
    let cluster = TlsJetStreamCluster::start(&[
        (setup.clone(), json!({"publish":["$JS.API.>"],"subscribe":["_INBOX.>"]})),
        (directory.clone(), owner("TEAM_DIRECTORY", "directory")),
        (acp.clone(), owner("TEAM_ACP_SESSIONS", "acp")),
        (directory_reader.clone(), reader("TEAM_DIRECTORY", "directory")),
        (acp_reader.clone(), reader("TEAM_ACP_SESSIONS", "acp")),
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
    let record = serde_json::to_vec(&live_acp_json())?;
    let registered = dispatch(&directory_js, register.clone(), &mapping).await?;
    let provisioned = dispatch(&acp_js, provision.clone(), &record).await?;
    assert_eq!(registered, ("registered", 1));
    assert_eq!(provisioned, ("provisioned", 1));
    assert_eq!(dispatch(&directory_js, register.clone(), &mapping).await?, registered);
    assert_eq!(dispatch(&acp_js, provision.clone(), &record).await?, provisioned);
    for (connection, command, input) in [
        (&directory_js, provision.clone(), &record),
        (&acp_js, register.clone(), &mapping),
    ] {
        assert!(matches!(
            dispatch(connection, command, input).await,
            Err(InventoryError::Open)
        ));
    }

    let directory_check_js = connect(
        &cluster.config(&directory_reader).context("directory reader")?,
        &directory_check(registered.1),
    )
    .await?;
    let acp_check_js = connect(
        &cluster.config(&acp_reader).context("ACP reader")?,
        &acp_check(provisioned.1),
    )
    .await?;
    assert_eq!(
        dispatch(&directory_check_js, directory_check(registered.1), &mapping).await?,
        ("matched", registered.1)
    );
    assert_eq!(
        dispatch(&acp_check_js, acp_check(provisioned.1), &record).await?,
        ("matched", provisioned.1)
    );
    for (connection, command, input) in [
        (&directory_check_js, acp_check(provisioned.1), &record),
        (&acp_check_js, directory_check(registered.1), &mapping),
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
            expected_revision: provisioned.1,
        },
    };
    assert_eq!(dispatch(&acp_js, withdraw, &record).await?, ("revoked", provisioned.1));
    assert!(matches!(
        dispatch(&acp_check_js, acp_check(provisioned.1), &record).await,
        Err(InventoryError::Denied)
    ));
    assert!(matches!(
        dispatch(&acp_js, provision, &record).await,
        Err(InventoryError::Denied)
    ));
    assert_eq!(
        dispatch(&directory_js, revoke(registered.1), &mapping).await?,
        ("revoked", registered.1)
    );
    assert!(matches!(
        dispatch(&directory_check_js, directory_check(registered.1), &mapping).await,
        Err(InventoryError::NotFound)
    ));
    assert!(matches!(
        dispatch(&directory_js, register, &mapping).await,
        Err(InventoryError::Denied)
    ));
    Ok(())
}
