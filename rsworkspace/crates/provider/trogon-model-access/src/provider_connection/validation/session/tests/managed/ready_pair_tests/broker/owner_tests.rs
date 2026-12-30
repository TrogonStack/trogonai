//! Broker permission probes for the least-privilege Session RPC owner identity.

use std::time::Duration;

use async_nats::ServerError;
use futures_util::StreamExt as _;
use nkeys::KeyPair;
use tokio::sync::mpsc::{self, Receiver};
use trogon_nats::{NKeySeed, NatsAuth, NatsTls};

use super::{Broker, READY_PERSON};

const PROBE_TIMEOUT: Duration = Duration::from_secs(2);

async fn client_with_errors(broker: &Broker, key: &KeyPair) -> (async_nats::Client, Receiver<ServerError>) {
    let seed = NKeySeed::parse(&key.seed().expect("test identity")).expect("test identity");
    let (send, errors) = mpsc::channel(8);
    let client = broker
        .server
        .connect_options(NatsAuth::NKey(seed))
        .await
        .expect("TLS setup")
        .event_callback(move |event| {
            let send = send.clone();
            async move {
                if let async_nats::Event::ServerError(error) = event {
                    let _ = send.try_send(error);
                }
            }
        })
        .connect(broker.server.address())
        .await
        .expect("TLS connect");
    assert!(client.server_info().tls_required);
    (client, errors)
}

async fn denied_publish(client: &async_nats::Client, errors: &mut Receiver<ServerError>, subject: &str) {
    client
        .publish(subject.to_owned(), vec![1].into())
        .await
        .expect("local publish");
    client.flush().await.expect("flush");
    let error = tokio::time::timeout(PROBE_TIMEOUT, errors.recv())
        .await
        .expect("publish denial")
        .expect("broker denial");
    assert_eq!(
        error,
        ServerError::Other(format!("Permissions Violation for Publish to {subject:?}"))
    );
}

async fn denied_subscription(client: &async_nats::Client, errors: &mut Receiver<ServerError>, subject: &str) {
    let _subscription = client.subscribe(subject.to_owned()).await.expect("local subscribe");
    client.flush().await.expect("flush");
    let error = tokio::time::timeout(PROBE_TIMEOUT, errors.recv())
        .await
        .expect("subscribe denial")
        .expect("broker denial");
    assert_eq!(
        error,
        ServerError::Other(format!("Permissions Violation for Subscription to {subject:?}"))
    );
}

async fn allowed(client: &async_nats::Client, errors: &mut Receiver<ServerError>) {
    client.flush().await.expect("flush");
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert!(errors.try_recv().is_err(), "expected an authorized operation");
}

