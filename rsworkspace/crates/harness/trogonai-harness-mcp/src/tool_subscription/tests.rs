use super::*;

fn parse(frame: &str) -> Value {
    serde_json::from_str(frame).expect("the fixture is JSON")
}

#[test]
fn a_request_opens_only_the_filters_it_names() {
    let request = build_listen_request(
        7,
        &Filters {
            tools_list_changed: true,
            ..Filters::default()
        },
        "0.1.0",
    );
    assert!(request.contains(r#""method":"subscriptions/listen""#), "{request}");
    assert!(request.contains(r#""toolsListChanged":true"#), "{request}");
    assert!(!request.contains("resources"), "{request}");
    assert!(!request.contains("prompts"), "{request}");
}

#[test]
fn a_parsed_notification_keeps_the_identity_the_server_gave_it() {
    let filters = Filters {
        tools_list_changed: true,
        ..Filters::default()
    };
    let acknowledged = parse(concat!(
        r#"{"jsonrpc":"2.0","method":"notifications/subscriptions/acknowledged","params":"#,
        r#"{"_meta":{"io.modelcontextprotocol/subscriptionId":7},"notifications":{"toolsListChanged":true}}}"#,
    ));
    let ack = parse_notification(&acknowledged, &filters).expect("a notification");
    assert_eq!(ack.kind, NotificationKind::SubscriptionAcknowledged);
    assert_eq!(ack.subscription_id, Some(7));

    let changed = parse(concat!(
        r#"{"jsonrpc":"2.0","method":"notifications/tools/list_changed","params":"#,
        r#"{"_meta":{"io.modelcontextprotocol/subscriptionId":7}}}"#,
    ));
    let event = parse_notification(&changed, &filters).expect("a notification");
    assert_eq!(event.kind, NotificationKind::ToolsListChanged);
    assert_eq!(event.subscription_id, Some(7));
}

#[test]
fn the_complete_filter_set_survives_the_request_and_the_acknowledgement() {
    let uris = ["custom://one", "file:///two"];
    let filters = Filters {
        tools_list_changed: true,
        resources_list_changed: true,
        prompts_list_changed: true,
        elicitation_complete: false,
        resource_subscriptions: &uris,
    };
    let request = build_listen_request(9, &filters, "0.1.0");
    assert!(request.contains(r#""resourcesListChanged":true"#), "{request}");
    assert!(request.contains(r#""promptsListChanged":true"#), "{request}");
    assert!(
        request.contains(r#""resourceSubscriptions":["custom://one","file:///two"]"#),
        "{request}"
    );

    let acknowledged = parse(concat!(
        r#"{"jsonrpc":"2.0","method":"notifications/subscriptions/acknowledged","params":"#,
        r#"{"_meta":{"io.modelcontextprotocol/subscriptionId":9},"notifications":"#,
        r#"{"toolsListChanged":true,"resourcesListChanged":true,"promptsListChanged":true,"#,
        r#""resourceSubscriptions":["custom://one","file:///two"]}}}"#,
    ));
    assert_eq!(
        parse_notification(&acknowledged, &filters)
            .expect("a notification")
            .kind,
        NotificationKind::SubscriptionAcknowledged,
    );

    let updated = parse(concat!(
        r#"{"jsonrpc":"2.0","method":"notifications/resources/updated","params":"#,
        r#"{"_meta":{"io.modelcontextprotocol/subscriptionId":9},"uri":"custom://one"}}"#,
    ));
    let event = parse_notification(&updated, &filters).expect("a notification");
    assert_eq!(event.kind, NotificationKind::ResourceUpdated);
    assert_eq!(event.resource_uri, Some("custom://one"));
}

#[test]
fn an_acknowledgement_that_is_not_the_exact_grant_is_refused() {
    let filters = Filters {
        tools_list_changed: true,
        ..Filters::default()
    };
    let cases = [
        concat!(
            r#"{"jsonrpc":"2.0","method":"notifications/subscriptions/acknowledged","params":"#,
            r#"{"_meta":{"io.modelcontextprotocol/subscriptionId":7,"extension":true},"notifications":{}}}"#,
        ),
        concat!(
            r#"{"jsonrpc":"2.0","method":"notifications/subscriptions/acknowledged","params":"#,
            r#"{"_meta":{"io.modelcontextprotocol/subscriptionId":7},"notifications":{"resourcesListChanged":true}}}"#,
        ),
        concat!(
            r#"{"jsonrpc":"2.0","method":"notifications/subscriptions/acknowledged","params":"#,
            r#"{"_meta":{"io.modelcontextprotocol/subscriptionId":7},"notifications":{"toolsListChanged":false}}}"#,
        ),
    ];
    for frame in cases {
        let value = parse(frame);
        let parsed = parse_notification(&value, &filters).expect("a notification");
        assert_eq!(parsed.kind, NotificationKind::SubscriptionFilterUnsupported, "{frame}");
        assert_eq!(parsed.subscription_id, Some(7), "{frame}");
    }
}

#[test]
fn a_notification_nobody_subscribed_to_is_nothing_in_particular() {
    let filters = Filters::default();
    let changed = parse(r#"{"jsonrpc":"2.0","method":"notifications/tools/list_changed"}"#);
    assert_eq!(
        parse_notification(&changed, &filters).expect("a notification").kind,
        NotificationKind::Other,
    );
    let unknown = parse(r#"{"jsonrpc":"2.0","method":"notifications/something/else"}"#);
    assert_eq!(
        parse_notification(&unknown, &filters).expect("a notification").kind,
        NotificationKind::Other,
    );
    assert_eq!(parse_notification(&parse("[]"), &filters), None);
    assert_eq!(
        parse_notification(&parse(r#"{"jsonrpc":"1.0","method":"x"}"#), &filters),
        None,
    );
}

#[test]
fn a_cancellation_names_the_request_it_ends() {
    let cancelled = parse(r#"{"jsonrpc":"2.0","method":"notifications/cancelled","params":{"requestId":7}}"#);
    let parsed = parse_notification(&cancelled, &Filters::default()).expect("a notification");
    assert_eq!(parsed.kind, NotificationKind::SubscriptionCancelled);
    assert_eq!(parsed.cancelled_request_id, Some(7));
}

#[test]
fn a_listen_response_has_to_complete_the_request_it_answers() {
    assert_eq!(
        validate_listen_response(
            concat!(
                r#"{"jsonrpc":"2.0","id":7,"result":{"resultType":"complete","#,
                r#""_meta":{"io.modelcontextprotocol/subscriptionId":7}}}"#,
            ),
            7,
        ),
        Ok(()),
    );
    assert_eq!(
        validate_listen_response(
            concat!(
                r#"{"jsonrpc":"2.0","id":7,"result":{"resultType":"complete","#,
                r#""_meta":{"io.modelcontextprotocol/subscriptionId":8}}}"#,
            ),
            7,
        ),
        Err(InvalidSubscriptionResponseError),
    );
}

#[test]
fn a_subscription_that_asks_for_nothing_asks_for_nothing() {
    assert!(!Filters::default().any());
    assert!(
        Filters {
            elicitation_complete: true,
            ..Filters::default()
        }
        .any()
    );
    assert!(
        Filters {
            resource_subscriptions: &["custom://one"],
            ..Filters::default()
        }
        .any()
    );
}
