//! Project stored gateway events into fixed labels. Never serialize a raw event,
//! subject, provider identifier, free-form result or rejection reason to the UI.
use ConnectionUseResult as R;
use async_nats::jetstream::message::StreamMessage;
use buffa::Message;
use trogon_connection_audit::{
    CONNECTION_AUDIT_STREAM_NAME,
    relay_journal::{RelayInvocationEvent, RelayTerminal},
};
use trogon_connector_control::{
    catalog::ReleaseEvent, connection_grants::ConnectionGrantEvent, connection_permissions::ConnectionPermissionEvent,
    connections::ConnectionEvent, provider_account_claims::ProviderAccountClaimEvent, provider_apps::ProviderAppEvent,
};
use trogon_decider::EventData;
use trogon_decider_nats::TROGON_EVENT_TYPE;
use trogon_policy_eval::egress_history::EgressPermissionEvent;
use trogonai_connection_audit_proto::audit::v1alpha1::{
    ConnectionAuditFact,
    connection_audit_fact::{Authorization, Fact},
};
use trogonai_connection_types_proto::trogonai::connections::types::v1alpha1::ConnectionUseResult;
use trogonai_connections_proto::{
    catalog::v1alpha1::connector_release_event::Event as Release,
    connections::v1alpha1::connection_event::Event as Account,
    grants::v1alpha1::connection_grant_event::Event as Grant,
};

use super::{Detail, correlation, decode, operation, reference};

fn data(message: &StreamMessage) -> EventData<'_> {
    let mut types = message.headers.get_all(TROGON_EVENT_TYPE);
    let kind = match (types.next(), types.next()) {
        (Some(value), None) => value.as_str(),
        _ => "",
    };
    EventData::new(kind, &message.payload)
}

pub(super) fn describe(stream: &str, message: &StreamMessage) -> Detail {
    project(stream, message.subject.as_str(), data(message))
}

// The catalog release is published only on first use. A new enrollment
// reuses that release, with the previous connection below the saved boundary.
// A disconnect that did not finish leaves the connection's revocation last.
pub(super) fn matches_enrollment(events: &[StreamMessage], id: &str) -> bool {
    let subject = format!("connections.project.{id}");
    let connection = |message| {
        let (ConnectionEvent(event), _) = decode::<ConnectionEvent>(data(message))?;
        event.event
    };
    let events = match events {
        [enrolled @ .., last]
            if last.subject.as_str() == subject
                && matches!(connection(last), Some(Account::Revoked(revoked))
                    if revoked.connection_id.value == id && revoked.resource_parent.project_id.value == "project") =>
        {
            enrolled
        }
        _ => events,
    };
    let (release, reserved, active) = match events {
        [reserved, active] => (None, reserved, active),
        [release, reserved, active] => (Some(release), reserved, active),
        _ => return false,
    };
    if reserved.subject.as_str() != subject || active.subject.as_str() != subject {
        return false;
    }
    let (Some(Account::Reserved(reserved)), Some(Account::Activated(active))) =
        (connection(reserved), connection(active))
    else {
        return false;
    };
    if reserved.connection_id.value != id
        || active.connection_id.value != id
        || reserved.resource_parent.project_id.value != "project"
        || active.resource_parent != reserved.resource_parent
        || active.configuration.configuration.connector_release_ref != reserved.connector_release_ref
    {
        return false;
    }
    let Some(release) = release else {
        return true;
    };
    let Some((ReleaseEvent(record), _)) = decode::<ReleaseEvent>(data(release)) else {
        return false;
    };
    let Some(Release::Published(published)) = record.event else {
        return false;
    };
    let pin = &reserved.connector_release_ref;
    published.release_id == pin.release_id
        && published.resource_parent == pin.resource_parent
        && published.definition_digest == pin.definition_digest
        && release.subject.as_str()
            == format!(
                "catalog.{}.{}",
                hex::encode(&pin.resource_parent.connector_id.value),
                hex::encode(&pin.release_id.value)
            )
}

