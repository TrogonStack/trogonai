use std::collections::BTreeMap;

use crate::process::ParentEnvironment;

use super::*;

#[test]
fn trogonai_is_announced_as_ai_agent() {
    assert_eq!(AgentIdentity::TROGONAI.variable(), "AI_AGENT");
    assert_eq!(AgentIdentity::TROGONAI.name(), "trogonai-agent");
    assert_eq!(
        AgentIdentity::TROGONAI.export_statement(),
        "export AI_AGENT=trogonai-agent; "
    );
}

#[test]
fn an_announced_name_replaces_another_agent_without_touching_the_rest() {
    let supplied = BTreeMap::from([
        ("AI_AGENT".to_owned(), "other-agent".to_owned()),
        ("TROGONAI_AGENT_FIXTURE".to_owned(), "retained".to_owned()),
    ]);
    let mut command = Command::new("env").with_only(supplied.clone());

    AgentIdentity::TROGONAI.announce_to(&mut command);

    assert_eq!(command.env.get("AI_AGENT").map(String::as_str), Some("trogonai-agent"));
    assert_eq!(
        command.env.get("TROGONAI_AGENT_FIXTURE").map(String::as_str),
        Some("retained")
    );
    assert_eq!(command.parent_environment, ParentEnvironment::Cleared);
    assert_eq!(supplied.get("AI_AGENT").map(String::as_str), Some("other-agent"));
}

#[test]
fn an_announced_name_keeps_the_parent_environment_a_command_inherits() {
    let mut command = Command::new("env");

    AgentIdentity::TROGONAI.announce_to(&mut command);

    assert_eq!(command.parent_environment, ParentEnvironment::Kept);
    assert_eq!(command.env.len(), 1);
}
