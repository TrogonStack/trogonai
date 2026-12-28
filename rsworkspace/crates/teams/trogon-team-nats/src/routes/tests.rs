use super::event::RouteEvent;

#[test]
fn missing_route_is_not_a_mesh_decision() {
    let missing =
        r#"{"revision":2,"project":"shop","team":"checkout","actor":"admin","request_id":"one","at_unix_ms":1}"#;
    assert!(serde_json::from_str::<RouteEvent>(missing).is_err());
    let mesh = r#"{"revision":2,"project":"shop","team":"checkout","actor":"admin","request_id":"one","at_unix_ms":1,"supervisor":null}"#;
    assert!(serde_json::from_str::<RouteEvent>(mesh).is_ok_and(|event| event.supervisor.is_none()));
}