fn project(stream: &str, subject: &str, data: EventData<'_>) -> Detail {
    let mut detail = match stream {
        "ACCOUNTS" => account(data),
        "GRANTS" => grant(data),
        "MODEL_PERMISSIONS" => permission(subject, data),
        "MODEL_EGRESS" => decode::<EgressPermissionEvent>(data).map(|(_, event)| Detail {
            event,
            ..Default::default()
        }),
        "PROVIDER_CLAIMS" => decode::<ProviderAccountClaimEvent>(data).map(|(_, event)| Detail {
            event,
            ..Default::default()
        }),
        CONNECTION_AUDIT_STREAM_NAME => audit(data.payload),
        "CONNECTOR_RELAY_JOURNAL" => journal(data),
        _ => None,
    }
    .unwrap_or(Detail {
        event: "UnknownEvent",
        outcome: Some("unknown"),
        ..Default::default()
    });
    // Send intent, fence and terminal records have no invocation field. The
    // same subject links them to the claim even across ledger pages.
    if stream == "CONNECTOR_RELAY_JOURNAL" {
        detail.relay = Some(correlation(subject));
    }
    detail
}

fn account(data: EventData<'_>) -> Option<Detail> {
    let event = decode::<ConnectionEvent>(data)
        .map(|(_, name)| name)
        .or_else(|| decode::<ProviderAppEvent>(data).map(|(_, name)| name))
        .or_else(|| decode::<ReleaseEvent>(data).map(|(_, name)| name))?;
    Some(Detail {
        event,
        ..Default::default()
    })
}

fn permission(subject: &str, data: EventData<'_>) -> Option<Detail> {
    let (_, event) = decode::<ConnectionPermissionEvent>(data)?;
    let endpoint = subject.strip_prefix("modelpermissions.")?.split_once('.')?.0;
    Some(Detail {
        event,
        operation: operation(endpoint),
        ..Default::default()
    })
}

fn grant(data: EventData<'_>) -> Option<Detail> {
    let (record, event) = decode::<ConnectionGrantEvent>(data)?;
    let id = match record.0.event.as_ref()? {
        Grant::Prepared(v) => &v.grant_id.value,
        Grant::Activated(v) => &v.grant_id.value,
        Grant::Renewed(v) => &v.grant_id.value,
        Grant::Expired(v) => &v.grant_id.value,
        Grant::Revoked(v) => &v.grant_id.value,
    };
    Some(Detail {
        event,
        operation: operation(id),
        correlation: reference(id),
        ..Default::default()
    })
}

fn audit(payload: &[u8]) -> Option<Detail> {
    let record = ConnectionAuditFact::decode_from_slice(payload).ok()?;
    let grant = match record.authorization.as_ref()? {
        Authorization::Granted(v) => Some(&v.grant_ref.grant_id.value),
        Authorization::Workload(v) => Some(&v.grant_ref.grant_id.value),
        Authorization::ModelInference(v) => Some(&v.grant_ref.grant_id.value),
        Authorization::IdentityProbe(_) => None,
    };
    let (event, outcome, http_status) = match record.fact.as_ref()? {
        Fact::Accepted(_) => ("ConnectionUseAccepted", None, None),
        Fact::Denied(v) => ("ConnectionUseDenied", Some(result(v.result.as_known())), None),
        Fact::Completed(v) => (
            "ConnectionUseCompleted",
            Some(result(v.result.as_known())),
            v.provider_status_code
                .and_then(|code| u16::try_from(code).ok())
                .filter(valid_status),
        ),
    };
    Some(Detail {
        event,
        operation: grant.and_then(|id| operation(id)),
        http_status,
        outcome,
        correlation: reference(&record.invocation_id.value).or_else(|| grant.and_then(|id| reference(id))),
        ..Default::default()
    })
}

fn valid_status(code: &u16) -> bool {
    (200..=599).contains(code)
}

fn result(value: Option<ConnectionUseResult>) -> &'static str {
    match value.unwrap_or(R::Unspecified) {
        R::Unspecified => "unknown",
        R::Completed => "completed",
        R::GrantMismatch => "grant_mismatch",
        R::NotPermitted => "not_permitted",
        R::ConnectionUnavailable => "connection_unavailable",
        R::ConnectionSuperseded => "connection_superseded",
        R::ReleaseBlocked => "release_blocked",
        R::InputRejected => "input_rejected",
        R::ProviderRateLimited => "provider_rate_limited",
        R::ProviderAuthenticationRejected => "provider_authentication_rejected",
        R::ProviderInsufficientScope => "provider_insufficient_scope",
        R::ProviderUnavailable => "provider_unavailable",
        R::ResponseTooLarge => "response_too_large",
        R::ProviderOutcomeUnknown => "provider_outcome_unknown",
        R::AuditUnavailable => "audit_unavailable",
        R::InternalConnectionFailure => "internal_connection_failure",
        R::ProjectionStale => "projection_stale",
        R::RequestReplayed => "request_replayed",
        R::UnsupportedRestriction => "unsupported_restriction",
        R::CredentialResponseRejected => "credential_response_rejected",
        R::ProviderResponseRejected => "provider_response_rejected",
    }
}

