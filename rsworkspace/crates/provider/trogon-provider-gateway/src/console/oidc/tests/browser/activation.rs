use super::*;
use crate::{
    connection_status::{PREFIX, STREAM},
    settings_rpc::Caller,
    validation::commands,
};
use trogon_provider_gateway::provider_connection::{
    commands::domain::{ProviderConnectionId, ProviderValidationId},
    management::ProviderConnectionManagement,
    validation::{PROVIDER_VALIDATION_STREAM, PROVIDER_VALIDATION_SUBJECTS},
};
use trogonai_proto::model_access::provider_connections::state::v1alpha1::state::State;
use trogonai_proto::model_access::provider_management::v1alpha1::{
    ActivateConnectionRequest as Activate, ActivateConnectionResponse as Activated,
    ValidateConnectionRequest as Validate, ValidateConnectionResponse as Validated,
};

fn rpc(cookie: &str, method: &str, body: impl Message) -> Request<Body> {
    Request::post(format!("/trogonai.model_access.provider_management.v1alpha1.{method}"))
        .header(header::ORIGIN, CONSOLE)
        .header(header::COOKIE, cookie)
        .header(header::CONTENT_TYPE, "application/proto")
        .header("connect-protocol-version", "1")
        .body(Body::from(body.encode_to_vec()))
        .unwrap()
}

fn validate(cookie: &str, command: &Validate) -> Request<Body> {
    rpc(cookie, "ProviderValidationService/ValidateConnection", command.clone())
}

fn activate(cookie: &str, command: &Activate) -> Request<Body> {
    rpc(cookie, "ProviderActivationService/ActivateConnection", command.clone())
}

// Stop the validator after it durably links the probe result, before the
// publication is visible. The issuer's TLS fixture covers probe execution.
async fn interrupted_publication(
    js: &jetstream::Context,
    caller: &Caller,
    request: &Validate,
    credential: &str,
    provider: ProviderFixture,
) -> (String, Vec<u8>) {
    for (name, subject) in [
        (PROVIDER_VALIDATION_STREAM, PROVIDER_VALIDATION_SUBJECTS),
        (commands::STREAM, commands::SUBJECTS),
    ] {
        js.create_stream(jetstream::stream::Config {
            name: name.into(),
            subjects: vec![subject.into()],
            allow_atomic_publish: true,
            deny_delete: true,
            deny_purge: true,
            ..Default::default()
        })
        .await
        .unwrap();
    }
    let tenant = &caller.tenant;
    let management = ProviderConnectionManagement::open(js.clone(), STREAM, PREFIX)
        .await
        .unwrap();
    let snapshot = management
        .read(tenant, &ProviderConnectionId::parse(&request.connection_id).unwrap())
        .await
        .unwrap();
    let Some(State::Present(connection)) = snapshot.state.state.as_ref() else {
        panic!("expected registration")
    };
    let binding = &connection.bindings[0].binding;
    let now = std::time::SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs();
    let key = format!("trogonai:model-access:credential:v1:9:project-a:{credential}");
    let record = json!({
        "kind":provider.kind,"tenant":tenant.as_str(),"command_id":request.command_id,
        "revision":request.expected_revision,
        "connection_id":request.connection_id,"binding_id":binding.id.value,
        "configuration_sha256":hex::encode(&connection.configuration_digest.value),
        "binding_configuration_sha256":hex::encode(&binding.configuration_digest.value),
        "base_url":provider.url,"served_model":provider.model,
        "catalog_model_id":provider.catalog,"catalog_version":"v1","catalog_definition_sha256":hex::encode(Sha256::digest(b"catalog")),
        "provider_subject":{"kind":"unavailable"},"issued_at":now,"expires_at":now+60,
        "credential_pin":{"version":1,"credential_sha256":hex::encode(Sha256::digest(key))}
    });
    let body = serde_json::to_vec(&record).unwrap();
    let id = hex::encode(Sha256::digest(&body));
    let receipt_id = ProviderValidationId::parse(&id).unwrap();
    let commands = commands::Commands::open(js).await.unwrap();
    let linked = tokio::sync::Notify::new();
    let validation = commands.once(
        caller,
        crate::settings_rpc::command_id(&request.command_id).unwrap(),
        request,
        async |claim| {
            claim.link(receipt_id.clone()).await.unwrap();
            linked.notify_one();
            std::future::pending().await
        },
    );
    tokio::select! {
        () = linked.notified() => {},
        _ = validation => panic!("validation returned before publication"),
    }
    (id, body)
}

