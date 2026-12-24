use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use futures_executor::block_on;
use trogonai_harness_host::memory::{FixedClock, FixedEntropy, FixedTimer, MemorySecretStore, ScriptedTransport};
use trogonai_harness_host::private_state::memory::MemoryPrivateDir;
use trogonai_harness_host::private_state::{PrivateDirHandle, PrivateStore};
use trogonai_harness_host::{CancelToken, Clock, HttpTransport, SecretError, SecretStore, Timer};
use trogonai_harness_types::Credential;

use super::*;
use crate::authorization::Authorizer;
use crate::contract::McpTransport;
use crate::credential_store::CredentialStore;
use crate::credentials::Credentials;
use crate::server_runtime::catalog::McpServerConfig;
use crate::server_runtime::server::NoLegacyUrlWaiters;

const ISSUER: &str = "https://auth.example.com";

struct CountingSecrets {
    inner: MemorySecretStore,
    loads: AtomicUsize,
}

#[async_trait::async_trait]
impl SecretStore for CountingSecrets {
    fn backend_label(&self) -> &str {
        "counting"
    }

    async fn load(&self, key: &str) -> Result<Option<String>, SecretError> {
        self.loads.fetch_add(1, Ordering::SeqCst);
        self.inner.load(key).await
    }

    async fn store(&self, key: &str, value: &str) -> Result<(), SecretError> {
        self.inner.store(key, value).await
    }

    async fn delete(&self, key: &str) -> Result<(), SecretError> {
        self.inner.delete(key).await
    }
}

fn endpoint(name: &str) -> String {
    format!("https://{name}.example.com/mcp")
}

fn credentials(name: &str) -> Credentials {
    Credentials {
        endpoint: endpoint(name),
        resource: endpoint(name),
        issuer: ISSUER.to_owned(),
        client_id: Some("client-123".to_owned()),
        client_secret: None,
        access_token: Credential::new(&format!("access-{name}")).expect("a token"),
        refresh_token: None,
        scope: "read".to_owned(),
        token_type: "Bearer".to_owned(),
        token_endpoint_auth_method: "none".to_owned(),
        expires_at_ms: 3_600_000,
        authorization_endpoint: Some(format!("{ISSUER}/authorize")),
        token_endpoint: format!("{ISSUER}/token"),
        revocation_endpoint: None,
    }
}

fn server(name: &str) -> McpServer {
    McpServer::configured(McpServerConfig {
        name: name.to_owned(),
        transport: McpTransport::Http,
        url: Some(endpoint(name)),
        allow_stored_credentials: true,
        ..McpServerConfig::default()
    })
}

#[test]
fn a_health_snapshot_reads_the_saved_sign_in_store_once_for_all_servers() {
    let names = ["docs", "search", "tickets"];
    let secrets = Arc::new(CountingSecrets {
        inner: MemorySecretStore::new(),
        loads: AtomicUsize::new(0),
    });
    let clock = FixedClock::new();
    let store = CredentialStore::new(
        PrivateStore::new(MemoryPrivateDir::new() as Arc<dyn PrivateDirHandle>),
        Arc::clone(&secrets) as Arc<dyn SecretStore>,
        Arc::new(clock.clone()) as Arc<dyn Clock>,
        Arc::new(FixedTimer::on(clock.clone())) as Arc<dyn Timer>,
    );
    let cancel = CancelToken::default();
    for name in names {
        block_on(store.save(name, &credentials(name), &cancel)).expect("a store that keeps");
    }
    secrets.loads.store(0, Ordering::SeqCst);

    let http = Arc::new(ScriptedTransport::new());
    let authorizer = Authorizer::new(
        http as Arc<dyn HttpTransport>,
        Arc::new(clock.clone()) as Arc<dyn Clock>,
        Arc::new(FixedTimer::on(clock.clone())) as Arc<dyn Timer>,
        Arc::new(FixedEntropy::repeating([7])),
    );
    let waiters = NoLegacyUrlWaiters;
    let lifecycle = CredentialLifecycle {
        authorizer: &authorizer,
        store: &store,
        waiters: &waiters,
        cancel: &cancel,
        budget: Duration::from_secs(5),
    };
    let mut servers: Vec<McpServer> = names.into_iter().map(server).collect();

    block_on(load_stored_credentials_for_health_snapshot(
        &mut servers,
        DiscoveryState::Idle,
        &ConnectionControl::default(),
        &clock,
        &lifecycle,
    ))
    .expect("a store that can be read");

    for (server, name) in servers.iter().zip(names) {
        assert_eq!(
            server.auth_credentials.as_ref().map(|held| held.access_token.expose()),
            Some(format!("access-{name}").as_str())
        );
    }
    assert_eq!(secrets.loads.load(Ordering::SeqCst), 1);
}
