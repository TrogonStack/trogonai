use std::path::PathBuf;

use async_nats::jetstream::{self, kv};
use serde_json::json;
use trogon_nats::test_support::JetStreamTestServer;
use trogon_nats::{CredentialValue, NatsAuth};
use trogon_secrets_service::broker::store::{RESTORE_FENCE_BUCKET, RestoreFence};
use trogon_std::SecretString;
use uuid::Uuid;
use zeroize::Zeroizing;

use super::{FixtureResult, FixtureWorkspace, fixture_error};

pub const RELAY_RESTORE_FENCE_BUCKET: &str = "CONNECTOR_RELAY_RESTORE_FENCE";
pub const KEY_CUSTODY_USER: &str = "fixture-key-custody";
const HISTORY_ADMIN: &str = "fixture-history-admin";

pub struct NatsPreflightReceipt {
    pub history_address: String,
    pub restore_address: String,
    pub broker_restore_epoch: u64,
    pub relay_restore_epoch: u64,
}

pub struct NatsProvisioning {
    history_server: JetStreamTestServer,
    restore_server: JetStreamTestServer,
    pub history: jetstream::Context,
    pub restore: jetstream::Context,
    history_address: String,
    restore_address: String,
    pub key_custody_password_file: PathBuf,
}

impl NatsProvisioning {
    pub async fn start(workspace: &FixtureWorkspace) -> FixtureResult<Self> {
        let admin_password = Zeroizing::new(Uuid::new_v4().simple().to_string());
        let custody_password = Zeroizing::new(Uuid::new_v4().simple().to_string());
        let key_custody_password_file = workspace.write_secret("key-custody-nats.password", &custody_password)?;
        let configuration = Zeroizing::new(
            json!({
                "listen": "0.0.0.0:4222",
                "jetstream": {"store_dir": "/data"},
                "authorization": {
                    "users": [
                        {"user": HISTORY_ADMIN, "password": admin_password.as_str()},
                        {"user": KEY_CUSTODY_USER, "password": custody_password.as_str()},
                    ]
                }
            })
            .to_string(),
        );
        let admin = NatsAuth::UserPassword {
            user: HISTORY_ADMIN.to_owned(),
            password: CredentialValue::Literal(SecretString::new(admin_password.as_str())?),
        };
        let fixture = format!("nats-role-fixture-{}", Uuid::new_v4().simple());
        let history_server = JetStreamTestServer::start_configured(&configuration, Vec::new(), admin, &fixture).await?;
        let restore_server = JetStreamTestServer::start().await;
        if history_server.address() == restore_server.address() {
            return Err(fixture_error("the restore-fence NATS must be a distinct server"));
        }
        let history_address = loopback_address(&history_server)?;
        let restore_address = loopback_address(&restore_server)?;
        let history = history_server.jetstream().await;
        let restore = connect(&restore_address).await?;
        provision_fence(&restore, RESTORE_FENCE_BUCKET).await?;
        provision_fence(&restore, RELAY_RESTORE_FENCE_BUCKET).await?;
        Ok(Self {
            history_server,
            restore_server,
            history,
            restore,
            history_address,
            restore_address,
            key_custody_password_file,
        })
    }

    pub fn history_address(&self) -> &str {
        &self.history_address
    }

    pub fn restore_address(&self) -> &str {
        &self.restore_address
    }

    pub fn history_nats_url(&self) -> String {
        format!("nats://{}", self.history_address)
    }

    pub fn restore_nats_url(&self) -> String {
        format!("nats://{}", self.restore_address)
    }

    pub async fn verify(&self) -> FixtureResult<NatsPreflightReceipt> {
        let broker_restore_epoch = RestoreFence::open(&self.restore).await?.current().await?;
        let relay_bucket = self.restore.get_key_value(RELAY_RESTORE_FENCE_BUCKET).await?;
        let relay_restore_epoch = RestoreFence::new(relay_bucket).current().await?;
        if broker_restore_epoch == 0 || relay_restore_epoch == 0 {
            return Err(fixture_error("restore-fence epochs must be initialized"));
        }
        for bucket in [RESTORE_FENCE_BUCKET, RELAY_RESTORE_FENCE_BUCKET] {
            if self.history.get_key_value(bucket).await.is_ok() {
                return Err(fixture_error(
                    "a restore-fence bucket was created on the history server",
                ));
            }
        }
        probe_history_kv(&self.history).await?;
        Ok(NatsPreflightReceipt {
            history_address: self.history_address().to_owned(),
            restore_address: self.restore_address().to_owned(),
            broker_restore_epoch,
            relay_restore_epoch,
        })
    }
}

fn loopback_address(server: &JetStreamTestServer) -> FixtureResult<String> {
    let port = server
        .address()
        .rsplit(':')
        .next()
        .and_then(|port| port.parse::<u16>().ok())
        .ok_or_else(|| fixture_error("the NATS fixture address has no port"))?;
    Ok(format!("127.0.0.1:{port}"))
}

async fn connect(address: &str) -> FixtureResult<jetstream::Context> {
    let client = async_nats::ConnectOptions::new().connect(address).await?;
    Ok(jetstream::new(client))
}

async fn provision_fence(context: &jetstream::Context, bucket: &str) -> FixtureResult<u64> {
    let bucket = context
        .create_key_value(kv::Config {
            bucket: bucket.to_owned(),
            history: 1,
            ..Default::default()
        })
        .await?;
    let fence = RestoreFence::new(bucket);
    Ok(fence.advance().await?)
}

async fn probe_history_kv(context: &jetstream::Context) -> FixtureResult<()> {
    let bucket_name = format!("NATIVE_ACCEPTANCE_PROBE_{}", uuid::Uuid::new_v4().simple());
    let bucket = context
        .create_key_value(kv::Config {
            bucket: bucket_name.clone(),
            history: 1,
            ..Default::default()
        })
        .await?;
    bucket.put("probe", vec![1].into()).await?;
    let value = bucket
        .get("probe")
        .await?
        .ok_or_else(|| fixture_error("the history KV probe value is missing"))?;
    if value.as_ref() != [1] {
        return Err(fixture_error("the history KV probe value changed"));
    }
    context.delete_key_value(bucket_name).await?;
    Ok(())
}
