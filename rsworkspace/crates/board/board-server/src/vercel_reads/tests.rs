use trogonai_proto::board::threads::v1::ConnectorOrigin;

use super::connector_origin_json;

fn origin(context: Option<&str>) -> ConnectorOrigin {
    ConnectorOrigin {
        channel: Some("slack-support:T0123:C0123".into()),
        thread: "slack-support:T0123:C0123:1730000000.000100".into(),
        message: "1730000000.000100".into(),
        subthread: None,
        context: context.map(str::to_owned),
    }
}

#[test]
fn connector_origin_context_exposes_only_the_slack_edit_revision() {
    let view = connector_origin_json(&origin(Some("1730000000.000100/1730000005.000000")));
    assert_eq!(view["context"], "1730000000.000100");
}

#[test]
fn connector_origin_context_leaves_other_connector_context_unchanged() {
    let view = connector_origin_json(&origin(Some("Slack source context")));
    assert_eq!(view["context"], "Slack source context");
}