#[tokio::test]
async fn owner_config_serves_ready_person_and_denies_storage_and_cross_principal_use() {
    let broker = Broker::start().await;
    let config = broker.owner_config();
    assert_eq!(config.servers, vec![broker.server.address().to_owned()]);
    assert!(matches!(
        config.tls,
        Ok(NatsTls::Enabled {
            ca: Some(_),
            client_cert: None,
        })
    ));
    assert!(matches!(config.auth, NatsAuth::NKey(_)));
    assert_ne!(broker.owner.public_key(), broker.service.public_key());

    let tenant = &broker.account_id;
    let other = KeyPair::new_account().public_key();
    let turn = format!("{tenant}.model_access.v1.{READY_PERSON}.ProviderSessionService.RunSessionTurn");
    let inbox = format!("_INBOX.{tenant}.{READY_PERSON}.connection.owner-probe");
    let other_turn = format!("{tenant}.model_access.v1.person.other.ProviderSessionService.RunSessionTurn");
    let other_inbox = format!("_INBOX.{tenant}.person.other.connection.owner-probe");

    let (owner, mut errors) = client_with_errors(&broker, &broker.owner).await;
    let service = broker.service().await;

    let mut requests = owner.subscribe(turn.clone()).await.expect("Ready turn subscribe");
    let discovery = owner
        .subscribe("$SRV.PING.ProviderSessionService")
        .await
        .expect("micro discovery subscribe");
    allowed(&owner, &mut errors).await;

    let mut replies = service.subscribe(inbox.clone()).await.expect("Ready inbox");
    service
        .publish_with_reply(turn.clone(), inbox.clone(), vec![3].into())
        .await
        .expect("request");
    let request = tokio::time::timeout(PROBE_TIMEOUT, requests.next())
        .await
        .expect("Ready turn delivery")
        .expect("Ready turn message");
    assert_eq!(request.payload.as_ref(), &[3]);
    owner
        .publish(request.reply.expect("reply subject"), vec![7].into())
        .await
        .expect("Ready reply");
    let reply = tokio::time::timeout(PROBE_TIMEOUT, replies.next())
        .await
        .expect("Ready reply delivery")
        .expect("Ready reply message");
    assert_eq!(reply.payload.as_ref(), &[7]);
    allowed(&owner, &mut errors).await;

    denied_subscription(&owner, &mut errors, &other_turn).await;
    denied_subscription(&owner, &mut errors, &turn.replace(tenant, &other)).await;
    denied_publish(&owner, &mut errors, &inbox.replace(tenant, &other)).await;
    denied_publish(&owner, &mut errors, &other_inbox).await;
    denied_publish(&owner, &mut errors, "$KV.TEAM_SESSIONS.owner-probe").await;
    denied_publish(&owner, &mut errors, "$KV.TEAM_SESSION_ASSIGNMENTS.owner-probe").await;

    drop(discovery);
    drop(requests);
    drop(replies);
    drop(owner);
    drop(service);
    drop(broker);
}

#[tokio::test]
async fn worker_acp_grants_confine_prompts_and_deny_response_forgery_over_tls() {
    let broker = Broker::start().await;
    for (caller, other) in [("remy", "quinn"), ("quinn", "remy")] {
        let (client, mut errors) = client_with_errors(&broker, broker.worker_key(caller)).await;
        let prefix = super::acp_prefix(caller);
        let foreign = super::acp_prefix(other);
        let assigned = format!("{prefix}.v1.session.session-{caller}.agent");
        for method in ["prompt", "cancel"] {
            let subject = format!("{assigned}.{method}");
            client.publish(subject, vec![1].into()).await.unwrap();
            allowed(&client, &mut errors).await;
            for denied in [
                format!("{prefix}.v1.session.session-{other}.agent.{method}"),
                format!("{foreign}.v1.session.session-{other}.agent.{method}"),
            ] {
                denied_publish(&client, &mut errors, &denied).await;
            }
        }
        denied_publish(&client, &mut errors, &format!("{assigned}.response")).await;
        denied_subscription(&client, &mut errors, &format!("{assigned}.prompt")).await;
        denied_subscription(&client, &mut errors, &format!("{foreign}.v1.session.*.client.>")).await;
        denied_publish(&client, &mut errors, &format!("_INBOX.demo.acp.{foreign}.reply")).await;
        let stream = format!("{}_RESPONSES", foreign.to_ascii_uppercase());
        denied_publish(&client, &mut errors, &format!("$JS.API.STREAM.MSG.GET.{stream}")).await;
        denied_publish(&client, &mut errors, "$KV.TEAM_SESSION_ASSIGNMENTS.worker-probe").await;
    }
}

