use trogon_nats::{NatsAuth, NatsTls};
use trogon_std::env::InMemoryEnv;

use super::*;

#[test]
fn both_connections_use_the_selected_endpoint_with_shared_tls_and_credentials() {
    let env = InMemoryEnv::new();
    env.set("NATS_URL", "nats://unused.example:4222");
    env.set("NATS_CREDS", "/example/worker.creds");
    for url in ["nats://broker.example:4222", "nats://host.example:4222"] {
        let config = nats_config(url, &env);
        assert_eq!(config.servers, [url]);
        assert!(matches!(config.tls, Ok(NatsTls::Enabled { .. })));
        assert!(matches!(config.auth, NatsAuth::Credentials(_)));
    }
    env.set("NATS_TLS_DISABLED", "true");
    assert!(matches!(
        nats_config("nats://127.0.0.1:4222", &env).tls,
        Ok(NatsTls::Disabled)
    ));
}
