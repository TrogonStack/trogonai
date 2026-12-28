use std::time::{Duration, SystemTime};

use serde_json::{Value, json};
use trogon_sandbox_client::BusMessage;
use trogon_sandbox_contract::{
    AccountLimits, ExtendLeaseTimeoutResponse, GetAccountLimitsResponse, GetLeaseUsageResponse, LeaseCreation,
    LeaseGranted, LeaseId, LeaseResponse, LeaseStatus, LeaseUsage, ListCapabilitiesResponse, ListLeasesResponse,
    ProviderKind, ReapLeasesResponse, ReapMode,
};
use trogon_sandbox_protocol::subjects;

use super::support::{call, call_with};
use crate::policy::Policy;
use crate::testing::{McpSession, Reply, ScriptedBus, TestResult, test_server};

fn granted() -> LeaseGranted {
    LeaseGranted {
        lease_id: LeaseId::new("lease-1"),
        provider: ProviderKind::Mock,
        sandbox_id: "sandbox-1".into(),
        evidence_subject: "sandbox.evidence.lease-1.>".into(),
        deadline: SystemTime::now() + Duration::from_secs(300),
        created: LeaseCreation::Created,
        capabilities: Vec::new(),
        entity_id: None,
        operation_id: None,
    }
}

fn usage() -> Result<LeaseUsage, Box<dyn std::error::Error>> {
    Ok(LeaseUsage {
        lease_id: LeaseId::new("l1"),
        tenant: "acme".parse()?,
        status: LeaseStatus::Running,
        created_at: SystemTime::UNIX_EPOCH,
        ended_at: None,
        last_activity_at: SystemTime::UNIX_EPOCH,
        commands_run: 3,
        command_output_bytes: 0,
        file_bytes_in: 0,
        file_bytes_out: 0,
        running_seconds: 0,
        paused_seconds: 0,
        suspended_seconds: 0,
        suspend_artifact_bytes: None,
        gauges: None,
    })
}

/// A capability listing with one live worker per provider, at the fewest fields the contract accepts.
fn live_workers(providers: &[&str]) -> Value {
    let profile = |provider: &&str| {
        json!({
            "provider": provider,
            "default_isolation_tier": "container",
            "supported_isolation_tiers": ["container"],
            "egress_enforcement": "none",
            "can_snapshot": false,
            "can_checkpoint_running": false,
            "can_restore": false,
            "supported_artifact_types": [],
            "supports_s3_volumes": false,
            "supports_fuse_mounts": false,
            "supports_port_preview": false,
            "supports_browser": false,
            "supported_volume_modes": [],
            "supports_warm_pool": false,
            "supports_named_tags": false,
            "supports_prewarm_per_tenant": false,
            "cold_start_p50_ms": 0,
            "cold_restore_p50_ms": 0,
        })
    };
    json!({"profiles": providers.iter().map(profile).collect::<Vec<_>>()})
}

#[tokio::test]
async fn an_image_alone_leases_on_a_live_provider_for_the_server_tenant() -> TestResult {
    let outcome = call_with(
        Policy::default(),
        "sandbox_lease",
        json!({"image": "python:3-slim"}),
        vec![
            Reply::json(&live_workers(&["mock", "local_docker", "mock"]))?,
            Reply::json(&LeaseResponse::Granted(granted()))?,
        ],
    )
    .await?;
    assert!(!outcome.is_error(), "{}", outcome.text()?);
    let [listing, lease] = outcome.sent.as_slice() else {
        return Err("expected a capability listing and a lease request".into());
    };
    assert_eq!(listing.subject, subjects::CAPABILITY_LIST_REQUEST);
    assert_eq!(lease.subject, subjects::LEASE_REQUEST);
    let request = lease.json()?;
    assert_eq!(request["tenant"], json!("acme"));
    assert_eq!(request["provider_pref"], json!(["mock", "local_docker"]));
    assert_eq!(request["ttl_seconds"], json!(600));
    assert_eq!(request["spec"]["cpu_seconds"], json!(300));
    assert_eq!(request["spec"]["memory_mib"], json!(512));
    assert_eq!(request["spec"]["workspace"], json!({"empty": {}}));
    assert_eq!(request["spec"]["image"]["reference"]["repository"], json!("python"));
    assert!(
        request["idempotency_key"]
            .as_str()
            .is_some_and(|key| key.starts_with("mcp-"))
    );
    assert!(outcome.text()?.contains("lease-1"));
    Ok(())
}

