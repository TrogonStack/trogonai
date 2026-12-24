//! Byte-equality tests for the JSON documents `config` prints.

use std::path::PathBuf;
use std::sync::Arc;

use serde_json::Value;
use trogonai_harness_host::MapEnvironment;
use trogonai_harness_host::memory::{FixedClock, FixedTimer, MemoryFileSystem, SequentialEntropy};
use trogonai_harness_types::OutputFormat;

use trogonai_harness_config::settings_registry::SETTINGS;

use super::{CommandError, Driver, Operation, ReadScope, Request};

fn driver(project_settings: &str) -> Driver {
    let clock = FixedClock::new();
    Driver {
        environment: Arc::new(MapEnvironment::new()),
        files: Arc::new(MemoryFileSystem::new().with_file("/ws/.trogonai-agent.json", project_settings)),
        clock: Arc::new(clock.clone()),
        timer: Arc::new(FixedTimer::on(clock)),
        entropy: Arc::new(SequentialEntropy::new()),
        workspace: PathBuf::from("/ws"),
    }
}

fn document(driver: &Driver, operation: Operation, scope: ReadScope) -> Result<Value, CommandError> {
    futures_executor::block_on(driver.execute(Request {
        operation,
        scope,
        format: OutputFormat::Json,
    }))
}

#[test]
fn a_listed_project_entry_serializes_to_the_bytes_the_json_macro_produced() {
    let value = document(
        &driver(r#"{"max_agent_steps":5,"mystery":1}"#),
        Operation::List,
        ReadScope::Project,
    )
    .unwrap();

    assert_eq!(
        serde_json::to_string(&value).unwrap(),
        r#"{"kind":"config","entries":[{"key":"max_agent_steps","value":5,"origin":"project","file":"/ws/.trogonai-agent.json","effective":true,"invalid_or_ignored":false}],"unknown_keys":["mystery"],"diagnostics":[]}"#
    );
}

fn max_agent_steps() -> Operation {
    Operation::Get(
        SETTINGS
            .iter()
            .find(|setting| setting.key == "max_agent_steps")
            .unwrap(),
    )
}

#[test]
fn a_resolved_entry_serializes_to_the_bytes_the_json_macro_produced() {
    let value = document(
        &driver(r#"{"max_agent_steps":5}"#),
        max_agent_steps(),
        ReadScope::Resolved,
    )
    .unwrap();

    assert_eq!(
        serde_json::to_string(&value).unwrap(),
        r#"{"kind":"config","entries":[{"key":"max_agent_steps","value":5,"origin":"project","file":"/ws/.trogonai-agent.json"}],"unknown_keys":[],"diagnostics":[]}"#
    );
}

#[test]
fn a_default_entry_serializes_to_the_bytes_the_json_macro_produced() {
    let value = document(&driver("{}"), max_agent_steps(), ReadScope::Resolved).unwrap();
    let text = serde_json::to_string(&value).unwrap();

    assert!(
        text.starts_with(r#"{"kind":"config","entries":[{"key":"max_agent_steps","value":"#),
        "{text}"
    );
    assert!(
        text.ends_with(r#","origin":"default"}],"unknown_keys":[],"diagnostics":[]}"#),
        "{text}"
    );
}

#[test]
fn a_scoped_entry_serializes_to_the_bytes_the_json_macro_produced() {
    let value = document(
        &driver(r#"{"max_agent_steps":5}"#),
        max_agent_steps(),
        ReadScope::Project,
    )
    .unwrap();

    assert_eq!(
        serde_json::to_string(&value).unwrap(),
        r#"{"kind":"config","entries":[{"key":"max_agent_steps","value":5,"origin":"project","file":"/ws/.trogonai-agent.json","invalid_or_ignored":false}],"unknown_keys":[],"diagnostics":[]}"#
    );
}