#[tokio::test]
async fn approval_identities_confine_role_writes_and_host_cannot_forge_approvals() {
    let broker = Broker::start().await;
    let authority_keys = [
        &broker.launch_issuer,
        &broker.primary_issuer,
        &broker.scheduler_issuer,
        &broker.exit_observer_issuer,
        &broker.source_issuer,
        &broker.turn_issuer,
        &broker.approval_reader,
        &broker.plan_reader,
    ];
    for separate in [
        &broker.service,
        &broker.owner,
        &broker.relay,
        &broker.host,
        broker.worker_key("quinn"),
        broker.worker_key("remy"),
    ] {
        for key in authority_keys {
            assert_ne!(key.public_key(), separate.public_key());
        }
    }
    for (index, left) in authority_keys.iter().enumerate() {
        for right in &authority_keys[index + 1..] {
            assert_ne!(left.public_key(), right.public_key());
        }
    }

    let tenant = &broker.account_id;
    let other = KeyPair::new_account().public_key();
    let launch = format!("{tenant}.model-access.approvals.launch.attempt-a");
    let primary = format!("{tenant}.model-access.approvals.primary.attempt-a");
    let scheduler = format!("{tenant}.model-access.approvals.scheduler.attempt-a");
    let exit_observer = format!("{tenant}.model-access.approvals.exit-observer.attempt-a");
    let source = format!("{tenant}.model-access.approvals.source.grant-a");
    let turn = format!("{tenant}.model-access.approvals.turn.grant-a");
    let role_subjects = [&launch, &primary, &scheduler, &exit_observer, &source, &turn];
    let foreign_source = format!("{other}.model-access.approvals.source.grant-a");
    let foreign_turn = format!("{other}.model-access.approvals.turn.grant-a");
    let foreign_launch = format!("{other}.model-access.approvals.launch.attempt-a");
    let foreign_primary = format!("{other}.model-access.approvals.primary.attempt-a");
    let foreign_scheduler = format!("{other}.model-access.approvals.scheduler.attempt-a");
    let foreign_exit = format!("{other}.model-access.approvals.exit-observer.attempt-a");
    let recovery = format!("{tenant}.model_access.v1.sender_recovery.session.attempt");
    let approval_info = "$JS.API.STREAM.INFO.PROVIDER_ATTEMPT_APPROVALS";
    let approval_get = "$JS.API.STREAM.MSG.GET.PROVIDER_ATTEMPT_APPROVALS";
    let recovery_get = "$JS.API.STREAM.MSG.GET.PROVIDER_SENDER_RECOVERIES";

    for (key, own, foreign) in [
        (&broker.launch_issuer, &launch, &foreign_launch),
        (&broker.primary_issuer, &primary, &foreign_primary),
        (&broker.scheduler_issuer, &scheduler, &foreign_scheduler),
        (&broker.exit_observer_issuer, &exit_observer, &foreign_exit),
        (&broker.source_issuer, &source, &foreign_source),
        (&broker.turn_issuer, &turn, &foreign_turn),
    ] {
        let (issuer, mut errors) = client_with_errors(&broker, key).await;
        issuer.publish(own.clone(), vec![1].into()).await.unwrap();
        issuer.publish(approval_info.to_owned(), vec![1].into()).await.unwrap();
        issuer.publish(approval_get.to_owned(), vec![1].into()).await.unwrap();
        allowed(&issuer, &mut errors).await;
        for subject in role_subjects {
            if subject != own {
                denied_publish(&issuer, &mut errors, subject).await;
            }
            denied_subscription(&issuer, &mut errors, subject).await;
        }
        denied_publish(&issuer, &mut errors, foreign).await;
        denied_publish(&issuer, &mut errors, &recovery).await;
    }

    let (reader, mut errors) = client_with_errors(&broker, &broker.approval_reader).await;
    reader.publish(approval_info.to_owned(), vec![1].into()).await.unwrap();
    reader.publish(approval_get.to_owned(), vec![1].into()).await.unwrap();
    allowed(&reader, &mut errors).await;
    for subject in role_subjects {
        denied_publish(&reader, &mut errors, subject).await;
        denied_subscription(&reader, &mut errors, subject).await;
    }
    denied_publish(&reader, &mut errors, &recovery).await;
    let publishers = ["launch", "primary", "scheduler", "exit-observer", "source", "turn"];
    for role in publishers {
        let inbox = format!("_INBOX.{tenant}.approvals.{role}.probe");
        denied_subscription(&reader, &mut errors, &inbox).await;
    }
    drop(reader);

    let (host, mut errors) = client_with_errors(&broker, &broker.host).await;
    for subject in role_subjects {
        denied_publish(&host, &mut errors, subject).await;
        denied_subscription(&host, &mut errors, subject).await;
    }
    denied_publish(&host, &mut errors, &recovery).await;
    denied_publish(&host, &mut errors, approval_info).await;
    denied_publish(&host, &mut errors, approval_get).await;
    denied_publish(&host, &mut errors, recovery_get).await;
    for subject in ["fixture.team.registry.probe", "fixture.team.configurations.probe"] {
        denied_publish(&host, &mut errors, subject).await;
        denied_subscription(&host, &mut errors, subject).await;
    }
    for operation in [
        "CREATE",
        "UPDATE",
        "DELETE",
        "PURGE",
        "RESTORE",
        "SNAPSHOT",
        "MSG.DELETE",
    ] {
        denied_publish(
            &host,
            &mut errors,
            &format!("$JS.API.STREAM.{operation}.TEAM_AGENT_REGISTRY"),
        )
        .await;
    }
    for stream in [
        super::APPROVAL_STREAM,
        "PROVIDER_SENDER_RECOVERIES",
        "TEAM_AGENT_CONFIG",
    ] {
        for operation in [
            format!("STREAM.DELETE.{stream}"),
            format!("STREAM.UPDATE.{stream}"),
            format!("DIRECT.GET.{stream}.probe"),
            format!("CONSUMER.CREATE.{stream}.probe"),
            format!("CONSUMER.MSG.NEXT.{stream}.probe"),
        ] {
            denied_publish(&host, &mut errors, &format!("$JS.API.{operation}")).await;
        }
    }
    for role in publishers.into_iter().chain(["reader"]) {
        let inbox = format!("_INBOX.{tenant}.approvals.{role}.probe");
        denied_publish(&host, &mut errors, &inbox).await;
        denied_subscription(&host, &mut errors, &inbox).await;
    }
    denied_subscription(&host, &mut errors, &recovery).await;
    drop(host);

    for caller in ["quinn", "remy"] {
        let (worker, mut errors) = client_with_errors(&broker, broker.worker_key(caller)).await;
        for subject in role_subjects {
            denied_publish(&worker, &mut errors, subject).await;
            denied_subscription(&worker, &mut errors, subject).await;
        }
        denied_publish(&worker, &mut errors, approval_info).await;
        denied_publish(&worker, &mut errors, approval_get).await;
        denied_publish(&worker, &mut errors, &recovery).await;
        for role in publishers.into_iter().chain(["reader"]) {
            let inbox = format!("_INBOX.{tenant}.approvals.{role}.probe");
            denied_subscription(&worker, &mut errors, &inbox).await;
        }
    }
}

