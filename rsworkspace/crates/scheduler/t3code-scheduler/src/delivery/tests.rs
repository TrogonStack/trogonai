#![allow(clippy::unwrap_used)]

use async_nats::jetstream::stream;
use trogon_decider_runtime::{CommandPrincipal, PrincipalId, PrincipalKind};
use trogon_nats::test_support::JetStreamTestServer;
use trogon_scheduler::command_host::SubjectAccess;
use trogon_scheduler::commands::domain::{DeliveryRoute, SamplingSubject};

use super::{authorize, provision};
use crate::constants::{DELIVERY_FILTER, DELIVERY_STREAM};

#[tokio::test]
async fn provisioning_rejects_a_delivery_stream_without_publish_acknowledgements() {
    let server = JetStreamTestServer::start().await;
    let js = server.jetstream().await;
    js.create_stream(stream::Config {
        name: DELIVERY_STREAM.to_owned(),
        subjects: vec![DELIVERY_FILTER.to_owned()],
        storage: stream::StorageType::File,
        retention: stream::RetentionPolicy::Limits,
        allow_message_ttl: true,
        no_ack: true,
        ..Default::default()
    })
    .await
    .unwrap();

    let error = provision(&js).await.unwrap_err();
    assert!(error.to_string().contains("publish acknowledgements"));
}

#[test]
fn delivery_is_limited_to_one_task_token_under_the_callers_identity() {
    let owner = CommandPrincipal::new(PrincipalKind::Service, PrincipalId::new("west").unwrap());
    let allowed = |target| authorize(&owner, SubjectAccess::Deliver(&DeliveryRoute::new(target).unwrap()));
    assert!(allowed("t3code.due.v1.service.west.task1"));
    assert!(!allowed("t3code.due.v1.service.east.task1"));
    assert!(!allowed("t3code.due.v1.agent.west.task1"));
    assert!(!allowed("t3code.due.v1.service.west.task1.extra"));
    let source = SamplingSubject::new("t3code.due.v1.service.west.task1").unwrap();
    assert!(!authorize(&owner, SubjectAccess::Sample(&source)));
}