#[tokio::test]
async fn named_providers_skip_the_capability_listing_and_another_tenant_is_refused() -> TestResult {
    let args = json!({"image": "alpine", "provider_pref": ["docker"], "tenant": "someone-else"});
    let rejected = call("sandbox_lease", args, &LeaseResponse::Granted(granted())).await?;
    assert!(rejected.is_error());
    assert!(rejected.sent.is_empty());

    assert!(rejected.text()?.contains("acme"));

    let args = json!({"image": "alpine", "provider_pref": ["docker"], "tenant": "acme", "idempotency_key": "k-1"});
    let outcome = call("sandbox_lease", args, &LeaseResponse::Granted(granted())).await?;
    assert!(!outcome.is_error(), "{}", outcome.text()?);
    let [lease] = outcome.sent.as_slice() else {
        return Err("expected one request".into());
    };
    assert_eq!(lease.json()?["provider_pref"], json!(["local_docker"]));
    assert_eq!(lease.json()?["idempotency_key"], json!("k-1"));
    Ok(())
}

#[tokio::test]
async fn a_lease_without_a_live_provider_is_refused_with_the_way_out() -> TestResult {
    let outcome = call_with(
        Policy::default(),
        "sandbox_lease",
        json!({"image": "alpine"}),
        vec![Reply::json(&live_workers(&[]))?],
    )
    .await?;
    assert!(outcome.is_error());
    assert!(outcome.text()?.contains("provider_pref"));
    assert_eq!(outcome.sent.len(), 1);
    Ok(())
}

#[tokio::test]
async fn celesto_is_a_default_only_when_nothing_else_is_live() -> TestResult {
    for (live, expected) in [
        (vec!["celesto", "local_docker"], json!(["local_docker"])),
        (vec!["virtax", "local_docker"], json!(["local_docker"])),
        (vec!["wasmkernel", "local_docker"], json!(["local_docker"])),
        (vec!["celesto"], json!(["celesto"])),
    ] {
        let outcome = call_with(
            Policy::default(),
            "sandbox_lease",
            json!({"image": "alpine"}),
            vec![
                Reply::json(&live_workers(&live))?,
                Reply::json(&LeaseResponse::Granted(granted()))?,
            ],
        )
        .await?;
        assert!(!outcome.is_error(), "{}", outcome.text()?);
        let lease = outcome.sent.get(1).ok_or("no lease request")?;
        assert_eq!(lease.json()?["provider_pref"], expected);
    }
    Ok(())
}

#[tokio::test]
async fn wasmkernel_is_leased_only_when_named() -> TestResult {
    let implicit = call(
        "sandbox_lease",
        json!({"image":"alpine"}),
        &live_workers(&["wasmkernel"]),
    )
    .await?;
    assert!(implicit.is_error());
    assert!(implicit.text()?.contains("provider_pref"));

    let args = json!({"image":"alpine", "provider_pref":["wasmkernel"]});
    let explicit = call("sandbox_lease", args, &LeaseResponse::Granted(granted())).await?;
    assert!(!explicit.is_error(), "{}", explicit.text()?);
    let [lease] = explicit.sent.as_slice() else {
        return Err("expected one explicit lease".into());
    };
    assert_eq!(lease.json()?["provider_pref"], json!(["wasmkernel"]));
    Ok(())
}

#[tokio::test]
async fn virtax_requires_an_explicit_isolated_lease() -> TestResult {
    let implicit = call("sandbox_lease", json!({"image":"alpine"}), &live_workers(&["virtax"])).await?;
    assert!(implicit.is_error());
    assert!(implicit.text()?.contains("provider_pref"));

    let args = json!({"image":"alpine", "provider_pref":["virtax"]});
    let explicit = call("sandbox_lease", args, &LeaseResponse::Granted(granted())).await?;
    assert!(!explicit.is_error(), "{}", explicit.text()?);
    let [lease] = explicit.sent.as_slice() else {
        return Err("expected one explicit lease".into());
    };
    assert_eq!(lease.json()?["provider_pref"], json!(["virtax"]));
    assert_eq!(lease.json()?["spec"]["network_policy"], json!("deny_all"));
    assert_eq!(lease.timeout, Duration::from_secs(600));

    let networked = call(
        "sandbox_lease",
        json!({
            "image":"alpine", "provider_pref":["virtax"],
            "spec":{"network_policy":"allow_all"}, "native":{"virtax":{"profile":"ci"}}
        }),
        &LeaseResponse::Granted(granted()),
    )
    .await?;
    assert!(!networked.is_error(), "{}", networked.text()?);
    let [request] = networked.sent.as_slice() else {
        return Err("expected a profiled lease".into());
    };
    assert_eq!(request.json()?["native"]["virtax"]["profile"], "ci");
    assert_eq!(request.json()?["spec"]["network_policy"], "allow_all");

    for invalid in [
        json!({"image":"alpine", "provider_pref":["virtax","mock"]}),
        json!({"image":"alpine", "provider_pref":["virtax"], "spec":{"network_policy":"allow_all"}}),
    ] {
        let outcome = call("sandbox_lease", invalid, &LeaseResponse::Granted(granted())).await?;
        assert!(outcome.is_error());
        assert!(outcome.sent.is_empty());
    }
    Ok(())
}