#[tokio::test]
async fn guest_relay_cannot_impersonate_the_owner_or_another_person() {
    let broker = Broker::start().await;
    let tenant = &broker.account_id;
    let (relay, mut errors) = client_with_errors(&broker, &broker.relay).await;
    let turn = format!("{tenant}.model_access.v1.{READY_PERSON}.ProviderSessionService.RunSessionTurn");
    let inbox = format!("_INBOX.{tenant}.{READY_PERSON}.guest-handoff.reply");
    denied_subscription(&relay, &mut errors, &turn).await;
    denied_publish(&relay, &mut errors, &turn.replace(READY_PERSON, "person.other")).await;
    denied_publish(&relay, &mut errors, &inbox).await;
    denied_subscription(&relay, &mut errors, &inbox.replace("guest-handoff", "connection")).await;
    denied_subscription(&relay, &mut errors, &inbox.replace(READY_PERSON, "person.other")).await;
    denied_publish(&relay, &mut errors, "$KV.TEAM_SESSIONS.relay-probe").await;
}

#[tokio::test]
async fn agent_clients_keep_assigned_sessions_and_deny_cross_session_use() {
    let broker = Broker::start().await;
    for (caller, other) in [("quinn", "remy"), ("remy", "quinn")] {
        let (key, grants) = broker.responder(caller);
        let (other_key, other_grants) = broker.responder(other);
        assert_ne!(grants.inbox_prefix(), other_grants.inbox_prefix());
        for separate in [
            other_key,
            &broker.service,
            &broker.owner,
            &broker.relay,
            broker.worker_key(caller),
        ] {
            assert_ne!(key.public_key(), separate.public_key());
        }
        let prefix = super::acp_prefix(caller);
        let foreign = super::acp_prefix(other);
        let (agent, mut errors) = client_with_errors(&broker, key).await;
        let reply = format!("{prefix}.v1.session.session-{caller}.agent.response");
        agent.publish(reply.clone(), vec![3].into()).await.unwrap();
        allowed(&agent, &mut errors).await;
        denied_publish(&agent, &mut errors, &reply.replace(caller, other)).await;
        denied_publish(
            &agent,
            &mut errors,
            &format!("{foreign}.v1.session.session-{other}.agent.response"),
        )
        .await;
        denied_subscription(&agent, &mut errors, &format!("{foreign}.v1.global.agent.>")).await;
        denied_subscription(&agent, &mut errors, &format!("{}.>", other_grants.inbox_prefix())).await;
        denied_publish(&agent, &mut errors, "$KV.TEAM_SESSIONS.agent-probe").await;
        denied_publish(&agent, &mut errors, "$KV.TEAM_SESSION_ASSIGNMENTS.agent-probe").await;
        denied_publish(&agent, &mut errors, &format!("_INBOX.demo.{caller}.conn.cross")).await;
        let turn = format!(
            "{}.model_access.v1.{READY_PERSON}.ProviderSessionService.RunSessionTurn",
            broker.account_id
        );
        denied_subscription(&agent, &mut errors, &turn).await;
        denied_publish(&agent, &mut errors, &turn).await;
    }
}

