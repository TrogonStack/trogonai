//! Opt-in host-supplied skills wiring for the `skills-embed` guest world.
//!
//! Deny-by-default: exposes no skills unless `Capability::SkillService` is
//! declared, granted, and available AND the host serves a catalog through the
//! `host-skills` import. Never reads ambient filesystem, home, workspace, or
//! credential sources.

use std::sync::Arc;

use async_trait::async_trait;
use trogonai_harness_acp::server::ServerState;
use trogonai_harness_config::PromptPolicy;
use trogonai_harness_contracts::{
    CallPresentation, PermissionMode, PermissionTarget, Tool, ToolContext, ToolError, ToolObservations, ToolOutcome,
    ToolRisk, ToolSpec,
};
use trogonai_harness_tooling::{Modes, ReadOnlyTools};
use trogonai_harness_tools::skill::{SkillArguments, skill_presentation};
use trogonai_harness_types::ToolName;
use trogonai_harness_types::skill_use::SkillUse;

use crate::WasiHttpTransport;
use crate::bindings::trogonstack::trogonai::host_skills::{self, SkillError, SkillReadRequest};
use crate::bindings::trogonstack::trogonai_invocation::types::Capability;

const SKILL_TOOL_DESCRIPTION: &str = "Read a listed host-supplied skill's SKILL.md or one of its text resources when the user invokes the skill or the task clearly matches it. Pass the advertised name and location, and continue with next_offset when truncated.";

fn skill_service_available() -> bool {
    crate::bindings::trogonstack::trogonai_invocation::capability_discovery::catalog()
        .operations
        .into_iter()
        .any(|state| state.operation == Capability::SkillService && state.declared && state.granted && state.available)
}

/// Installs the host-supplied `skill` tool and bounded prompt section when the
/// host explicitly granted `Capability::SkillService`.
pub(super) async fn install(state: &mut ServerState<WasiHttpTransport>) -> Result<(), String> {
    if !skill_service_available() {
        return Ok(());
    }
    let catalog = match host_skills::catalog().await {
        Ok(catalog) => catalog,
        Err(SkillError::Unavailable | SkillError::Denied) => return Ok(()),
        Err(error) => return Err(format!("host skills catalog refused session open: {error:?}")),
    };

    let cfg = std::rc::Rc::get_mut(&mut state.cfg).ok_or_else(|| "configuration is already shared".to_owned())?;
    let skill_tool = Arc::new(WitHostSkillTool::new());
    let skill_denied = cfg.permission_override != Some(PermissionMode::Yolo)
        && cfg
            .permission_rules_override
            .as_ref()
            .or(cfg.run_permission_rules.as_ref())
            .is_some_and(|rules| rules.denies_all_targets_for_tool(skill_tool.spec()));

    cfg.tool_registry
        .register(skill_tool)
        .map_err(|error| format!("host skill tool registration failed: {error}"))?;

    let mut read_only: Vec<ToolName> = cfg.mode_registry.read_only_tools().names().cloned().collect();
    read_only.push(const { ToolName::from_static("skill") });
    if let Some(default_mode) = cfg.mode_registry.default_mode().cloned() {
        let modes: Vec<_> = cfg.mode_registry.iter().cloned().collect();
        cfg.mode_registry = Modes::new(default_mode, ReadOnlyTools::only(read_only), modes);
    }

    if !skill_denied && !catalog.prompt_section.is_empty() {
        let existing = cfg.prompt_policy.shared();
        let combined = if existing.system_prompt().is_empty() {
            catalog.prompt_section
        } else {
            format!("{}\n\n{}", existing.system_prompt(), catalog.prompt_section)
        };
        let mut policy = PromptPolicy::new(combined).with_turn_guidance(existing.turn_guidance().to_owned());
        if let Some(review) = existing.finish_review() {
            policy = policy.with_finish_review(review.to_owned());
        }
        cfg.prompt_policy = policy;
    }
    Ok(())
}

struct WitHostSkillTool {
    spec: ToolSpec,
}

impl WitHostSkillTool {
    fn new() -> Self {
        let input_schema = serde_json::json!({
            "type": "object",
            "properties": {
                "name": { "type": "string", "description": "From the available skills list." },
                "location": { "type": "string", "description": "As advertised." },
                "resource": { "type": "string", "description": "Relative resource; defaults to SKILL.md." },
                "offset": { "type": "integer", "description": "Byte offset from next_offset." }
            },
            "required": ["name"],
            "additionalProperties": true
        });
        Self {
            spec: ToolSpec {
                name: const { ToolName::from_static("skill") },
                description: SKILL_TOOL_DESCRIPTION.into(),
                input_schema,
                risk: ToolRisk::Reversible,
                permission_target: PermissionTarget::ToolName,
                permission_category: None,
            },
        }
    }

    fn spec(&self) -> &ToolSpec {
        &self.spec
    }
}

fn reported_refusal(message: String) -> ToolError {
    ToolError::Reported {
        message,
        observations: Box::new(ToolObservations::default()),
    }
}

#[async_trait(?Send)]
impl Tool for WitHostSkillTool {
    fn runs_in_parallel(&self) -> bool {
        true
    }

    fn spec(&self) -> &ToolSpec {
        &self.spec
    }

    fn presentation_for(&self, arguments: &serde_json::Value) -> CallPresentation {
        skill_presentation(arguments).unwrap_or_else(|| self.presentation())
    }

    async fn call(&self, arguments: serde_json::Value, context: &ToolContext) -> Result<ToolOutcome, ToolError> {
        if context.cancel.is_cancelled() {
            return Err(ToolError::Cancelled);
        }
        let parsed = SkillArguments::from_value(&arguments)?;
        let location = match parsed.location.as_deref() {
            Some(path) => match path.to_str() {
                Some(text) => Some(text.to_owned()),
                None => {
                    return Err(ToolError::InvalidArguments(
                        "skill location must be valid UTF-8".to_owned(),
                    ));
                }
            },
            None => None,
        };
        let offset = u64::try_from(parsed.offset)
            .map_err(|_| ToolError::InvalidArguments("skill offset out of range".to_owned()))?;
        let chunk = host_skills::read(SkillReadRequest {
            name: parsed.name,
            location,
            resource: parsed.resource,
            offset,
        })
        .await
        .map_err(|error| match error {
            SkillError::Denied => ToolError::Denied("host skill capability was denied".to_owned()),
            SkillError::Unavailable => ToolError::Failed("host skill capability is unavailable".to_owned()),
            SkillError::NotFound => reported_refusal("requested host skill or resource was not found".to_owned()),
            SkillError::InvalidRequest => ToolError::InvalidArguments("invalid host skill request".to_owned()),
            SkillError::LimitExceeded => reported_refusal("host skill chunk exceeded configured budget".to_owned()),
            SkillError::Failed => ToolError::Failed("host skill read failed".to_owned()),
        })?;

        let skill_use = if chunk.resource == "SKILL.md" {
            SkillUse::loaded(chunk.skill_name)
        } else {
            SkillUse::reading(chunk.skill_name, chunk.resource)
        };
        let mut outcome = ToolOutcome::text(chunk.content).using_skill(skill_use);
        if chunk.complete {
            outcome = outcome.as_complete_skill();
        }
        Ok(outcome)
    }
}
