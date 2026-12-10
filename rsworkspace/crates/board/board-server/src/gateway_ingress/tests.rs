use super::*;

struct EmptyEnv;

impl ReadEnv for EmptyEnv {
    fn var(&self, _key: &str) -> Result<String, std::env::VarError> {
        Err(std::env::VarError::NotPresent)
    }
}

#[test]
fn unset_environment_disables_gateway_ingress() {
    let env = EmptyEnv;

    let config = config_from_env(&env).unwrap();

    assert!(config.is_empty());
}

#[test]
fn binding_json_uses_gateway_names_and_defaults() {
    let config = config_from_json(
        r#"[{
            "source":"slack",
            "integrationId":"support",
            "streamName":"SLACK_support",
            "subjectPrefix":"slack-support",
            "connectorWorkloadId":"board-slack-support"
        }]"#,
    )
    .unwrap();

    assert_eq!(config.bindings.len(), 1);
    let binding = &config.bindings[0];
    assert_eq!(binding.integration.to_string(), "slack/support");
    assert_eq!(binding.consumer_name, "board-slack-support");
    assert_eq!(binding.ack_wait, Duration::from_secs(30));
    assert_eq!(binding.max_deliver, 5);
    assert_eq!(binding.nak_delay, Duration::from_secs(2));
    assert_eq!(binding.poison_retention, Duration::from_secs(30 * 24 * 60 * 60));
    assert_eq!(binding.subject_filter(), "slack-support.>");
}

#[test]
fn binding_json_sets_poison_retention_in_days() {
    let binding = |days: &str| {
        config_from_json(&format!(
            r#"[{{
                "source":"slack",
                "integrationId":"support",
                "streamName":"SLACK_support",
                "subjectPrefix":"slack-support",
                "connectorWorkloadId":"board-slack-support",
                "poisonRetentionDays":{days}
            }}]"#
        ))
    };

    assert_eq!(
        binding("7").unwrap().bindings[0].poison_retention,
        Duration::from_secs(7 * 24 * 60 * 60)
    );
    assert!(binding("0").is_err());
    assert!(binding("18446744073709551615").is_err());
}

#[test]
fn github_binding_json_uses_gateway_names_and_defaults() {
    let config = config_from_json(
        r#"[{
            "source":"github",
            "integrationId":"platform",
            "streamName":"GITHUB_platform",
            "subjectPrefix":"github-platform",
            "connectorWorkloadId":"board-github-platform"
        }]"#,
    )
    .unwrap();

    assert_eq!(config.bindings.len(), 1);
    let binding = &config.bindings[0];
    assert_eq!(binding.integration.source(), "github");
    assert_eq!(binding.integration.integration_id(), "platform");
    assert_eq!(binding.stream_name, "GITHUB_platform");
    assert_eq!(binding.subject_prefix, "github-platform");
    assert_eq!(binding.connector_workload_id.as_str(), "board-github-platform");
    assert_eq!(binding.consumer_name, "board-github-platform");
    assert_eq!(binding.ack_wait, Duration::from_secs(30));
    assert_eq!(binding.max_deliver, 5);
    assert_eq!(binding.nak_delay, Duration::from_secs(2));
    assert!(binding.delivery_id_header.is_none());
    assert_eq!(binding.subject_filter(), "github-platform.>");
}

#[test]
fn binding_json_rejects_duplicate_integrations_and_bad_workloads() {
    let duplicate = r#"[
        {"source":"slack","integrationId":"support","streamName":"SLACK_support","subjectPrefix":"slack-support","connectorWorkloadId":"machine"},
        {"source":"slack","integrationId":"support","streamName":"SLACK_other","subjectPrefix":"slack-other","connectorWorkloadId":"machine"}
    ]"#;
    assert!(config_from_json(duplicate).is_err());

    let invalid_workload = r#"[{
        "source":"github",
        "integrationId":"platform",
        "streamName":"GITHUB_platform",
        "subjectPrefix":"github-platform",
        "connectorWorkloadId":""
    }]"#;
    assert!(config_from_json(invalid_workload).is_err());
}

#[test]
fn slack_team_json_supplies_connector_keys_and_bot_identities() {
    let slack = SlackSourceConfig::from_json(
        r#"[{
            "integrationId":"support",
            "teamId":"T0123",
            "connectorKey":"slack-support",
            "botUserId":"U0BOT",
            "botId":"B0BOT"
        }]"#,
    )
    .unwrap();

    let integration = board_domain::gateway_ingress::GatewayIntegration::new("slack", "support").unwrap();
    let team = slack.team(&integration, "T0123").unwrap();
    assert_eq!(team.connector_key(), "slack-support");
    assert!(team.is_bot_echo(Some("U0BOT"), None));
    assert!(team.is_bot_echo(None, Some("B0BOT")));
    assert!(!team.is_bot_echo(Some("U0123"), None));
}

#[test]
fn slack_config_must_cover_every_slack_binding() {
    let ingress = config_from_json(
        r#"[{
            "source":"slack",
            "integrationId":"support",
            "streamName":"SLACK_support",
            "subjectPrefix":"slack-support",
            "connectorWorkloadId":"board-slack-support"
        }]"#,
    )
    .unwrap();
    let missing = SlackSourceConfig::default();
    assert!(validate_slack_config(&ingress, &missing).is_err());

    let configured = SlackSourceConfig::from_json(
        r#"[{
            "integrationId":"support",
            "teamId":"T0123",
            "connectorKey":"slack-support",
            "botUserId":"U0BOT"
        }]"#,
    )
    .unwrap();
    assert!(validate_slack_config(&ingress, &configured).is_ok());
}

#[test]
fn slack_ingress_config_excludes_unregistered_sources() {
    let ingress = config_from_json(
        r#"[
            {"source":"slack","integrationId":"support","streamName":"SLACK_support","subjectPrefix":"slack-support","connectorWorkloadId":"machine"},
            {"source":"github","integrationId":"platform","streamName":"GITHUB_platform","subjectPrefix":"github-platform","connectorWorkloadId":"machine"}
        ]"#,
    )
    .unwrap();
    let slack = slack_ingress_config(&ingress);
    assert_eq!(slack.bindings.len(), 1);
    assert_eq!(slack.bindings[0].integration.source(), "slack");
}