#[tokio::test]
async fn plan_reader_cannot_publish_sources_or_read_approval_and_session_history() {
    let broker = Broker::start().await;
    let (client, mut errors) = client_with_errors(&broker, &broker.plan_reader).await;
    for subject in [
        "fixture.team.registry.probe",
        "fixture.team.configurations.probe",
        "$JS.API.STREAM.MSG.GET.PROVIDER_ATTEMPT_APPROVALS",
        "$JS.API.STREAM.MSG.GET.SESSION_EVENTS",
        "$JS.API.CONSUMER.CREATE.TEAM_AGENT_CONFIG",
        "$KV.TEAM_SESSION_ASSIGNMENTS.probe",
    ] {
        denied_publish(&client, &mut errors, subject).await;
    }
    denied_publish(
        &client,
        &mut errors,
        &format!("{}.model-access.approvals.source.probe", broker.account_id),
    )
    .await;
    denied_subscription(&client, &mut errors, "_INBOX.issuer.>").await;
}

#[tokio::test]
async fn journal_roles_cannot_cross_stores_or_write_as_history_readers() {
    use super::JournalRole::{CompletionReader, Recipient, Recovery, RecoveryReader, Sender};
    use crate::provider_connection::validation::session::{PRIMARY_COMPLETIONS_STREAM, SENDER_RECOVERY_STREAM};
    let broker = Broker::start().await;
    let tenant = &broker.account_id;
    let completion = format!("{tenant}.model_access.v1.primary_completion.session.turn");
    let recovery = format!("{tenant}.model_access.v1.sender_recovery.session.attempt");
    for role in [Sender, Recipient, Recovery, CompletionReader, RecoveryReader] {
        let (client, mut errors) = client_with_errors(&broker, broker.journals.key(role)).await;
        let sibling = match role {
            Sender | Recipient | CompletionReader => SENDER_RECOVERY_STREAM,
            Recovery | RecoveryReader => PRIMARY_COMPLETIONS_STREAM,
        };
        for operation in ["INFO", "MSG.GET"] {
            denied_publish(&client, &mut errors, &format!("$JS.API.STREAM.{operation}.{sibling}")).await;
        }
        if role != Recovery {
            denied_publish(&client, &mut errors, &recovery).await;
        }
        if !matches!(role, Sender | Recipient) {
            denied_publish(&client, &mut errors, &completion).await;
        }
        denied_publish(&client, &mut errors, "$JS.API.STREAM.MSG.GET.SESSION_EVENTS").await;
        denied_publish(
            &client,
            &mut errors,
            "$JS.API.STREAM.PURGE.PROVIDER_PRIMARY_COMPLETIONS",
        )
        .await;
        denied_publish(
            &client,
            &mut errors,
            &format!("{tenant}.sealing.v1.lease.service.quinn.{PRIMARY_COMPLETIONS_STREAM}.seal"),
        )
        .await;
        denied_subscription(&client, &mut errors, "_INBOX.>").await;
    }
}
