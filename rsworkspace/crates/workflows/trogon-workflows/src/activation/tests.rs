use std::cell::Cell;

use serde_json::json;

use super::*;

fn event() -> Event {
    Event {
        source: "monitor.alert".into(),
        id: "delivery-1".into(),
        payload: json!({
            "action": "raised",
            "alert": {"id": 71, "muted": false, "message": "latency"},
            "detail": "untrusted",
        }),
        approval: None,
    }
}

#[test]
fn exact_and_alternative_filters_are_typed_and_require_all_paths() -> Result<()> {
    let on: On = serde_json::from_value(json!({
        "source":"monitor.alert",
        "filters":{"action":["raised","repeated"], "alert.muted":false},
        "inputs":{"number":"alert.id","text":"alert.message"}
    }))?;
    let mut delivery = event();
    assert_eq!(on.inputs(&delivery, &Envelope)?, json!({"number":71,"text":"latency"}));
    delivery.payload["action"] = json!("repeated");
    assert!(on.matches(&delivery)?);
    for value in [json!("false"), json!(true), Value::Null] {
        delivery.payload["alert"]["muted"] = value;
        assert!(!on.matches(&delivery)?);
    }
    delivery.payload = json!({"action":"raised"});
    assert!(!on.matches(&delivery)?);
    delivery = event();
    delivery.source = "other.alert".into();
    assert!(!on.matches(&delivery)?);
    Ok(())
}

#[test]
fn envelope_checks_transport_identity_and_preserves_approval() -> Result<()> {
    let headers = HeaderMap::new();
    let mut delivery = event();
    delivery.approval = Some(Approval {
        revision: "v2".into(),
        subject: "Alert 71".into(),
    });
    let body = serde_json::to_vec(&delivery)?;
    assert_eq!(Envelope.decode(&delivery.id, &headers, &body)?, Some(delivery));
    assert!(Envelope.decode("unrelated", &headers, &body).is_err());
    Ok(())
}

#[test]
fn malformed_events_and_manual_namespace_cannot_be_delivered() -> Result<()> {
    let on: On = serde_json::from_value(json!({"source":"monitor.alert"}))?;
    for (source, id, subject, revision) in [
        ("manual", "id", "alert", "v1"),
        ("", "id", "alert", "v1"),
        ("monitor.alert", " ", "alert", "v1"),
        ("monitor.alert", "id", "", "v1"),
        ("monitor.alert", "id", "alert", " "),
        ("monitor.alert", "id", "alert", "v1\n"),
    ] {
        let delivery = Event {
            source: source.into(),
            id: id.into(),
            payload: json!({}),
            approval: Some(Approval {
                subject: subject.into(),
                revision: revision.into(),
            }),
        };
        assert!(on.matches(&delivery).is_err());
        assert!(
            Envelope
                .decode(id, &HeaderMap::new(), &serde_json::to_vec(&delivery)?)
                .is_err()
        );
    }
    Ok(())
}

#[test]
fn invalid_rules_fail_before_activation() -> Result<()> {
    for invalid in [
        json!({"source":"manual"}),
        json!({"source":"monitor.alert","filters":{"state":[]}}),
        json!({"source":"monitor.alert","filters":{"state":[1,null]}}),
        json!({"source":"monitor.alert","filters":{"state":{"value":false}}}),
        json!({"source":"monitor.alert","inputs":{"id":"alert..id"}}),
        json!({"source":"monitor.alert","context":{"detail":""}}),
        json!({"source":"monitor.alert","inputs":{"id":"alert.id"},"context":{"id":"detail"}}),
    ] {
        assert!(serde_json::from_value::<On>(invalid)?.validate().is_err());
    }
    assert!(serde_json::from_str::<On>(r#"{"source":"monitor.alert","context":{"x":"a","x":"b"}}"#).is_err());
    Ok(())
}

struct Resolver(Cell<usize>);

impl Connector for Resolver {
    fn identity(&self) -> Value {
        json!("monitor")
    }

    fn decode(&self, id: &str, headers: &HeaderMap, body: &[u8]) -> Result<Option<Event>> {
        Envelope.decode(id, headers, body)
    }

    fn resolve(&self, event: &Event, key: &str) -> Result<Value> {
        self.0.set(self.0.get() + 1);
        ensure!(event.id == "delivery-1" && key == "detail");
        Ok(json!("trusted detail"))
    }
}

#[test]
fn context_is_resolved_once_and_never_taken_from_payload() -> Result<()> {
    let on: On = serde_json::from_value(json!({
        "source":"monitor.alert","inputs":{"id":"alert.id"},
        "context":{"a":"detail","b":"detail"}
    }))?;
    let connector = Resolver(Cell::new(0));
    assert_eq!(on.input_names().collect::<Vec<_>>(), ["id", "a", "b"]);
    assert!(on.inputs(&event(), &Envelope).is_err());
    assert_eq!(
        on.inputs(&event(), &connector)?,
        json!({"id":71,"a":"trusted detail","b":"trusted detail"})
    );
    assert_eq!(connector.0.get(), 1);
    Ok(())
}

#[test]
fn invalid_or_unmatched_payload_never_requests_context() -> Result<()> {
    let on: On = serde_json::from_value(json!({
        "source":"monitor.alert","filters":{"action":"raised"},
        "inputs":{"id":"alert.id"},"context":{"data":"detail"}
    }))?;
    let connector = Resolver(Cell::new(0));
    for payload in [
        json!({"action":"resolved","alert":{"id":71}}),
        json!({"action":"raised","alert":{"id":[]}}),
        json!({"action":"raised"}),
    ] {
        let delivery = Event { payload, ..event() };
        assert!(on.inputs(&delivery, &connector).is_err());
    }
    assert_eq!(connector.0.get(), 0);
    Ok(())
}