fn journal(data: EventData<'_>) -> Option<Detail> {
    let (record, event) = decode::<RelayInvocationEvent>(data)?;
    let mut detail = Detail {
        event,
        ..Default::default()
    };
    match record {
        RelayInvocationEvent::Claimed(v) => {
            detail.operation = operation(&v.grant);
            detail.correlation = reference(&v.invocation).or_else(|| reference(&v.grant));
        }
        RelayInvocationEvent::AcceptanceRecorded(v) => {
            let grant = v
                .model_use
                .as_ref()
                .map(|model| &model.grant_ref.grant_id.value)
                .or_else(|| {
                    v.workload_use
                        .as_ref()
                        .map(|workload| &workload.grant_ref.grant_id.value)
                });
            detail.operation = grant.and_then(|id| operation(id));
            detail.correlation = reference(&v.invocation_id).or_else(|| grant.and_then(|id| reference(id)));
        }
        RelayInvocationEvent::SendIntent(_) | RelayInvocationEvent::OwnerFenced(_) => {}
        RelayInvocationEvent::Terminal(outcome) => terminal(&mut detail, outcome),
    }
    Some(detail)
}

fn terminal(detail: &mut Detail, outcome: RelayTerminal) {
    detail.outcome = Some(match outcome {
        RelayTerminal::Completed {
            result,
            provider_status,
            ..
        } => {
            detail.http_status = provider_status.filter(valid_status);
            match result.as_str() {
                "upstream" => "completed",
                "CREDENTIAL_RESPONSE_REJECTED" => "credential_response_rejected",
                "PROVIDER_RESPONSE_REJECTED" => "provider_response_rejected",
                "RESPONSE_TOO_LARGE" => "response_too_large",
                _ => "unknown",
            }
        }
        RelayTerminal::NotSent { .. } => "not_sent",
        RelayTerminal::OutcomeUnknown { .. } => "provider_outcome_unknown",
    });
}

#[cfg(test)]
mod tests {
    use buffa::MessageName;
    use serde_json::json;
    use trogon_connection_audit::relay_journal::RELAY_TERMINAL_EVENT_TYPE;
    use trogonai_connection_audit_proto::audit::v1alpha1::{
        ConnectionUseCompleted, ConnectionUseDenied, ModelInferenceUse,
    };
    use trogonai_connections_proto::{
        catalog::v1alpha1::ConnectorReleasePublished,
        connections::v1alpha1::{ConnectionActivated, ConnectionReserved, ConnectionRevoked},
        grants::v1alpha1::ConnectionGrantActivated,
    };

    use super::*;

    fn stored<T: Message + MessageName>(subject: &str, value: &T) -> StreamMessage {
        let mut headers = async_nats::HeaderMap::new();
        headers.insert(TROGON_EVENT_TYPE, T::FULL_NAME);
        StreamMessage {
            subject: subject.to_owned().into(),
            sequence: 1,
            headers,
            time: async_nats::datetime::now(),
            payload: value.encode_to_vec().into(),
        }
    }

