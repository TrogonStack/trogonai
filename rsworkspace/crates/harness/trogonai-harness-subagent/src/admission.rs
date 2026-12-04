//! The authority one child turn runs under, frozen at the moment it starts.

use std::collections::HashSet;
use trogonai_harness_contracts::permission::{PermissionMode, SessionGrant};
use trogonai_harness_mcp::access_policy::View;
use trogonai_harness_mcp::access_policy::authority_generation;
use trogonai_harness_mcp::tool_names::MAX_TOOL_NAME_BYTES;
use trogonai_harness_permissions::rule::PermissionRuleSet;
use trogonai_harness_permissions::session_state::SessionPermissions;
use trogonai_harness_types::config::ReasoningEffort;
use trogonai_harness_types::{ModelId, SessionId, ToolName};

use crate::limits::{
    MAX_ADMISSION_ITEM_BYTES, MAX_ADMISSION_ITEMS, MAX_ADMISSION_MCP_BYTES, MAX_ADMISSION_MCP_SERVERS,
    MAX_ADMISSION_MCP_TOOLS,
};
use crate::validation::{validate_id, validate_model, within_bounded_text};

/// Something wrong with what a child turn was going to run under.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, thiserror::Error)]
pub enum AdmissionError {
    /// The model was empty, too long, or carried a NUL.
    #[error("that is not a model")]
    InvalidModel,
    /// More names, rules or grants than one turn may carry.
    #[error("more than {MAX_ADMISSION_ITEMS} of something a turn carries")]
    TooManyAdmissionItems,
    /// One of those names, rules or grants is not something a turn may carry.
    #[error("something a turn carries is not text a turn may carry")]
    InvalidAdmissionItem,
}

/// What a child turn was asked to run under, before any of it was checked.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AdmissionInput {
    /// Whose child this is.
    pub parent_id: String,
    /// Which session asked for the turn.
    pub source_id: String,
    /// Which model runs it.
    pub model: String,
    /// How hard that model should think.
    pub effort: ReasoningEffort,
    /// What it does when something wants approval.
    pub permission_mode: PermissionMode,
    /// Which tools it may call.
    pub tool_names: Vec<String>,
    /// The rules its calls are judged against.
    pub rules: PermissionRuleSet,
    /// What was approved for the rest of the session.
    pub grants: Vec<SessionGrant>,
    /// What was answered during the session.
    pub permission_state: SessionPermissions,
    /// Which MCP tool aliases it may reach.
    pub integration_names: Vec<String>,
    /// Which version of its parent's authority this is.
    pub authority_generation: u64,
    /// Which MCP servers and tools it can see.
    pub mcp_view: Option<View>,
}

impl AdmissionInput {
    /// A turn under `parent_id`, asked for by `source_id`, running `model`.
    #[must_use]
    pub fn new(parent_id: impl Into<String>, source_id: impl Into<String>, model: impl Into<String>) -> Self {
        Self {
            parent_id: parent_id.into(),
            source_id: source_id.into(),
            model: model.into(),
            effort: ReasoningEffort::Auto,
            permission_mode: PermissionMode::Yolo,
            tool_names: Vec::new(),
            rules: PermissionRuleSet::default(),
            grants: Vec::new(),
            permission_state: SessionPermissions::new(),
            integration_names: Vec::new(),
            authority_generation: 0,
            mcp_view: None,
        }
    }
}

/// What a child turn runs under, checked and settled.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AdmissionSnapshot {
    /// Whose child this is.
    pub parent_id: SessionId,
    /// Which session asked for the turn.
    pub source_id: SessionId,
    /// Which model runs it.
    pub model: ModelId,
    /// How hard that model should think.
    pub effort: ReasoningEffort,
    /// What it does when something wants approval.
    pub permission_mode: PermissionMode,
    /// Which tools it may call.
    pub tool_names: Vec<ToolName>,
    /// The rules its calls are judged against.
    pub rules: PermissionRuleSet,
    /// What was approved for the rest of the session.
    pub grants: Vec<SessionGrant>,
    /// What was answered during the session.
    pub permission_state: SessionPermissions,
    /// Which MCP tool aliases it may reach.
    pub integration_names: Vec<ToolName>,
    /// Which version of its parent's authority this is.
    pub authority_generation: u64,
    /// Which MCP servers and tools it can see.
    pub mcp_view: Option<View>,
}

