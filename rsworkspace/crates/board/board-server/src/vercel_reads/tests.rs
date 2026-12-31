use trogonai_board_threads_proto::threads::v1::ConnectorOrigin;

use board_runtime::gateway_ingress::slack::SlackSourceConfig;

use super::{VercelSlackSources, connector_origin_json};

fn slack_sources() -> VercelSlackSources {
    let ingress = crate::gateway_ingress::config_from_json(
        r#"[{
            "source":"slack", "integrationId":"support", "streamName":"SLACK_support",
            "subjectPrefix":"slack-support", "connectorWorkloadId":"slack-workload"
        }]"#,
    )
    .expect("configured Slack integration");
    let slack = SlackSourceConfig::from_json(
        r#"[{
            "integrationId":"support", "teamId":"T0123", "connectorKey":"slack-support", "botId":"B0123"
        }]"#,
    )
    .expect("configured Slack team");
    VercelSlackSources::from_ingress(&ingress, &slack)
}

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
    let view = connector_origin_json(
        &origin(Some("1730000000.000100/1730000005.000000")),
        &slack_sources(),
        "slack-workload+slack-support:user:U0123",
        Some("slack-support"),
    );
    assert_eq!(view["context"], "1730000000.000100");
}

#[test]
fn connector_origin_context_leaves_other_connector_context_unchanged() {
    let context = "1730000000.000100/1730000005.000000";
    let view = connector_origin_json(
        &origin(Some(context)),
        &slack_sources(),
        "other-workload+slack-support:user:U0123",
        Some("slack-support"),
    );
    assert_eq!(view["context"], context);
}
