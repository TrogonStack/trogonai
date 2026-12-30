mod live_lease_tests;

use nkeys::{KeyPair, XKey};
use tokio_util::sync::CancellationToken;
use trogon_credential_domain::RuntimeServiceId;
use trogon_nats::{Location, NatsAuth, NatsConfig};
use trogon_secrets_client::{
    RuntimeService, ServiceXkey, SessionLeaseClientConfig, SessionLeasePermission, TenantAccount,
};

use super::MonitoredSessionWriter;

#[tokio::test]
async fn cancelled_one_shot_never_confirms_delivery() {
    let monitor = NatsConfig::new(
        vec!["tls://127.0.0.1:1".to_owned()],
        NatsAuth::Credentials(Location::parse("/example/session-monitor.creds").unwrap()),
    );
    let lease = SessionLeaseClientConfig::new(
        TenantAccount::parse(&KeyPair::new_account().public_key()).unwrap(),
        RuntimeService::new(&RuntimeServiceId::new("supervisor").unwrap()).unwrap(),
        SessionLeasePermission::Writer,
        ServiceXkey::from_public_key(&XKey::new().public_key()).unwrap(),
    );
    let shutdown = CancellationToken::new();
    shutdown.cancel();
    let outcome = MonitoredSessionWriter::run_until_shutdown(&monitor, &monitor, lease, shutdown, |_| async {
        Ok("unexpected completion")
    })
    .await
    .expect("cancelled startup");
    assert!(outcome.is_none());
}
