use super::{
    Arc, Authority, BTreeSet, Caller, ConnectError, Duration, ErrorCode, Gateway, Store, TestAuthority, Ulid, api,
    common,
};
use anyhow::{Context, ensure};
use buffa::MessageName;
use connectrpc::ErrorDetail;

// Exercise the real wire conversion without racing a revocation against a live issue transfer.
struct PendingChange(TestAuthority);

#[async_trait::async_trait]
impl Authority for PendingChange {
    async fn caller(
        &self,
        store: &Store,
        board: &str,
        bearer: &str,
        profile: Option<&str>,
    ) -> Result<Caller, ConnectError> {
        if bearer == self.0.observer {
            let detail = api::PendingAuthorizationChange {
                change_id: u64::MAX,
                ..Default::default()
            };
            return Err(
                ConnectError::new(ErrorCode::FailedPrecondition, "authorization change pending").with_detail(
                    ErrorDetail::from_message(api::PendingAuthorizationChange::FULL_NAME, &detail),
                ),
            );
        }
        self.0.caller(store, board, bearer, profile).await
    }

    async fn assignment_ids(&self) -> Result<BTreeSet<String>, ConnectError> {
        self.0.assignment_ids().await
    }

    async fn assignment_identity(&self, store: &Store, board: &str, id: &str) -> Result<Option<Caller>, ConnectError> {
        self.0.assignment_identity(store, board, id).await
    }
}

#[tokio::test]
#[ignore = "requires Node and the built TypeScript transport via mise run check:board-connect-nats"]
async fn board_over_connect_nats() -> anyhow::Result<()> {
    let broker = common::Server::start_dedicated().await;
    let js = broker.jetstream().await;
    let nats = js.client();
    let auth = Arc::new(PendingChange(TestAuthority {
        owner: Ulid::generate().to_string(),
        observer: Ulid::generate().to_string(),
    }));
    let gateway = Gateway {
        store: Store::open(js).await?,
        auth: auth.clone(),
    };
    let _service = gateway.micro(&nats).await?;
    nats.flush().await?;

    let output = tokio::time::timeout(
        Duration::from_secs(100),
        tokio::process::Command::new("node")
            .current_dir(std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../../tsworkspace/apps/console"))
            .arg("test/board-nats.e2e.mjs")
            .env("NATS_URL", format!("nats://{}", broker.address()))
            .env(
                "BOARD_ID",
                format!("brd_{}", Ulid::generate().to_string().to_lowercase()),
            )
            .env("BOARD_OWNER", &auth.0.owner)
            .env("BOARD_PENDING", &auth.0.observer)
            .kill_on_drop(true)
            .output(),
    )
    .await
    .context("the Board client did not finish")??;
    let stderr = String::from_utf8_lossy(&output.stderr)
        .replace(&auth.0.owner, "[credential]")
        .replace(&auth.0.observer, "[credential]");
    ensure!(output.status.success(), "Board over NATS failed: {stderr}");
    Ok(())
}