    #[test]
    fn enrollment_accepts_only_one_bound_connection_and_its_optional_catalog_release() {
        let mut reserved = ConnectionReserved::default();
        reserved.connection_id.get_or_insert_default().value = "current".into();
        reserved
            .resource_parent
            .get_or_insert_default()
            .project_id
            .get_or_insert_default()
            .value = "project".into();
        let pin = reserved.connector_release_ref.get_or_insert_default();
        pin.resource_parent
            .get_or_insert_default()
            .connector_id
            .get_or_insert_default()
            .value = "test".into();
        pin.release_id.get_or_insert_default().value = "one".into();
        pin.definition_digest.get_or_insert_default().value = vec![3; 32];
        let mut published = ConnectorReleasePublished {
            resource_parent: pin.resource_parent.clone(),
            release_id: pin.release_id.clone(),
            definition_digest: pin.definition_digest.clone(),
            ..Default::default()
        };
        let mut active = ConnectionActivated {
            resource_parent: reserved.resource_parent.clone(),
            connection_id: reserved.connection_id.clone(),
            ..Default::default()
        };
        active
            .configuration
            .get_or_insert_default()
            .configuration
            .get_or_insert_default()
            .connector_release_ref = reserved.connector_release_ref.clone();
        let subject = "connections.project.current";
        let catalog = "catalog.74657374.6f6e65";
        let mut entries = [
            stored(catalog, &published),
            stored(subject, &reserved),
            stored(subject, &active),
        ];
        assert!(matches_enrollment(&entries, "current"));
        assert!(matches_enrollment(&entries[1..], "current"));
        assert!(!matches_enrollment(&entries, "other"));
        assert!(!matches_enrollment(&entries[..2], "current"));
        let mut revoked = ConnectionRevoked {
            resource_parent: reserved.resource_parent.clone(),
            connection_id: reserved.connection_id.clone(),
            ..Default::default()
        };
        let [release, first, second] = &entries;
        let removed = |last| [release.clone(), first.clone(), second.clone(), last];
        let events = removed(stored(subject, &revoked));
        assert!(matches_enrollment(&events, "current"));
        assert!(matches_enrollment(&events[1..], "current"));
        assert!(!matches_enrollment(&events[2..], "current"));
        assert!(!matches_enrollment(&removed(stored(subject, &active)), "current"));
        revoked.connection_id.get_or_insert_default().value = "other".into();
        assert!(!matches_enrollment(&removed(stored(subject, &revoked)), "current"));
        entries[0] = stored("catalog.other.6f6e65", &published);
        assert!(!matches_enrollment(&entries, "current"));
        published.definition_digest.get_or_insert_default().value = vec![4; 32];
        entries[0] = stored(catalog, &published);
        assert!(!matches_enrollment(&entries, "current"));
        reserved.connection_id.get_or_insert_default().value = "other".into();
        entries[1] = stored(subject, &reserved);
        assert!(!matches_enrollment(&entries[1..], "current"));
    }

    #[test]
    fn egress_ledger_keeps_only_policy_event_types() {
        use trogonai_connection_types_proto::trogonai::policy::egress_permissions::v1alpha1::{
            EgressPermissionCleared, EgressPermissionInitialized, EgressPermissionSet,
        };
        let subject = "policy.egress.workload.private";
        for (entry, name) in [
            (
                stored(subject, &EgressPermissionInitialized::default()),
                "EgressPermissionInitialized",
            ),
            (stored(subject, &EgressPermissionSet::default()), "EgressPermissionSet"),
            (
                stored(subject, &EgressPermissionCleared::default()),
                "EgressPermissionCleared",
            ),
        ] {
            let row = describe("MODEL_EGRESS", &entry);
            assert_eq!(serde_json::to_value(&row).unwrap(), json!({ "event": name }));
            assert_eq!(describe("MODEL_PERMISSIONS", &entry).event, "UnknownEvent");
        }
    }

    #[test]
    fn claim_ledger_excludes_provider_identity_and_claim_references() {
        use trogonai_connections_proto::account_claims::v1alpha1::{
            ProviderAccountBound, ProviderAccountHeld, ProviderAccountReleased, ProvisionedAccountHeld,
        };
        let subject = "providerclaims.project.private";
        let mut held = ProviderAccountHeld::default();
        held.claim_id.get_or_insert_default().value = "private".into();
        for (entry, name) in [
            (stored(subject, &held), "ProviderAccountHeld"),
            (
                stored(subject, &ProviderAccountBound::default()),
                "ProviderAccountBound",
            ),
            (
                stored(subject, &ProviderAccountReleased::default()),
                "ProviderAccountReleased",
            ),
            (
                stored(subject, &ProvisionedAccountHeld::default()),
                "ProvisionedAccountHeld",
            ),
        ] {
            let row = describe("PROVIDER_CLAIMS", &entry);
            assert_eq!(serde_json::to_value(&row).unwrap(), json!({ "event": name }));
            assert_eq!(describe("MODEL_PERMISSIONS", &entry).event, "UnknownEvent");
        }
    }

