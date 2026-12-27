use super::*;
use crate::connection_status::{PREFIX, STREAM};
use trogonai_proto::model_access::provider_management::v1alpha1::{
    RegisterConnectionRequest as Command, RegisterConnectionResponse as Confirmation,
};

fn post_register(cookie: &str, command: &Command) -> Request<Body> {
    Request::post("/trogonai.model_access.provider_management.v1alpha1.ProviderRegistrationService/RegisterConnection")
        .header(header::ORIGIN, CONSOLE)
        .header(header::COOKIE, cookie)
        .header(header::CONTENT_TYPE, "application/proto")
        .header("connect-protocol-version", "1")
        .body(Body::from(command.encode_to_vec()))
        .unwrap()
}

fn command() -> Command {
    Command {
        parent_node_id: "project-a".into(),
        connection_id: "connection-1".into(),
        command_id: uuid::Uuid::new_v4().to_string(),
        served_model: "gpt-4.1-2025-04-14".into(),
        secret_ref: "A".repeat(43),
    }
}

pub(super) struct Registered {
    pub(super) worker: async_nats::service::Service,
    pub(super) revision: u64,
    request: Command,
    _access: tempfile::NamedTempFile,
}

impl Registered {
    pub(super) async fn confirm_again(&self, app: &Router, active: &str) {
        let reply = send(app, post_register(active, &self.request), StatusCode::OK).await;
        let body = to_bytes(reply.into_body(), 1024).await.unwrap();
        let receipt = Confirmation::decode_from_slice(&body).unwrap();
        assert!(crate::registration::matches(&self.request, &receipt));
        assert_eq!(receipt.binding_id, "binding-1");
        assert_eq!(receipt.revision, self.revision);
    }
}

pub(super) fn grant(tenant: &TenantAccount, person: &SubjectPrincipal, provider: ProviderFixture) -> String {
    let request = Command {
        served_model: provider.model.into(),
        ..command()
    };
    format!(
        r#"
[[registrations]]
tenant = '{tenant}'
person = '{}'
project = 'project-a'
connection_id = 'connection-1'
binding_id = 'binding-1'
served_model = '{}'
secret_ref = '{}'
catalog_model_id = '{}'
endpoint = '{}'
display_name = 'Production'
catalog_version = 'v1'
catalog_definition_sha256 = '{}'
"#,
        person.id(),
        request.served_model,
        request.secret_ref,
        provider.catalog,
        provider.endpoint,
        hex::encode(Sha256::digest(b"catalog"))
    )
}

