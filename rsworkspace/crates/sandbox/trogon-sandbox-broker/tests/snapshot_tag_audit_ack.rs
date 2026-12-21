//! The JetStream snapshot tag auditor reports an audit record as emitted only once a stream has stored it.

use std::str::FromStr;
use std::time::SystemTime;

use trogon_nats::test_support::JetStreamTestServer;
use trogon_sandbox_broker::snapshot_tag::{JetStreamSnapshotTagAuditor, SnapshotTagAuditor};
use trogon_sandbox_contract::{
    Digest, ServiceAccountId, SnapshotTag, SnapshotTagAuditEvent, SnapshotTagName, TenantId,
};

type TestResult = Result<(), Box<dyn std::error::Error>>;

fn cleared() -> Result<SnapshotTagAuditEvent, Box<dyn std::error::Error>> {
    Ok(SnapshotTagAuditEvent::Cleared {
        tag: SnapshotTag {
            tenant: TenantId::new("tenant-a")?,
            name: SnapshotTagName::new("prod")?,
        },
        prev: Digest::from_str("sha256:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa")?,
        by: ServiceAccountId::new("operator"),
        at: SystemTime::now(),
    })
}

#[tokio::test]
async fn an_audit_record_no_stream_stores_is_reported_as_failed() -> TestResult {
    let server = JetStreamTestServer::start().await;
    let js = server.jetstream().await;
    let auditor = JetStreamSnapshotTagAuditor::new(js.clone(), 1).await?;
    let mut streams = js.stream_names();
    let name = futures::StreamExt::next(&mut streams)
        .await
        .ok_or("no audit stream")??;
    js.delete_stream(&name).await?;

    assert!(auditor.emit(cleared()?).await.is_err());
    Ok(())
}

#[tokio::test]
async fn an_emitted_audit_record_is_already_stored() -> TestResult {
    let server = JetStreamTestServer::start().await;
    let js = server.jetstream().await;
    let auditor = JetStreamSnapshotTagAuditor::new(js.clone(), 1).await?;
    auditor.emit(cleared()?).await?;

    let mut streams = js.stream_names();
    let name = futures::StreamExt::next(&mut streams)
        .await
        .ok_or("no audit stream")??;
    assert_eq!(js.get_stream(&name).await?.info().await?.state.messages, 1);
    Ok(())
}