#[tokio::test]
async fn an_invalid_request_is_refused_before_the_broker_is_asked_for_providers() -> TestResult {
    let outcome = call("sandbox_lease", json!({"ttl_seconds": 60}), &live_workers(&[])).await?;
    assert!(outcome.is_error());
    assert!(outcome.text()?.contains("image"), "{}", outcome.text()?);
    assert!(outcome.sent.is_empty());
    Ok(())
}

#[tokio::test]
async fn only_a_darwin_guest_target_gets_the_cold_boot_budget_for_mock() -> TestResult {
    for (platform, seconds) in [
        (json!({}), 30),
        (json!({"guest":{"os":"linux","architecture":"arm64"}}), 30),
        (
            json!({"guest":{"os":"darwin","architecture":"arm64","execution_mode":"native"}}),
            600,
        ),
    ] {
        let args = json!({"image": "alpine", "provider_pref": ["mock"], "spec": {"platform": platform}});
        let outcome = call("sandbox_lease", args, &LeaseResponse::Granted(granted())).await?;
        assert!(!outcome.is_error(), "{}", outcome.text()?);
        assert_eq!(
            outcome.sent.first().ok_or("missing request")?.timeout,
            Duration::from_secs(seconds)
        );
    }
    Ok(())
}

#[tokio::test]
async fn a_malformed_lease_request_never_reaches_the_bus() -> TestResult {
    for args in [
        json!({"image": "alpine", "provider_pref": ["mock"], "ttl_seconds": "soon"}),
        json!({"provider_pref": ["mock"]}),
        json!({"image": "alpine", "provider_pref": ["oci"]}),
    ] {
        let outcome = call("sandbox_lease", args, &LeaseResponse::Granted(granted())).await?;
        assert!(outcome.is_error());
        assert!(outcome.sent.is_empty());
    }
    Ok(())
}

#[tokio::test]
async fn the_published_schema_is_the_accepted_shape() -> TestResult {
    let session = McpSession::start(test_server(ScriptedBus::silent(), Policy::default())?).await?;
    let tools = session.tools().await?;
    session.finish().await?;
    let lease = tools
        .iter()
        .find(|tool| tool.name == "sandbox_lease")
        .ok_or("sandbox_lease is not listed")?;
    let schema = Value::Object(lease.input_schema.as_ref().clone());
    let properties = schema["properties"]
        .as_object()
        .ok_or("the schema lists no properties")?;
    for field in [
        "image",
        "provider_pref",
        "ttl_seconds",
        "cpu_seconds",
        "memory_mib",
        "spec",
    ] {
        assert!(properties.contains_key(field), "no {field} in {schema}");
    }
    assert!(properties.contains_key("tenant"), "{schema}");
    assert_eq!(schema["additionalProperties"], json!(false), "{schema}");
    assert!(
        schema.get("required").is_none_or(|required| required == &json!([])),
        "{schema}"
    );
    let minimal = json!({"image": "alpine", "provider_pref": ["mock"]});
    let outcome = call("sandbox_lease", minimal, &LeaseResponse::Granted(granted())).await?;
    assert!(!outcome.is_error(), "{}", outcome.text()?);
    Ok(())
}

#[tokio::test]
async fn a_cancel_is_acknowledged_even_when_nobody_answers() -> TestResult {
    let outcome = call_with(
        Policy::default(),
        "sandbox_cancel",
        json!({"lease_id": "l1"}),
        vec![Reply::Timeout],
    )
    .await?;
    assert!(!outcome.is_error());
    let sent = outcome.sent.first().ok_or("nothing was sent")?;
    assert_eq!(sent.subject, subjects::lease_cancel(&LeaseId::new("l1")));
    Ok(())
}

async fn wait_released(items: Vec<BusMessage>, seconds: u32) -> Result<(bool, String), Box<dyn std::error::Error>> {
    let bus = ScriptedBus::silent().with_subscribe_items(items);
    let session = McpSession::start(test_server(bus, Policy::default())?).await?;
    let result = session
        .call(
            "sandbox_wait_released",
            json!({"lease_id": "l1", "timeout_seconds": seconds}),
        )
        .await?;
    session.finish().await?;
    Ok((
        result.is_error == Some(true),
        crate::testing::call_result_text(&result)?,
    ))
}

#[tokio::test]
async fn wait_released_reports_why_the_lease_ended() -> TestResult {
    let released = json!({"lease_id": "l1", "tenant": "acme", "reason": "expired"});
    let message = BusMessage {
        subject: subjects::lease_released(&LeaseId::new("l1")),
        payload: serde_json::to_vec(&released)?.into(),
    };
    let (is_error, text) = wait_released(vec![message], 5).await?;
    assert!(!is_error);
    assert!(text.contains("expired"), "{text}");
    Ok(())
}

