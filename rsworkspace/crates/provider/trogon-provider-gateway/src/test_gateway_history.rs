use async_nats::jetstream::{self, kv};
use trogon_connector_control::{connection_grants::ConnectionGrantEvent, connections::ConnectionEvent};
use trogon_decider::{EventEncode, EventType};
use trogon_decider_nats::{StreamSubject, append_stream, ensure_bucket, ensure_stream, require_protected_history};
use trogon_decider_runtime::{Event, EventId, Headers};
use trogonai_proto::connections::{
    connections::{state::v1alpha1::Connection, v1alpha1 as connections},
    grants::{state::v1alpha1::ConnectionGrant, v1alpha1 as grants},
};

fn envelope(wire: impl EventType + EventEncode) -> Result<Event, ()> {
    Ok(Event {
        id: EventId::new(uuid::Uuid::new_v4()),
        r#type: wire.event_type().map_err(|_| ())?.to_owned(),
        content: wire.encode().map_err(|_| ())?,
        headers: Headers::new(),
    })
}

pub(crate) async fn provision(js: &jetstream::Context, resume: bool) -> Result<(), ()> {
    for (name, prefixes) in [
        ("ACCOUNTS", vec!["connections.>", "apps.>", "catalog.>"]),
        ("GRANTS", vec!["grants.>"]),
        ("PROVIDER_CLAIMS", vec!["providerclaims.>"]),
        (
            "MODEL_PERMISSIONS",
            vec![
                "modelpermissions.models.>",
                "modelpermissions.grant.>",
                "modelpermissions.key.>",
            ],
        ),
    ] {
        let config = jetstream::stream::Config {
            name: name.into(),
            subjects: prefixes.into_iter().map(String::from).collect(),
            allow_atomic_publish: true,
            deny_delete: true,
            deny_purge: true,
            ..Default::default()
        };
        let stream = if resume {
            js.get_stream(name).await.map_err(|_| ())?
        } else {
            ensure_stream(js, config.clone()).await.map_err(|_| ())?
        };
        let actual = &stream.cached_info().config;
        require_protected_history(actual).map_err(|_| ())?;
        if actual.subjects.len() != config.subjects.len()
            || config.subjects.iter().any(|subject| !actual.subjects.contains(subject))
            || actual.mirror.is_some()
            || actual.sources.as_ref().is_some_and(|sources| !sources.is_empty())
            || actual.republish.is_some()
        {
            return Err(());
        }
    }
    for bucket in [
        "ACCOUNTS_SNAPSHOTS",
        "PROJECTIONS",
        "GRANT_SNAPSHOTS",
        "PROVIDER_CLAIM_SNAPSHOTS",
    ] {
        ensure_bucket(
            js,
            kv::Config {
                bucket: bucket.into(),
                history: 1,
                ..Default::default()
            },
        )
        .await
        .map_err(|_| ())?;
    }
    Ok(())
}

fn connection_subject(connection: &Connection) -> Result<StreamSubject, ()> {
    StreamSubject::new(format!(
        "connections.{}.{}",
        connection.resource_parent.project_id.value, connection.id.value
    ))
    .map_err(|_| ())
}

pub(crate) async fn persist_connection(js: &jetstream::Context, connection: &Connection) -> Result<(), ()> {
    let reserved = connections::ConnectionReserved {
        connection_id: connection.id.clone(),
        resource_parent: connection.resource_parent.clone(),
        owner: connection.owner.clone(),
        connector_release_ref: connection.connector_release_ref.clone(),
        provider_app_ref: connection.provider_app_ref.clone(),
    };
    let active = connections::ConnectionActivated {
        connection_id: connection.id.clone(),
        resource_parent: connection.resource_parent.clone(),
        configuration: connection.configuration.clone(),
        authorization: connection.authorization.clone(),
        ..Default::default()
    };
    let encode = |event| envelope(ConnectionEvent(connections::ConnectionEvent { event: Some(event) }));
    let events = [
        encode(connections::connection_event::Event::Reserved(Box::new(reserved)))?,
        encode(connections::connection_event::Event::Activated(Box::new(active)))?,
    ];
    append_stream(js, connection_subject(connection)?, Some(0), &events)
        .await
        .map_err(|_| ())?;
    Ok(())
}

pub(crate) async fn persist(
    js: &jetstream::Context,
    connection: Connection,
    mut grant: ConnectionGrant,
    origin: &str,
) -> impl AsyncFnOnce(&jetstream::Context) {
    provision(js, false).await.unwrap();
    persist_connection(js, &connection).await.unwrap();
    grant
        .terms
        .get_or_insert_default()
        .proxy_binding
        .get_or_insert_default()
        .relay_origin = origin.to_owned();
    persist_grant(js, grant).await.unwrap();
    let subject = connection_subject(&connection).unwrap();
    let revoked = connections::ConnectionRevoked {
        connection_id: connection.id,
        resource_parent: connection.resource_parent,
        trigger: connections::RevocationTrigger::Disconnect.into(),
    };
    async move |js: &jetstream::Context| {
        let event = ConnectionEvent(connections::ConnectionEvent {
            event: Some(connections::connection_event::Event::Revoked(Box::new(revoked))),
        });
        append_stream(js, subject, None, &[envelope(event).unwrap()])
            .await
            .unwrap();
    }
}

pub(crate) async fn persist_grant(js: &jetstream::Context, grant: ConnectionGrant) -> Result<(), ()> {
    let subject = StreamSubject::new(format!(
        "grants.{}.{}",
        grant.resource_parent.project_id.value, grant.grant_id.value
    ))
    .map_err(|_| ())?;
    let prepared = grants::ConnectionGrantPrepared {
        grant_id: grant.grant_id.clone(),
        resource_parent: grant.resource_parent.clone(),
        terms: grant.terms,
    };
    let activated = grants::ConnectionGrantActivated {
        grant_id: grant.grant_id,
        resource_parent: grant.resource_parent,
    };
    let encode = |event| {
        envelope(ConnectionGrantEvent(grants::ConnectionGrantEvent {
            event: Some(event),
        }))
    };
    let events = [
        encode(grants::connection_grant_event::Event::Prepared(Box::new(prepared)))?,
        encode(grants::connection_grant_event::Event::Activated(Box::new(activated)))?,
    ];
    append_stream(js, subject, Some(0), &events).await.map_err(|_| ())?;
    Ok(())
}
