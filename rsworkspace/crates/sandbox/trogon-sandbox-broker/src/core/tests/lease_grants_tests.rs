use std::io;

use trogon_sandbox_contract::{DomainPattern, DomainRule, DomainRuleAction, NetworkPolicy, OpaqueTunnelPolicy};

use super::*;

/// The formatted log lines written while it is the default subscriber.
#[derive(Clone, Default)]
struct Logs(Arc<std::sync::Mutex<Vec<u8>>>);

impl Logs {
    fn text(&self) -> String {
        String::from_utf8_lossy(&self.0.lock().unwrap_or_else(|poisoned| poisoned.into_inner())).into_owned()
    }

    fn capture(&self) -> tracing::subscriber::DefaultGuard {
        let logs = self.clone();
        let subscriber = tracing_subscriber::fmt()
            .with_writer(move || logs.clone())
            .with_ansi(false)
            .finish();
        tracing::subscriber::set_default(subscriber)
    }

    /// The `effective grants` lines logged for `lease_id`.
    fn grants_of(&self, lease_id: &LeaseId) -> Vec<String> {
        self.text()
            .lines()
            .filter(|line| line.contains("effective grants") && line.contains(&lease_id.to_string()))
            .map(str::to_string)
            .collect()
    }
}

impl io::Write for Logs {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        self.0
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .extend_from_slice(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

fn pass_through(domain: &str) -> anyhow::Result<NetworkPolicy> {
    Ok(NetworkPolicy::UserDefined {
        rules: vec![DomainRule {
            domain: DomainPattern::new(domain)?,
            action: DomainRuleAction::PassThrough,
        }],
        allow_ranges: vec![],
        deny_ranges: vec![],
        denied_domains: vec![],
        opaque_tunnels: OpaqueTunnelPolicy::Refuse,
        request_rules: vec![],
    })
}

#[tokio::test]
async fn a_created_lease_logs_its_grants_once() -> TestResult {
    let logs = Logs::default();
    let _capture = logs.capture();
    let core = make_core(mock_provider_response()?)?;
    let request = make_network_policy_request(pass_through("api.example.com")?)?;

    let LeaseResponse::Granted(granted) = core.handle_lease_request(request.clone()).await else {
        return Err("the lease is granted".into());
    };
    let lines = logs.grants_of(&granted.lease_id);
    assert_eq!(lines.len(), 1, "{lines:?}");
    assert!(
        lines[0].contains("network: api.example.com passes through uninspected"),
        "{lines:?}"
    );

    let repeat = core.handle_lease_request(request).await;
    assert!(matches!(repeat, LeaseResponse::Granted(_)), "{repeat:?}");
    assert_eq!(
        logs.grants_of(&granted.lease_id).len(),
        1,
        "a repeat answered from the earlier grant logs nothing"
    );
    Ok(())
}

#[tokio::test]
async fn a_lease_the_reconciler_redrives_logs_its_grants_when_it_commits() -> TestResult {
    let logs = Logs::default();
    let _capture = logs.capture();
    let (mut core, _bus, _drive, request) = native_failure_fixture(None).await?;
    core.bus = Arc::new(LostReplyWorkerBus {
        launched: Default::default(),
        sends: AtomicU32::new(0),
        lose_first_reply: true.into(),
    });
    core.config.provider_dispatch_timeout = Duration::ZERO;

    let first = core.handle_lease_request(request).await;
    assert!(matches!(first, LeaseResponse::Denied(_)), "{first:?}");
    let pending = core.active_leases.all().await?.pop().ok_or("no lease record")?;
    assert!(
        logs.grants_of(&pending.lease_id).is_empty(),
        "nothing is logged before it commits"
    );

    core.reconcile_expired_leases().await;
    let lines = logs.grants_of(&pending.lease_id);
    assert_eq!(lines.len(), 1, "{}", logs.text());
    Ok(())
}

#[tokio::test]
async fn a_network_policy_update_logs_the_new_network_grants() -> TestResult {
    let logs = Logs::default();
    let _capture = logs.capture();
    let tenant = TenantId::new("test-tenant")?;
    let lease_id = LeaseId::new("lease-under-test");
    let core = make_core_with_bus(Arc::new(CapturingBus::new(network_policy_applied_response()?)))?;
    core.active_leases
        .put(&running_source_record(&tenant, &lease_id)?)
        .await?;

    let response = core
        .handle_network_policy_update(make_network_policy_update_request(&lease_id, pass_through("pypi.org")?))
        .await;
    assert!(matches!(response, NetworkPolicyUpdateResponse::Applied), "{response:?}");
    let lines = logs.grants_of(&lease_id);
    assert_eq!(lines.len(), 1, "{}", logs.text());
    assert!(
        lines[0].contains("network: pypi.org passes through uninspected"),
        "{lines:?}"
    );
    Ok(())
}