pub(super) struct ActivatedConnection {
    pub(super) revision: u64,
    command: Activate,
    access: tempfile::NamedTempFile,
    worker: async_nats::service::Service,
}

impl ActivatedConnection {
    pub(super) async fn retry_after_revocation(self, app: &Router, active: &str) {
        let reply = send(app, activate(active, &self.command), StatusCode::OK).await;
        let bytes = to_bytes(reply.into_body(), 1024).await.unwrap();
        assert_eq!(Activated::decode_from_slice(&bytes).unwrap().revision, self.revision);
        std::fs::write(self.access.path(), "activations = []").unwrap();
        send(app, activate(active, &self.command), StatusCode::FORBIDDEN).await;
        self.worker.stop().await.unwrap();
    }
}

pub(super) async fn check_activation(
    app: &Router,
    client: &async_nats::Client,
    active: &str,
    tenant: &TenantAccount,
    person: &SubjectPrincipal,
    revision: u64,
    (credential, provider): (&str, ProviderFixture),
) -> ActivatedConnection {
    let js = jetstream::new(client.clone());
    let validate_request = Validate {
        parent_node_id: "project-a".into(),
        connection_id: "connection-1".into(),
        command_id: uuid::Uuid::new_v4().to_string(),
        expected_revision: revision,
    };
    let caller = Caller {
        tenant: tenant.clone(),
        person: person.clone(),
    };
    let (id, body) = interrupted_publication(&js, &caller, &validate_request, credential, provider).await;
    let scope = format!(
        "tenant='{tenant}'\nperson='{}'\nproject='project-a'\nconnection_id='connection-1'\n",
        person.id()
    );
    let grant = format!(
        r#"
[workload]
validator_runtime = 'model-validator'
model_runtime = 'model-access'
secrets_service_xkey = '{}'
[[validations]]
{scope}
binding_id='binding-1'
secret_ref='{}'
served_model='{}'
catalog_model_id='{}'
endpoint='{}'
catalog_version='v1'
catalog_definition_sha256='{}'
"#,
        nkeys::XKey::new().public_key(),
        "A".repeat(43),
        provider.model,
        provider.catalog,
        provider.endpoint,
        hex::encode(Sha256::digest(b"catalog"))
    );
    let access = tempfile::NamedTempFile::new().unwrap();
    let write = |value: &str| std::fs::write(access.path(), value).unwrap();
    write(&grant.replace("model-validator", "model-access"));
    assert!(
        crate::validation::serve(client, access.path().to_owned())
            .await
            .is_err()
    );
    write(&grant);
    let validator = crate::validation::serve(client, access.path().to_owned())
        .await
        .unwrap();
    send(app, validate("other=1", &validate_request), StatusCode::UNAUTHORIZED).await;
    let mut foreign = validate(active, &validate_request);
    foreign.headers_mut().remove(header::ORIGIN);
    send(app, foreign, StatusCode::FORBIDDEN).await;
    for policy in [
        grant.replace("project-a", "other"),
        grant.replace("binding-1", "other"),
        grant.replace("v1'", "v2'"),
    ] {
        write(&policy);
        send(app, validate(active, &validate_request), StatusCode::FORBIDDEN).await;
    }
    write(&grant);
    let stale = Validate {
        expected_revision: revision + 1,
        ..validate_request.clone()
    };
    send(app, validate(active, &stale), StatusCode::CONFLICT).await;
    send(
        app,
        validate(active, &validate_request),
        StatusCode::SERVICE_UNAVAILABLE,
    )
    .await;
    let ledger = js.get_stream(commands::STREAM).await.unwrap();
    assert_eq!(ledger.get_info().await.unwrap().state.messages, 2);
    // Let the delayed publication finish without running another probe.
    js.publish(format!("model-access.validation.receipts.{tenant}.{id}"), body.into())
        .await
        .unwrap()
        .await
        .unwrap();
    let reply = send(app, validate(active, &validate_request), StatusCode::OK).await;
    let bytes = to_bytes(reply.into_body(), 1024).await.unwrap();
    let receipt = Validated::decode_from_slice(&bytes).unwrap();
    assert!(crate::validation::matches(&validate_request, &receipt));
    assert_eq!(receipt.validation_id, id);
    assert_eq!(ledger.get_info().await.unwrap().state.messages, 2);

    // A different command cannot recover this receipt even with an identical route.
    let other = Validate {
        command_id: uuid::Uuid::new_v4().to_string(),
        ..validate_request.clone()
    };
    let commands = commands::Commands::open(&js).await.unwrap();
    let interrupted = commands
        .once(
            &caller,
            crate::settings_rpc::command_id(&other.command_id).unwrap(),
            &other,
            async |claim| {
                claim.link(ProviderValidationId::parse(&id).unwrap()).await?;
                Err(crate::settings_rpc::unavailable())
            },
        )
        .await;
    assert!(interrupted.is_err());
    send(app, validate(active, &other), StatusCode::BAD_REQUEST).await;
    assert_eq!(ledger.get_info().await.unwrap().state.messages, 4);
    validator.stop().await.unwrap();

    assert!(
        crate::activation::serve(client, access.path().to_owned())
            .await
            .is_err()
    );
    let grant = format!("[[activations]]\n{scope}");
    write(&grant);
    let worker = crate::activation::serve(client, access.path().to_owned())
        .await
        .unwrap();
    let command = Activate {
        parent_node_id: receipt.parent_node_id,
        connection_id: receipt.connection_id,
        expected_revision: revision,
        command_id: uuid::Uuid::new_v4().to_string(),
        validation_id: receipt.validation_id,
    };
    send(app, activate("other=1", &command), StatusCode::UNAUTHORIZED).await;
    let mut foreign = activate(active, &command);
    foreign.headers_mut().remove(header::ORIGIN);
    send(app, foreign, StatusCode::FORBIDDEN).await;
    write(&grant.replace("project-a", "other"));
    let wrong = Activate {
        parent_node_id: "other".into(),
        ..command.clone()
    };
    send(app, activate(active, &wrong), StatusCode::FORBIDDEN).await;
    write(&grant);
    let wrong = Activate {
        validation_id: "0".repeat(64),
        ..command.clone()
    };
    send(app, activate(active, &wrong), StatusCode::BAD_REQUEST).await;
    let stale = Activate {
        expected_revision: revision + 1,
        ..command.clone()
    };
    send(app, activate(active, &stale), StatusCode::CONFLICT).await;
    let stream = js.get_stream(STREAM).await.unwrap();
    let initial = stream.get_info().await.unwrap().state.messages;
    drop(send(app, activate(active, &command), StatusCode::OK).await);
    let reply = send(app, activate(active, &command), StatusCode::OK).await;
    let bytes = to_bytes(reply.into_body(), 1024).await.unwrap();
    let receipt = Activated::decode_from_slice(&bytes).unwrap();
    assert!(crate::activation::matches(&command, &receipt));
    send(app, activate(active, &wrong), StatusCode::CONFLICT).await;
    assert_eq!(stream.get_info().await.unwrap().state.messages, initial + 1);
    assert_eq!(ledger.get_info().await.unwrap().state.messages, 4);
    ActivatedConnection {
        revision: receipt.revision,
        command,
        access,
        worker,
    }
}
