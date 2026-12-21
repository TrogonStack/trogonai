use super::*;
use crate::authorizer::{AuthorizationRequest, Decision, Grant, GrantSet};
use crate::subjects::{AdapterMethod, BlockKey, HostAlias, SubjectTarget};
use std::future::ready;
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

#[tokio::test(start_paused = true)]
async fn round3_discovery_retries_after_retiring_partial_registrations() {
    let mut discovery = Discovery {
        service: Some(0),
        started: true,
    };
    let mut attempts = 0;
    let mut retired = Vec::new();
    let mut flushes = 0;
    let start = tokio::time::Instant::now();
    discovery
        .install(
            || {
                attempts += 1;
                ready(Ok(attempts))
            },
            || {
                flushes += 1;
                ready(match flushes {
                    1 => Err(AdapterError::NatsFlush("flush failed".to_owned())),
                    2 => Err(AdapterError::ServiceRegistrationTimeout),
                    _ => Ok(()),
                })
            },
            |service| {
                retired.push(service);
                ready(Ok(()))
            },
        )
        .await
        .expect("replacement recovers");
    assert_eq!(retired, [Some(0), Some(1), Some(2)]);
    assert_eq!(discovery.service, Some(3));
    assert!(start.elapsed() >= REBUILD_RETRY_INITIAL * 3);
}

#[tokio::test(start_paused = true)]
async fn round3_shutdown_during_discovery_backoff_preserves_startup_state() {
    let mut discovery = Discovery::<()>::new();
    let result = discovery
        .install(
            || ready(Err(AdapterError::ServiceRegistrationTimeout)),
            || ready(Ok(())),
            |_| ready(Ok(())),
        )
        .await;
    assert!(matches!(result, Err(AdapterError::ServiceRegistrationTimeout)));
    assert!(!discovery.started);
    discovery
        .install(|| ready(Ok(())), || ready(Ok(())), |_| ready(Ok(())))
        .await
        .expect("initial registration");
    let mut attempts = 0;
    let interrupted = timeout(
        REBUILD_RETRY_INITIAL / 2,
        discovery.install(
            || {
                attempts += 1;
                ready(Err(AdapterError::ServiceRegistrationTimeout))
            },
            || ready(Ok(())),
            |_| ready(Ok(())),
        ),
    )
    .await;
    assert!(interrupted.is_err());
    assert_eq!(attempts, 1);
    assert!(discovery.service.is_none());
    assert!(discovery.started, "shutdown must still announce adapter.stopping");
}

#[tokio::test]
async fn round3_anonymous_client_is_refused_before_dialing() {
    let mut unconfigured = settings();
    unconfigured.nats = trogon_nats::NatsConfig::from_url("unsupported://localhost");
    assert!(matches!(
        Adapter::connect(unconfigured).await,
        Err(AdapterError::AuthenticationRequired)
    ));
}