pub(super) async fn check_register(
    app: &Router,
    client: &async_nats::Client,
    active: &str,
    tenant: &TenantAccount,
    person: &SubjectPrincipal,
    provider: ProviderFixture,
) -> Registered {
    let request = Command {
        served_model: provider.model.into(),
        ..command()
    };
    let grant = grant(tenant, person, provider);
    let access = tempfile::NamedTempFile::new().unwrap();
    let write = |policy: &str| std::fs::write(access.path(), policy).unwrap();
    for invalid in [grant.replace("registrations", "connections"), format!("{grant}{grant}")] {
        write(&invalid);
        assert!(
            crate::registration::serve(client, access.path().to_owned())
                .await
                .is_err()
        );
    }
    write(&grant);
    let worker = crate::registration::serve(client, access.path().to_owned())
        .await
        .unwrap();
    let register = || post_register(active, &request);
    let stream = jetstream::new(client.clone()).get_stream(STREAM).await.unwrap();
    let count = async || stream.get_info().await.unwrap().state.messages;
    let initial = count().await;
    send(app, post_register("other=1", &request), StatusCode::UNAUTHORIZED).await;
    let mut foreign = register();
    foreign.headers_mut().remove(header::ORIGIN);
    send(app, foreign, StatusCode::FORBIDDEN).await;
    // The Bedrock directory test already published the first alternate
    // reference. Use a distinct one that has no custody inventory entry.
    let missing = URL_SAFE_NO_PAD.encode([2u8; 32]);
    for denied in [
        grant.replace(person.id().as_str(), "another"),
        grant.replace(tenant.as_str(), &KeyPair::new_account().public_key()),
        grant.replace("connection-1", "other"),
        grant.replace("project-a", "other"),
        grant.replace(&request.secret_ref, &missing),
        grant
            .replace(&request.served_model, "another-2026-01-01")
            .replace(provider.endpoint, "openai"),
    ] {
        write(&denied);
        send(app, register(), StatusCode::FORBIDDEN).await;
    }
    // Even an explicit grant cannot make another project's entry eligible.
    for (row, candidate) in [
        (
            grant.replace("project-a", "other"),
            Command {
                parent_node_id: "other".into(),
                ..request.clone()
            },
        ),
        (
            grant.replace(&request.secret_ref, &missing),
            Command {
                secret_ref: missing,
                ..request.clone()
            },
        ),
    ] {
        write(&row);
        send(app, post_register(active, &candidate), StatusCode::BAD_REQUEST).await;
    }
    assert_eq!(count().await, initial);
    write(&grant);
    drop(send(app, register(), StatusCode::OK).await);
    let stored = stream
        .get_last_raw_message_by_subject(&format!("{PREFIX}.{tenant}.connection-1"))
        .await
        .unwrap();
    write("registrations = []");
    send(app, register(), StatusCode::FORBIDDEN).await;
    write(&grant.replace("'v1'", "'v2'"));
    send(app, register(), StatusCode::CONFLICT).await;
    write(&grant);
    send(
        app,
        post_register(
            active,
            &Command {
                served_model: provider.model.into(),
                ..command()
            },
        ),
        StatusCode::CONFLICT,
    )
    .await;
    let result = Registered {
        worker,
        revision: stored.sequence,
        request,
        _access: access,
    };
    result.confirm_again(app, active).await;
    assert_eq!(count().await, initial + 1);
    result
}

#[test]
fn registration_rejects_invalid_input_and_unrelated_receipts() {
    let request = command();
    for invalid in [
        Command {
            served_model: "model-2025-02-29".into(),
            ..request.clone()
        },
        Command {
            served_model: format!("{}-2024-02-29", "a".repeat(246)),
            ..request.clone()
        },
        Command {
            command_id: uuid::Uuid::nil().to_string(),
            ..request.clone()
        },
        Command {
            secret_ref: "B".repeat(43),
            ..request.clone()
        },
        Command {
            connection_id: "a.b".into(),
            ..request.clone()
        },
    ] {
        assert!(crate::registration::parse(&invalid).is_none());
    }
    let receipt = Confirmation {
        parent_node_id: request.parent_node_id.clone(),
        connection_id: request.connection_id.clone(),
        command_id: request.command_id.clone(),
        served_model: request.served_model.clone(),
        binding_id: "binding".into(),
        revision: u64::MAX,
    };
    assert!(crate::registration::matches(&request, &receipt));
    for wrong in [
        Confirmation {
            parent_node_id: "other".into(),
            ..receipt.clone()
        },
        Confirmation {
            connection_id: "other".into(),
            ..receipt.clone()
        },
        Confirmation {
            command_id: uuid::Uuid::new_v4().to_string(),
            ..receipt.clone()
        },
        Confirmation {
            served_model: "other-2025-01-01".into(),
            ..receipt.clone()
        },
        Confirmation {
            binding_id: "*".into(),
            ..receipt.clone()
        },
        Confirmation {
            revision: 0,
            ..receipt.clone()
        },
    ] {
        assert!(!crate::registration::matches(&request, &wrong));
    }
}

#[test]
fn registration_accepts_the_reviewed_non_dated_provider_models() {
    let request = command();
    for served_model in [
        "claude-sonnet-4-5-20250929",
        "gemini-2.5-flash",
        "amazon.nova-micro-v1:0",
    ] {
        let request = Command {
            served_model: served_model.into(),
            ..request.clone()
        };
        assert!(crate::registration::parse(&request).is_some(), "{served_model}");
    }
}
