use board_runtime::Store;
use board_runtime::test_support::Server;
use trogon_std::env::ReadEnv;

use super::Reactors;

struct EmptyEnv;

impl ReadEnv for EmptyEnv {
    fn var(&self, _key: &str) -> Result<String, std::env::VarError> {
        Err(std::env::VarError::NotPresent)
    }
}

#[tokio::test]
async fn default_reactor_startup_does_not_create_the_attachment_import_index() {
    let server = Server::start().await;
    let store = Store::open(server.jetstream().await)
        .await
        .unwrap()
        .with_tenant_id("tenant-a");

    Box::pin(Reactors::open_with_env(&store, &EmptyEnv)).await.unwrap();

    assert!(
        server
            .jetstream()
            .await
            .get_stream("KV_board-attachment-imports")
            .await
            .is_err()
    );
}