    #[test]
    fn permission_ledger_reports_only_known_events_and_operations() {
        use trogonai_policy_proto::connection_permissions::v1alpha1::{
            ConnectionPermissionCleared, ConnectionPermissionInitialized, ConnectionPermissionSet,
        };
        for (entry, event, operation) in [
            (
                stored(
                    "modelpermissions.models.workload.00000005",
                    &ConnectionPermissionInitialized::default(),
                ),
                "ConnectionPermissionInitialized",
                "models",
            ),
            (
                stored(
                    "modelpermissions.grant.workload.00000005",
                    &ConnectionPermissionSet::default(),
                ),
                "ConnectionPermissionSet",
                "responses",
            ),
            (
                stored(
                    "modelpermissions.key.workload.00000005",
                    &ConnectionPermissionCleared::default(),
                ),
                "ConnectionPermissionCleared",
                "key",
            ),
        ] {
            let row = describe("MODEL_PERMISSIONS", &entry);
            assert_eq!(row.event, event);
            assert_eq!(row.operation, Some(operation));
            assert!(!serde_json::to_string(&row).unwrap().contains("workload"));
            assert_eq!(describe("GRANTS", &entry).event, "UnknownEvent");
        }
        let bad = stored(
            "modelpermissions.private.workload.00000005",
            &ConnectionPermissionSet::default(),
        );
        let row = describe("MODEL_PERMISSIONS", &bad);
        assert!(row.operation.is_none());
        assert!(!serde_json::to_string(&row).unwrap().contains("private"));
    }

    #[test]
    fn account_and_grant_labels_come_from_the_stream_codec() {
        let bytes = ConnectionReserved::default().encode_to_vec();
        let reserved = EventData::new(ConnectionReserved::FULL_NAME, &bytes);
        assert_eq!(project("ACCOUNTS", "", reserved).event, "ConnectionReserved");
        assert_eq!(project("GRANTS", "", reserved).event, "UnknownEvent");

        let mut active = ConnectionGrantActivated::default();
        let grant = format!("grant-{}", uuid::Uuid::new_v4());
        active.grant_id.get_or_insert_default().value.clone_from(&grant);
        let bytes = active.encode_to_vec();
        let data = EventData::new(ConnectionGrantActivated::FULL_NAME, &bytes);
        let row = project("GRANTS", "", data);
        assert_eq!(row.event, "ConnectionGrantActivated");
        assert_eq!(row.correlation, Some(correlation(&grant)));
        assert_eq!(row.operation, Some("responses"));
        assert_eq!(operation("models"), Some("models"));
        assert_eq!(operation("key"), Some("key"));
        assert_eq!(operation("grant-foreign"), None);
    }

    #[test]
    fn completed_http_does_not_mean_success_and_denials_have_no_http_status() {
        let mut model = ModelInferenceUse::default();
        model
            .grant_ref
            .get_or_insert_default()
            .grant_id
            .get_or_insert_default()
            .value = "models".into();
        let mut fact = ConnectionAuditFact {
            authorization: Some(Authorization::ModelInference(Box::new(model))),
            fact: Some(Fact::Accepted(Box::default())),
            ..Default::default()
        };
        fact.invocation_id.get_or_insert_default().value = "invocation".into();
        let read =
            |fact: &ConnectionAuditFact| project("CONNECTION_AUDIT", "", EventData::new("", &fact.encode_to_vec()));
        let accepted = read(&fact);
        assert_eq!(accepted.event, "ConnectionUseAccepted");
        assert_eq!(accepted.operation, Some("models"));
        assert_eq!(accepted.correlation, Some(correlation("invocation")));
        fact.fact = Some(Fact::Completed(Box::new(ConnectionUseCompleted {
            result: ConnectionUseResult::Completed.into(),
            provider_status_code: Some(429),
            ..Default::default()
        })));
        let completed = read(&fact);
        assert_eq!(completed.event, "ConnectionUseCompleted");
        assert_eq!(completed.outcome, Some("completed"));
        assert_eq!(completed.http_status, Some(429));
        assert_eq!(completed.correlation, accepted.correlation);
        fact.fact = Some(Fact::Denied(Box::new(ConnectionUseDenied {
            result: ConnectionUseResult::NotPermitted.into(),
            ..Default::default()
        })));
        let denied = read(&fact);
        assert_eq!(denied.event, "ConnectionUseDenied");
        assert_eq!(denied.outcome, Some("not_permitted"));
        assert_eq!(denied.http_status, None);
    }

