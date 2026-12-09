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
    assert_eq!(binding.subject_filter(), "slack-support.>");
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
