use trogonai_harness_mcp::runtime::{RuntimeError, ValidationResult};

use super::*;

struct Holding(&'static [&'static str]);

#[async_trait::async_trait(?Send)]
impl DynamicToolAdmission for Holding {
    async fn has(&self, name: &str, _access: Access<'_>) -> bool {
        self.0.contains(&name)
    }

    async fn validate(
        &self,
        _name: &str,
        _arguments_json: &str,
        _access: Access<'_>,
    ) -> Result<ValidationResult, RuntimeError> {
        Ok(ValidationResult::Valid)
    }
}

fn named(name: &str) -> ToolName {
    ToolName::new(name).expect("valid tool name")
}

#[test]
fn an_advertised_name_the_runtime_holds_is_available() {
    let registry = Registry::new();
    let name = named("docs__search");

    assert!(futures_executor::block_on(dynamic_mcp_tool_available(
        &registry,
        &name,
        std::slice::from_ref(&name),
        Some(&Holding(&["docs__search"])),
        Access::Unrestricted,
    )));
}

#[test]
fn a_name_that_was_never_advertised_is_not_available() {
    let registry = Registry::new();
    let name = named("docs__search");

    assert!(!futures_executor::block_on(dynamic_mcp_tool_available(
        &registry,
        &name,
        &[],
        Some(&Holding(&["docs__search"])),
        Access::Unrestricted,
    )));
}

#[test]
fn an_advertised_name_the_runtime_dropped_is_not_available() {
    let registry = Registry::new();
    let name = named("docs__search");

    assert!(!futures_executor::block_on(dynamic_mcp_tool_available(
        &registry,
        &name,
        std::slice::from_ref(&name),
        Some(&Holding(&[])),
        Access::Unrestricted,
    )));
}

#[test]
fn with_no_runtime_to_ask_nothing_is_available() {
    let registry = Registry::new();
    let name = named("docs__search");

    assert!(
        !futures_executor::block_on(dynamic_mcp_tool_available(
            &registry,
            &name,
            std::slice::from_ref(&name),
            None,
            Access::Unrestricted,
        )),
        "a tool trogonai cannot confirm is a tool trogonai does not describe"
    );
}