#[tokio::test]
async fn wait_released_fails_when_nothing_is_announced() -> TestResult {
    let (is_error, _) = wait_released(Vec::new(), 0).await?;
    assert!(is_error);
    Ok(())
}

#[tokio::test]
async fn listing_leases_sends_the_filters_for_the_tenant() -> TestResult {
    let reply = ListLeasesResponse {
        leases: Vec::new(),
        next_cursor: None,
        denied: None,
    };
    let args = json!({"status_filter": "running", "limit": 5, "tags": {"team": "a"}});
    let outcome = call("sandbox_list_leases", args, &reply).await?;
    assert!(!outcome.is_error());
    let body = outcome.sent.first().ok_or("nothing was sent")?.json()?;
    assert_eq!(
        (body["tenant"].clone(), body["limit"].clone()),
        (json!("acme"), json!(5))
    );
    assert_eq!(body["tags"]["team"], json!("a"));
    Ok(())
}

#[tokio::test]
async fn listing_leases_rejects_an_unknown_status() -> TestResult {
    let reply = ListLeasesResponse {
        leases: Vec::new(),
        next_cursor: None,
        denied: None,
    };
    let outcome = call("sandbox_list_leases", json!({"status_filter": "bogus"}), &reply).await?;
    assert!(outcome.is_error());
    assert!(outcome.sent.is_empty());
    Ok(())
}

#[tokio::test]
async fn reaping_needs_a_filter() -> TestResult {
    let reply = ReapLeasesResponse::Reaped {
        dry_run: ReapMode::DryRun,
        matched: Vec::new(),
        released: Vec::new(),
        failed: Vec::new(),
    };
    let none = call("sandbox_reap_leases", json!({}), &reply).await?;
    assert!(none.is_error());
    assert!(none.sent.is_empty());

    let dry = call(
        "sandbox_reap_leases",
        json!({"older_than_seconds": 60, "dry_run": true}),
        &reply,
    )
    .await?;
    assert!(!dry.is_error());
    let body = dry.sent.first().ok_or("nothing was sent")?.json()?;
    assert_eq!(body["dry_run"], json!(true));
    Ok(())
}

#[tokio::test]
async fn capabilities_can_be_filtered_by_provider() -> TestResult {
    let reply = ListCapabilitiesResponse { profiles: Vec::new() };
    let all = call("sandbox_list_capabilities", json!({"provider": null}), &reply).await?;
    assert!(!all.is_error());
    let mock = call("sandbox_list_capabilities", json!({"provider": "mock"}), &reply).await?;
    assert_eq!(
        mock.sent
            .first()
            .map(|s| s.json())
            .transpose()?
            .map(|b| b["provider"].clone()),
        Some(json!("mock"))
    );
    let bad = call("sandbox_list_capabilities", json!({"provider": "nowhere"}), &reply).await?;
    assert!(bad.is_error());
    assert!(bad.sent.is_empty());
    Ok(())
}

#[tokio::test]
async fn extending_a_timeout_returns_the_new_deadline() -> TestResult {
    let reply = ExtendLeaseTimeoutResponse::Extended {
        new_deadline: SystemTime::UNIX_EPOCH + Duration::from_secs(9),
    };
    let outcome = call(
        "sandbox_extend_timeout",
        json!({"lease_id": "l1", "additional_seconds": 30}),
        &reply,
    )
    .await?;
    assert!(!outcome.is_error());
    let body = outcome.sent.first().ok_or("nothing was sent")?.json()?;
    assert_eq!(body["additional_seconds"], json!(30));
    assert!(outcome.text()?.contains("new_deadline"));
    Ok(())
}

#[tokio::test]
async fn usage_and_limits_are_read_for_the_tenant() -> TestResult {
    let used = call(
        "sandbox_usage",
        json!({"lease_id": "l1"}),
        &GetLeaseUsageResponse::Usage { usage: usage()? },
    )
    .await?;
    assert!(!used.is_error());
    assert!(used.text()?.contains("commands_run"));

    let limits = AccountLimits {
        active_leases: 1,
        max_active_leases: 5,
        cpu_seconds_used: 0,
        cpu_seconds_cap: 0,
        wall_seconds_used: 0,
        wall_seconds_cap: 0,
        max_cpu_seconds_per_request: 0,
        max_memory_mib_per_request: 0,
        per_tag: None,
    };
    let reply = GetAccountLimitsResponse::Limits { limits };
    let outcome = call("sandbox_limits", json!({}), &reply).await?;
    assert!(!outcome.is_error());
    assert_eq!(
        outcome
            .sent
            .first()
            .map(|s| s.json())
            .transpose()?
            .map(|b| b["tenant"].clone()),
        Some(Value::from("acme"))
    );
    Ok(())
}
