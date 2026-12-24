#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]
#![allow(dead_code)]
#![allow(unused_imports)]

mod key_custody;
mod nats;
mod oauth;
mod oauth_process_tests;
mod openbao;
mod process;

pub use key_custody::KeyCustodyProcess;
pub use nats::{NatsPreflightReceipt, NatsProvisioning, RELAY_RESTORE_FENCE_BUCKET};
pub use oauth::{OAuthProviderLaunch, OAuthProviderProcess, parent_fixture_launch};
pub use openbao::{KmsProvisioning, OpenBaoAppRoleFixture, OpenBaoPreflightReceipt, OpenBaoProvisioning, OpenBaoScope};
pub use process::{FixtureWorkspace, ManagedProcess, ManagedProcessSpec};

use std::error::Error;
use std::io;
use std::time::Duration;

use url::Url;

pub type FixtureResult<T> = Result<T, Box<dyn Error + Send + Sync>>;

fn fixture_error(message: impl Into<String>) -> Box<dyn Error + Send + Sync> {
    Box::new(io::Error::other(message.into()))
}

pub struct NativePreflightReceipt {
    pub nats: NatsPreflightReceipt,
    pub openbao: OpenBaoPreflightReceipt,
    pub oauth_token_endpoint: String,
    pub oauth_process_id: Option<u32>,
}

pub struct NativeProcessProvisioning {
    pub nats: NatsProvisioning,
    pub openbao: OpenBaoProvisioning,
    pub oauth: OAuthProviderProcess,
    pub workspace: FixtureWorkspace,
}

impl NativeProcessProvisioning {
    pub async fn start(oauth: OAuthProviderLaunch) -> FixtureResult<Self> {
        tokio::time::timeout(Duration::from_secs(120), Self::start_inner(oauth))
            .await
            .map_err(|_| fixture_error("native process provisioning exceeded 120s"))?
    }

    pub async fn start_current_test_oauth(callback: Url) -> FixtureResult<Self> {
        Self::start(OAuthProviderLaunch::CurrentTestBinary { callback }).await
    }

    async fn start_inner(oauth: OAuthProviderLaunch) -> FixtureResult<Self> {
        let workspace = FixtureWorkspace::new()?;
        let nats = NatsProvisioning::start(&workspace).await?;
        let openbao = OpenBaoProvisioning::start(&workspace).await?;
        let oauth = OAuthProviderProcess::start(oauth, &workspace).await?;
        Ok(Self {
            workspace,
            nats,
            openbao,
            oauth,
        })
    }

    pub async fn verify(&self) -> FixtureResult<NativePreflightReceipt> {
        tokio::time::timeout(Duration::from_secs(60), async {
            let nats = self.nats.verify().await?;
            let openbao = self.openbao.verify().await?;
            self.oauth.verify_ready().await?;
            Ok(NativePreflightReceipt {
                nats,
                openbao,
                oauth_token_endpoint: self.oauth.token_endpoint.to_string(),
                oauth_process_id: self.oauth.process_id(),
            })
        })
        .await
        .map_err(|_| fixture_error("native process preflight exceeded 60s"))?
    }
}
