use super::*;
use crate::authorizer::{AuthorizationRequest, Decision, Grant, GrantSet};
use crate::subjects::{AdapterMethod, BlockKey, HostAlias, SubjectTarget};
use trogon_identity_types::SubjectPrincipal;

fn settings() -> Settings {
    Settings {
        host_alias: HostAlias::new("host-a").expect("host"),
        rex_socket: "/tmp/rex.sock".into(),
        nats: trogon_nats::NatsConfig::from_env(&trogon_std::env::InMemoryEnv::new()),
        grants: GrantSet::default(),
    }
}

#[test]
fn startup_uses_the_configured_grants() {
    let caller = SubjectPrincipal::from_tokens("agent", "build-agent").expect("principal");
    let target = SubjectTarget::Block(BlockKey::new("018f4f2e-6e7a-7f20-a5a1-9db7f0d1b2c3").expect("block"));
    let mut settings = settings();
    settings.grants = GrantSet::new(vec![Grant::new(
        caller.clone(),
        AdapterMethod::SendInput,
        target.clone(),
    )]);

    let authorizer = authorizer_from_settings(&settings);
    let request = AuthorizationRequest {
        principal: &caller,
        method: AdapterMethod::SendInput,
        target: &target,
    };
    assert_eq!(authorizer.decide(request), Decision::Allow);
}