    #[test]
    fn claim_and_terminal_share_a_relay_reference_without_exposing_payload_strings() {
        let project_relay = |name: &str, bytes: &[u8]| {
            project(
                "CONNECTOR_RELAY_JOURNAL",
                "journal.private",
                EventData::new(name, bytes),
            )
        };
        let claim = br#"{"Claimed":{"tenant":"tenant","grant_project":"project","grant":"grant","invocation":"invocation","binding_id":"binding","owner_fence":1,"restore_epoch":1}}"#;
        let row = project_relay("trogonai.connector.relay.v1alpha1.InvocationClaimed", claim);
        assert_eq!(row.event, "InvocationClaimed");
        assert_eq!(row.operation, Some("responses"));
        assert_eq!(row.correlation, Some(correlation("invocation")));
        assert_eq!(row.relay, Some(correlation("journal.private")));
        let terminal = br#"{"Terminal":{"Completed":{"event_id":"id","owner_fence":1,"restore_epoch":1,"result":"PROVIDER_RESPONSE_REJECTED","response_bytes":0,"provider_status":403}}}"#;
        let end = project_relay(RELAY_TERMINAL_EVENT_TYPE, terminal);
        assert_eq!(end.event, "InvocationTerminal");
        assert_eq!(end.outcome, Some("provider_response_rejected"));
        assert_eq!(end.http_status, Some(403));
        assert_eq!(end.relay, row.relay);

        let unknown = br#"{"Terminal":{"Completed":{"event_id":"id","owner_fence":1,"restore_epoch":1,"result":"private","response_bytes":0,"provider_status":999}}}"#;
        let end = project_relay(RELAY_TERMINAL_EVENT_TYPE, unknown);
        assert_eq!(end.outcome, Some("unknown"));
        assert!(end.http_status.is_none());
        for bad in [claim.as_slice(), b"invalid"] {
            let row = project_relay(RELAY_TERMINAL_EVENT_TYPE, bad);
            assert_eq!(row.event, "UnknownEvent");
            assert_eq!(row.relay, end.relay);
            assert!(row.correlation.is_none());
        }
    }

    #[test]
    fn journal_keeps_fences_and_unsent_or_uncertain_outcomes_without_free_text() {
        let mut message = StreamMessage {
            subject: "journal.private".into(),
            sequence: 1,
            headers: async_nats::HeaderMap::new(),
            time: async_nats::datetime::now(),
            payload: bytes::Bytes::new(),
        };
        for (name, body, outcome) in [
            (
                "AcceptanceRecorded",
                r#"{"event_id":"id","acknowledged_event_id":"id","stream":"audit","sequence":1,"invocation_id":"invocation","correlation_id":"private","owner_fence":1,"restore_epoch":1}"#,
                None,
            ),
            ("SendIntent", r#"{"owner_fence":1,"restore_epoch":1}"#, None),
            ("OwnerFenced", r#"{"owner_fence":2,"restore_epoch":1}"#, None),
            (
                "InvocationTerminal",
                r#"{"NotSent":{"event_id":"id","owner_fence":1,"restore_epoch":1,"reason":"private"}}"#,
                Some("not_sent"),
            ),
            (
                "InvocationTerminal",
                r#"{"OutcomeUnknown":{"event_id":"id","owner_fence":1,"restore_epoch":1,"reason":"private"}}"#,
                Some("provider_outcome_unknown"),
            ),
        ] {
            let variant = if name == "InvocationTerminal" { "Terminal" } else { name };
            let kind = format!("trogonai.connector.relay.v1alpha1.{name}");
            message.headers.insert(TROGON_EVENT_TYPE, kind.as_str());
            message.payload = format!(r#"{{"{variant}":{body}}}"#).into();
            let row = describe("CONNECTOR_RELAY_JOURNAL", &message);
            assert_eq!(row.event, name);
            assert_eq!(row.outcome, outcome);
            assert_eq!(row.relay, Some(correlation("journal.private")));
            assert!(!serde_json::to_string(&row).unwrap().contains("private"));
        }
        message.headers.append(TROGON_EVENT_TYPE, "ambiguous");
        assert_eq!(describe("CONNECTOR_RELAY_JOURNAL", &message).event, "UnknownEvent");
    }
}
