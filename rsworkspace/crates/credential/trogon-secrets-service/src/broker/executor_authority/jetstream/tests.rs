use std::time::{Duration, SystemTime};

use async_nats::jetstream::kv;
use nkeys::{KeyPair, XKey};
use trogon_decider_runtime::{Event, EventId, Headers, StreamWritePrecondition};
use trogon_nats::test_support::JetStreamTestServer;
use trogonai_base_proto::trogon::hierarchy::v1alpha1::NodeId;
use trogonai_connection_types_proto::trogonai::connections::types::v1alpha1::PrincipalId;
use trogonai_identity_proto::trogonai::projects::projects::v1alpha1::ProjectId;
use uuid::Uuid;

use super::super::ExecutorProjectScope;
use super::*;
use crate::broker::store::RESTORE_FENCE_BUCKET;
use crate::{RequesterXkey, TenantAccount};

#[tokio::test]
async fn executor_registration_authority_preserves_cas_scope_withdrawal_and_restore() {
    let history = JetStreamTestServer::start().await;
    let restore = JetStreamTestServer::start().await;
    let history_js = history.jetstream().await;
    let restore_js = restore.jetstream().await;
    let stream = "EXECUTOR_REGISTRATION";
    let snapshots = "EXECUTOR_REGISTRATION_SNAPSHOTS";

    let bucket = restore_js
        .create_key_value(kv::Config {
            bucket: RESTORE_FENCE_BUCKET.to_owned(),
            ..Default::default()
        })
        .await
        .expect("restore bucket");
    let restore_operator = RestoreFence::new(bucket);
    let epoch = restore_operator.advance().await.expect("initialize restore epoch");
    history_js
        .create_stream(executor_registration_stream_config(stream))
        .await
        .expect("protected history");
    history_js
        .create_key_value(kv::Config {
            bucket: snapshots.to_owned(),
            ..Default::default()
        })
        .await
        .expect("snapshot bucket");
    let owner = JetStreamExecutorRegistrationOwner::open(
        &history_js,
        stream,
        snapshots,
        RestoreFence::open(&restore_js).await.expect("open independent fence"),
    )
    .await
    .expect("open authority");

    let issued_at = SystemTime::now();
    let registration = AuthoritativeExecutorRegistration {
        tenant_id: NodeId {
            value: "tenant.one".to_owned(),
        },
        tenant_account: TenantAccount::parse(&KeyPair::new_account().public_key()).expect("tenant account"),
        principal_id: PrincipalId {
            value: "relay.*".to_owned(),
        },
        registration_revision: 1,
        recovery_fence: epoch,
        reply_xkey: RequesterXkey::parse(&XKey::new().public_key()).expect("reply key"),
        project_scope: ExecutorProjectScope::Only(vec![ProjectId {
            value: "project.one".to_owned(),
        }]),
        issued_at,
        expires_at: issued_at + Duration::from_secs(120),
    };
    let key = ExecutorRegistrationEvent::Issued(registration.clone()).key();
    let mut competitor = registration.clone();
    competitor.reply_xkey = RequesterXkey::parse(&XKey::new().public_key()).expect("other reply key");
    let (first, second) = tokio::join!(owner.issue(0, registration.clone()), owner.issue(0, competitor.clone()));
    assert_ne!(first.is_ok(), second.is_ok());
    let winner = if first.is_ok() { registration } else { competitor };
    assert_eq!(
        owner.current(key.clone()).await.expect("read registration"),
        Some(winner.clone())
    );

    let other = ExecutorRegistrationKey {
        tenant_id: NodeId {
            value: "other".to_owned(),
        },
        principal_id: key.principal_id.clone(),
    };
    assert_eq!(owner.current(other.clone()).await.expect("other tenant"), None);

    let mut next = winner.clone();
    let next_epoch = restore_operator.advance().await.expect("advance independent epoch");
    assert_eq!(
        owner.current(key.clone()).await,
        Err(ExecutorRegistrationOwnerError::Unavailable)
    );
    assert!(matches!(
        owner.withdraw(winner.registration_revision, winner.clone()).await,
        Err(ExecutorRegistrationStoreError::StaleFence)
    ));

    next.registration_revision += 1;
    next.recovery_fence = next_epoch;
    owner
        .issue(winner.registration_revision, next.clone())
        .await
        .expect("reissue after restore");
    assert_eq!(
        owner.current(key.clone()).await.expect("current epoch"),
        Some(next.clone())
    );
    owner
        .withdraw(next.registration_revision, next)
        .await
        .expect("withdraw exact registration");
    assert_eq!(owner.current(key).await.expect("withdrawn read"), None);

    let stream_id = stream_id(&other.tenant_id.value, &other.principal_id.value).expect("other stream");
    owner
        .history
        .0
        .append_stream(AppendStreamRequest {
            stream_id: &stream_id,
            stream_write_precondition: StreamWritePrecondition::NoStream,
            events: vec![Event {
                id: EventId::new(Uuid::now_v7()),
                r#type: "UnexpectedEvent".to_owned(),
                content: Vec::new(),
                headers: Headers::empty(),
            }],
        })
        .await
        .expect("append unsupported history");
    assert_eq!(
        owner.current(other).await,
        Err(ExecutorRegistrationOwnerError::Unavailable)
    );
}
