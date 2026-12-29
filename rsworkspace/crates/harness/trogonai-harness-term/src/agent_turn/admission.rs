//! The checks a grouped call passes again before it runs.

use async_trait::async_trait;
use trogonai_harness_agent::runtime_deps::{
    ToolAvailability, ToolCallValidation, ToolCallValidator, ToolInquiryFailedError,
};
use trogonai_harness_agent::tool_preparation::CallClassifier;
use trogonai_harness_tooling::Registry;
use trogonai_harness_types::ToolCall;

use super::AgentTurn;

/// What the registry says of `call`, without staging anything with the host.
fn validation(registry: &Registry, call: &ToolCall) -> ToolCallValidation {
    let Some(tool) = registry.get(&call.name) else {
        return ToolCallValidation::NotRegistered;
    };
    let Ok(arguments) = serde_json::from_str(&call.arguments_json) else {
        return ToolCallValidation::Failure("tool arguments were not valid JSON".to_owned());
    };
    match tool.validate(&arguments) {
        Ok(()) => ToolCallValidation::Valid,
        Err(error) => ToolCallValidation::Failure(error),
    }
}

#[async_trait(?Send)]
impl ToolCallValidator for AgentTurn<'_> {
    async fn validate(&self, call: &ToolCall) -> Result<ToolCallValidation, ToolInquiryFailedError> {
        Ok(validation(&self.registry, call))
    }
}

#[async_trait(?Send)]
impl ToolAvailability for AgentTurn<'_> {
    async fn unavailable(&self, call: &ToolCall) -> Result<Option<String>, ToolInquiryFailedError> {
        CallClassifier::availability(self, call)
            .await
            .map(|refusal| refusal.map(|refusal| refusal.model_output))
            .map_err(|error| ToolInquiryFailedError::new(error.to_string()))
    }
}

#[cfg(test)]
mod tests;