impl AdmissionSnapshot {
    /// The authority this turn runs under, if it is one.
    ///
    /// # Errors
    ///
    /// [`AdmissionError`] naming the first thing wrong with it.
    pub fn captured(input: AdmissionInput) -> Result<Self, AdmissionError> {
        let parent_id = validate_id(&input.parent_id).map_err(|_| AdmissionError::InvalidAdmissionItem)?;
        let source_id = validate_id(&input.source_id).map_err(|_| AdmissionError::InvalidAdmissionItem)?;
        let model = validate_model(&input.model).map_err(|_| AdmissionError::InvalidModel)?;
        if input.tool_names.len() > MAX_ADMISSION_ITEMS
            || input.rules.rules().len() > MAX_ADMISSION_ITEMS
            || input.grants.len() > MAX_ADMISSION_ITEMS
        {
            return Err(AdmissionError::TooManyAdmissionItems);
        }
        for rule in input.rules.rules() {
            admissible(rule.permission.as_str())?;
            admissible(rule.pattern.as_str())?;
        }
        for grant in &input.grants {
            admissible(grant.permission.as_str())?;
            admissible(grant.pattern.as_str())?;
        }
        let mut tool_names = Vec::with_capacity(input.tool_names.len());
        for name in &input.tool_names {
            admissible(name)?;
            tool_names.push(ToolName::new(name.clone()).map_err(|_| AdmissionError::InvalidAdmissionItem)?);
        }
        validate_catalog(&input)?;
        let mut integration_names = Vec::with_capacity(input.integration_names.len());
        for name in &input.integration_names {
            admissible(name)?;
            integration_names.push(ToolName::new(name.clone()).map_err(|_| AdmissionError::InvalidAdmissionItem)?);
        }
        Ok(Self {
            parent_id,
            source_id,
            model,
            effort: input.effort,
            permission_mode: input.permission_mode,
            tool_names,
            rules: input.rules,
            grants: input.grants,
            permission_state: input.permission_state,
            integration_names,
            authority_generation: input.authority_generation,
            mcp_view: input.mcp_view,
        })
    }
}

fn validate_catalog(input: &AdmissionInput) -> Result<(), AdmissionError> {
    if input.integration_names.len() > MAX_ADMISSION_MCP_TOOLS {
        return Err(AdmissionError::TooManyAdmissionItems);
    }
    let mut bytes = 0usize;
    let mut names = HashSet::with_capacity(input.integration_names.len());
    for name in &input.integration_names {
        if !valid_alias(name) || !names.insert(name.as_str()) {
            return Err(AdmissionError::InvalidAdmissionItem);
        }
        add_catalog_bytes(&mut bytes, name)?;
    }
    let Some(view) = &input.mcp_view else {
        return if input.authority_generation == 0 {
            Ok(())
        } else {
            Err(AdmissionError::InvalidAdmissionItem)
        };
    };
    if view.servers.len() > MAX_ADMISSION_MCP_SERVERS || view.tools.len() > MAX_ADMISSION_MCP_TOOLS {
        return Err(AdmissionError::TooManyAdmissionItems);
    }
    if view.runtime_generation == 0 || view.tools.len() != names.len() {
        return Err(AdmissionError::InvalidAdmissionItem);
    }
    validate_id(&view.owner_id).map_err(|_| AdmissionError::InvalidAdmissionItem)?;
    validate_id(&view.parent_id).map_err(|_| AdmissionError::InvalidAdmissionItem)?;
    add_catalog_bytes(&mut bytes, &view.owner_id)?;
    add_catalog_bytes(&mut bytes, &view.parent_id)?;
    let mut servers = HashSet::with_capacity(view.servers.len());
    for server in &view.servers {
        admissible(&server.name)?;
        if !servers.insert(server.name.as_str()) {
            return Err(AdmissionError::InvalidAdmissionItem);
        }
        add_catalog_bytes(&mut bytes, &server.name)?;
    }
    let mut tools = HashSet::with_capacity(view.tools.len());
    for tool in &view.tools {
        if !valid_alias(&tool.name)
            || !names.contains(tool.name.as_str())
            || !tools.insert(tool.name.as_str())
            || !servers.contains(tool.server_name.as_str())
        {
            return Err(AdmissionError::InvalidAdmissionItem);
        }
        add_catalog_bytes(&mut bytes, &tool.name)?;
        add_catalog_bytes(&mut bytes, &tool.server_name)?;
    }
    if input.authority_generation != authority_generation(view).get() {
        return Err(AdmissionError::InvalidAdmissionItem);
    }
    Ok(())
}

fn valid_alias(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= MAX_TOOL_NAME_BYTES
        && name
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'-')
}

fn add_catalog_bytes(bytes: &mut usize, text: &str) -> Result<(), AdmissionError> {
    *bytes = bytes
        .checked_add(text.len())
        .filter(|total| *total <= MAX_ADMISSION_MCP_BYTES)
        .ok_or(AdmissionError::InvalidAdmissionItem)?;
    Ok(())
}

/// Whether one name, rule half or grant half is text a turn may carry.
fn admissible(text: &str) -> Result<(), AdmissionError> {
    if within_bounded_text(text, MAX_ADMISSION_ITEM_BYTES) {
        Ok(())
    } else {
        Err(AdmissionError::InvalidAdmissionItem)
    }
}

#[cfg(test)]
mod tests;
