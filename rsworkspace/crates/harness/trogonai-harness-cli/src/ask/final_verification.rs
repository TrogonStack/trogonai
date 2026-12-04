//! Per-invocation verification requested by the caller's contract file.

use serde_json::Value;
use trogonai_harness_agent::contract_gate::ContractSlot;
use trogonai_harness_host::CancelToken;
use trogonai_harness_types::ContentHash;
use trogonai_harness_types::contract::{CheckOutcome, ContractVerdict, TaskContract};

#[derive(Debug)]
pub(crate) struct LaunchContract {
    pub(crate) terms: TaskContract,
    pub(crate) verify_on_step_limit: bool,
}

impl LaunchContract {
    pub(crate) fn parse(text: &str) -> Result<Self, String> {
        // Existing files retain their exact derived IDs and validation errors.
        let original_error = match TaskContract::from_json(text) {
            Ok(terms) => {
                return Ok(Self {
                    terms,
                    verify_on_step_limit: false,
                });
            }
            Err(error) => error,
        };
        let Ok(Value::Object(mut fields)) = serde_json::from_str(text) else {
            return Err(original_error.to_string());
        };
        let Some(option) = fields.remove("verify_on_step_limit") else {
            return Err(original_error.to_string());
        };
        let verify_on_step_limit = option.as_bool().ok_or("verify_on_step_limit must be a boolean")?;
        if !trogonai_harness_types::json::is_strict_document(text) {
            return Err("contract must be a JSON document with unique keys".into());
        }
        // TaskContract derives an unnamed ID from the original document bytes.
        if fields.get("id").is_none_or(Value::is_null) {
            let digest = ContentHash::of(text.as_bytes()).to_string();
            fields.insert("id".into(), Value::from(format!("contract-{}", &digest[..12])));
        }
        let terms = TaskContract::from_json(&Value::Object(fields).to_string()).map_err(|error| error.to_string())?;
        Ok(Self {
            terms,
            verify_on_step_limit,
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum FinalVerification {
    Passed,
    Failed,
    CouldNotVerify,
}

impl FinalVerification {
    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::Passed => "passed",
            Self::Failed => "failed",
            Self::CouldNotVerify => "could_not_verify",
        }
    }

    pub(crate) async fn inspect(terms: &TaskContract, slot: &ContractSlot, cancel: &CancelToken) -> Self {
        let Some(active) = slot.current() else {
            return Self::CouldNotVerify;
        };
        match active.verify_workspace(terms, cancel).await {
            Ok(ContractVerdict::Met { .. }) => Self::Passed,
            Ok(ContractVerdict::Tampered { .. }) => Self::Failed,
            Ok(ContractVerdict::Unmet { reports })
                if reports
                    .iter()
                    .any(|r| matches!(r.outcome(), CheckOutcome::Failed { code: Some(_), .. })) =>
            {
                Self::Failed
            }
            Ok(ContractVerdict::Unmet { .. }) | Err(_) => Self::CouldNotVerify,
        }
    }
}

#[cfg(test)]
mod tests;
