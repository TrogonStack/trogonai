//! Packaged session-assignment-check against the shared worker mTLS fixture.

use super::*;

fn principal(kind: &str, id: &str) -> Value {
    json!({"kind": kind, "id": id})
}

fn source_body(grant_id: &str, caller: Value) -> Value {
    json!({
        "grant_id": grant_id,
        "caller": caller,
        "plan_digest": PLAN_DIGEST
    })
}

fn assignment_sources() -> (Value, Value, Value) {
    (
        source_body("grant-executor", principal("service", "executor")),
        source_body("grant-reader", principal("person", "reader")),
        source_body("grant-writer", principal("service", "writer")),
    )
}

fn assignment_check_stdin(tenant: &str, launch: &Value, primary: &Value) -> Vec<u8> {
    let (executor_source, reader_source, writer_source) = assignment_sources();
    serde_json::to_vec(&json!({
        "tenant": tenant,
        "namespace": "workspace",
        "session_id": "session",
        "launch": launch,
        "primary": primary,
        "executor": principal("service", "executor"),
        "outcome_writer": principal("service", "writer"),
        "sources": {
            "executor": executor_source,
            "reader": reader_source,
            "outcome_writer": writer_source
        }
    }))
    .expect("encode assignment-check stdin")
}

fn session_assignment_check(config: &NatsConfig, tenant: &str) -> Command {
    let mut command = gateway_command();
    command.arg("session-assignment-check");
    command.args(tls_identity_args(config, tenant));
    command
}

#[tokio::test]
async fn packaged_session_assignment_check_requires_five_live_grants_without_writes() {
    let (_cluster, tenant, admin_config, launch_config, primary_config, reader_config, source_config) =
        worker_reader_fixture().await;
    let account = tenant.as_str();
    let expires = expiry_ms().to_string();
    let (supervisor_key, confirmation_key) = distinct_public_keys();
    let launch = launch_body(&supervisor_key, &confirmation_key);
    let primary = primary_body();
    let assignment = assignment_check_stdin(account, &launch, &primary);
    let (executor_source, reader_source, writer_source) = assignment_sources();
    let forbidden = [
        PLAN_DIGEST,
        account,
        &supervisor_key,
        &confirmation_key,
        "grant-executor",
        "grant-reader",
        "grant-writer",
    ];
    let admin = connect_once(&admin_config, admin_config.auth.clone(), Duration::from_secs(5))
        .await
        .expect("admin reconnect");
    let js = async_nats::jetstream::new(admin);

    let missing = run(&mut session_assignment_check(&reader_config, account), &assignment).await;
    assert_failed_without_echo(&missing, &forbidden);
    assert_eq!(stream_messages(&js).await, 0);

    let approved_launch = run(
        session_approval(&launch_config, account, "launch").args(["approve", "--expires-at-ms", &expires]),
        &decision_stdin(account, json!({ "launch": launch.clone() })),
    )
    .await;
    assert!(approved_launch.status.success(), "launch owner must approve");
    let approved_primary = run(
        session_approval(&primary_config, account, "primary").args(["approve", "--expires-at-ms", &expires]),
        &decision_stdin(account, json!({ "primary": primary.clone() })),
    )
    .await;
    assert!(approved_primary.status.success(), "primary owner must approve");
    assert_eq!(stream_messages(&js).await, 2);

    let without_sources = run(&mut session_assignment_check(&reader_config, account), &assignment).await;
    assert_failed_without_echo(&without_sources, &forbidden);
    assert_eq!(stream_messages(&js).await, 2);

    let mut source_revision = None;
    for source in [&executor_source, &reader_source, &writer_source] {
        let approved = run(
            session_approval(&source_config, account, "source").args(["approve", "--expires-at-ms", &expires]),
            &decision_stdin(account, json!({ "source": source.clone() })),
        )
        .await;
        assert!(approved.status.success(), "source owner must approve");
        let receipt: Value = serde_json::from_slice(&approved.stdout).expect("source approve JSON");
        assert_eq!(receipt["action"], "approved");
        if source_revision.is_none() {
            source_revision = Some(receipt["revision"].as_u64().expect("source revision"));
        }
    }
    assert_eq!(stream_messages(&js).await, 5);

    let live = run(&mut session_assignment_check(&reader_config, account), &assignment).await;
    assert!(live.status.success(), "five exact live grants must succeed");
    assert!(live.stderr.is_empty(), "successful check writes JSON only on stdout");
    assert_json_only(&live.stdout, json!({"approvals": "live"}));
    assert_eq!(stream_messages(&js).await, 5);

    let revision = source_revision.expect("executor source revision").to_string();
    let revoked = run(
        session_approval(&source_config, account, "source").args(["revoke", "--revision", &revision]),
        &decision_stdin(account, json!({ "source": executor_source })),
    )
    .await;
    assert!(revoked.status.success(), "matching source revoke must succeed");
    assert_eq!(stream_messages(&js).await, 6);

    let withdrawn = run(&mut session_assignment_check(&reader_config, account), &assignment).await;
    assert_failed_without_echo(&withdrawn, &forbidden);
    assert_eq!(stream_messages(&js).await, 6);
}
