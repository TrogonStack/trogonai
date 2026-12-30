//! Unified search over installed skills and configured MCP tools.

use crate::tool_schema::{ObjectSchema, Property, shipped_name};
use std::fmt::Write as _;
use std::path::PathBuf;
use std::sync::Arc;

use async_trait::async_trait;
use serde_json::Value;
use trogonai_harness_config::context_limits::{Limits, Name};
use trogonai_harness_contracts::SelectedDynamicTool;
use trogonai_harness_contracts::{
    CallPresentation, LabelArgKind, PermissionTarget, Tool, ToolContext, ToolError, ToolOutcome, ToolRisk, ToolSpec,
};
use trogonai_harness_host::CancelToken;
use trogonai_harness_mcp::runtime::{Access, DynamicToolCatalog, RuntimeError};
use trogonai_harness_skills::{ROOT_POLICY, SharedSymlinkAuthorities, SkillHost, load_visible_skills_with_authorities};
use trogonai_harness_tooling::capability_retrieval::{DEFAULT_LIMIT, Kind, RelevancePolicy, Request};
use trogonai_harness_tooling::lexical_relevance::{self, PreparedQuery};
use trogonai_harness_tooling::limits::OutputLimit;
use trogonai_harness_tooling::model_output::prepare_with_truncation;
use trogonai_harness_types::{ToolActivityKind, ToolName};

use crate::result_store::LARGE_RESULT_THRESHOLD_BYTES;
use crate::skill_search::{empty_skill_output, search_request};

mod constants;
use constants::{DESCRIPTION, QUERY_DESCRIPTION, SERVER_DESCRIPTION, TOOL};

/// Decoded arguments for one capability search call.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Input {
    query: String,
    prepared: PreparedQuery,
    server: Option<String>,
}

impl Input {
    fn request(&self) -> Request<'_> {
        Request {
            query: &self.prepared,
            kind: if self.server.is_none() { Kind::All } else { Kind::Mcp },
            server: self.server.as_deref(),
            limit: DEFAULT_LIMIT,
            cursor: None,
            relevance_policy: RelevancePolicy::Intent,
        }
    }
}

/// Reads one call's arguments.
///
/// # Errors
///
/// Returns a failure message the model can act on when the arguments are malformed.
pub fn decode(arguments: &Value) -> Result<Input, String> {
    let object = arguments
        .as_object()
        .ok_or_else(|| failure("arguments must be an object"))?;
    let query_value = object
        .get("query")
        .ok_or_else(|| failure("field \"query\" is required"))?;
    let Some(query_text) = query_value.as_str() else {
        return Err(failure("field \"query\" must be a string"));
    };
    if query_text.is_empty() {
        return Err(failure("field \"query\" must not be empty"));
    }
    if query_text.len() > lexical_relevance::MAX_QUERY_BYTES {
        return Err(failure("query must not exceed 4096 bytes"));
    }
    let prepared = PreparedQuery::prepare(query_text).map_err(|_| failure("query must not exceed 4096 bytes"))?;
    let server = if let Some(value) = object.get("server") {
        let Some(text) = value.as_str() else {
            return Err(failure("field \"server\" must be a string"));
        };
        if text.is_empty() {
            return Err(failure("field \"server\" must not be empty"));
        }
        Some(text.to_owned())
    } else {
        None
    };
    Ok(Input {
        query: query_text.to_owned(),
        prepared,
        server,
    })
}

fn failure(suffix: &str) -> String {
    format!("{TOOL} {suffix}")
}

enum ProjectionCheck {
    Valid,
    Invalid,
    AuthenticationIdentityChanged,
}

/// Combines bounded skill and MCP JSON into one model-facing document.
pub fn combine_projected(skill_output: &str, mcp_output: &str, max_bytes: usize) -> Result<String, CombineError> {
    let skills_parsed: Value =
        serde_json::from_str(skill_output).map_err(|_| CombineError::InvalidCapabilitySearchResult)?;
    let mcp_parsed: Value =
        serde_json::from_str(mcp_output).map_err(|_| CombineError::InvalidCapabilitySearchResult)?;
    let skills_object = skills_parsed
        .as_object()
        .ok_or(CombineError::InvalidCapabilitySearchResult)?;
    let mcp_object = mcp_parsed
        .as_object()
        .ok_or(CombineError::InvalidCapabilitySearchResult)?;
    let skills_value = skills_object
        .get("skills")
        .and_then(Value::as_array)
        .ok_or(CombineError::InvalidCapabilitySearchResult)?;
    let mcp_tools_value = mcp_object
        .get("tools")
        .and_then(Value::as_array)
        .ok_or(CombineError::InvalidCapabilitySearchResult)?;

    let skill_count = skills_value.len();
    let mcp_count = mcp_tools_value.len();
    let mut include_authentication = mcp_object.contains_key("authentication_required");

    loop {
        let raw = render_combined(
            &skills_value[..skill_count],
            &mcp_tools_value[..mcp_count],
            object_non_negative_count(&skills_parsed, "total_matches"),
            object_non_negative_count(&mcp_parsed, "total_matches"),
            CombinedMetadata {
                skill_state: skills_object.get("state"),
                authentication_required: if include_authentication {
                    mcp_object.get("authentication_required")
                } else {
                    None
                },
                mcp_state: mcp_object.get("state"),
                mcp_error: mcp_object.get("error"),
                mcp_context_limit: mcp_object.get("context_limit"),
            },
        )?;
        let tool = const { ToolName::from_static(TOOL) };
        let projected = prepare_with_truncation(&tool, &raw, OutputLimit { max_bytes });
        let check = check_projection(
            projected.as_str(),
            &skills_value[..skill_count],
            &mcp_tools_value[..mcp_count],
            if include_authentication {
                mcp_object.get("authentication_required")
            } else {
                None
            },
        )?;
        match check {
            ProjectionCheck::Valid => {
                let second = prepare_with_truncation(&tool, projected.as_str(), OutputLimit { max_bytes });
                if projected.as_str() == second.as_str() {
                    return Ok(projected.text.clone());
                }
                return Err(CombineError::ResultLimitTooSmall);
            }
            ProjectionCheck::AuthenticationIdentityChanged => {
                include_authentication = false;
            }
            ProjectionCheck::Invalid => return Err(CombineError::ResultLimitTooSmall),
        }
    }
}

/// Why combined capability search output could not be rendered.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum CombineError {
    /// One side was not the JSON shape this combiner expects.
    #[error("invalid capability search result")]
    InvalidCapabilitySearchResult,
    /// The cap could not fit a stable projection.
    #[error("capability search result limit too small")]
    ResultLimitTooSmall,
}

struct CombinedMetadata<'a> {
    skill_state: Option<&'a Value>,
    authentication_required: Option<&'a Value>,
    mcp_state: Option<&'a Value>,
    mcp_error: Option<&'a Value>,
    mcp_context_limit: Option<&'a Value>,
}

fn render_combined(
    skills: &[Value],
    mcp_tools: &[Value],
    skill_total_matches: usize,
    mcp_total_matches: usize,
    metadata: CombinedMetadata<'_>,
) -> Result<String, CombineError> {
    let mut out = String::new();
    out.push_str("{\"skills\":[");
    for (index, value) in skills.iter().enumerate() {
        if index > 0 {
            out.push(',');
        }
        write!(
            out,
            "{}",
            serde_json::to_string(value).map_err(|_| CombineError::InvalidCapabilitySearchResult)?
        )
        .map_err(|_| CombineError::InvalidCapabilitySearchResult)?;
    }
    out.push_str("],\"mcp_tools\":[");
    for (index, value) in mcp_tools.iter().enumerate() {
        if index > 0 {
            out.push(',');
        }
        write!(
            out,
            "{}",
            serde_json::to_string(value).map_err(|_| CombineError::InvalidCapabilitySearchResult)?
        )
        .map_err(|_| CombineError::InvalidCapabilitySearchResult)?;
    }
    write!(
        out,
        "],\"counts\":{{\"skills\":{},\"mcp_tools\":{}}},\"total_matches\":{{\"skills\":{},\"mcp_tools\":{}}}",
        skills.len(),
        mcp_tools.len(),
        skill_total_matches,
        mcp_total_matches,
    )
    .map_err(|_| CombineError::InvalidCapabilitySearchResult)?;
    if skill_total_matches == 0
        && mcp_total_matches == 0
        && metadata.skill_state.is_none()
        && metadata.authentication_required.is_none()
        && metadata.mcp_state.is_none()
        && metadata.mcp_error.is_none()
    {
        out.push_str(",\"state\":\"no_match\"");
    }
    if let Some(value) = metadata.skill_state {
        write!(
            out,
            ",\"skill_state\":{}",
            serde_json::to_string(value).map_err(|_| CombineError::InvalidCapabilitySearchResult)?
        )
        .map_err(|_| CombineError::InvalidCapabilitySearchResult)?;
    }
    if let Some(value) = metadata.authentication_required {
        write!(
            out,
            ",\"authentication_required\":{}",
            serde_json::to_string(value).map_err(|_| CombineError::InvalidCapabilitySearchResult)?
        )
        .map_err(|_| CombineError::InvalidCapabilitySearchResult)?;
    }
    if let Some(value) = metadata.mcp_state {
        write!(
            out,
            ",\"mcp_state\":{}",
            serde_json::to_string(value).map_err(|_| CombineError::InvalidCapabilitySearchResult)?
        )
        .map_err(|_| CombineError::InvalidCapabilitySearchResult)?;
    }
    if let Some(value) = metadata.mcp_error {
        write!(
            out,
            ",\"mcp_error\":{}",
            serde_json::to_string(value).map_err(|_| CombineError::InvalidCapabilitySearchResult)?
        )
        .map_err(|_| CombineError::InvalidCapabilitySearchResult)?;
    }
    if let Some(value) = metadata.mcp_context_limit {
        write!(
            out,
            ",\"mcp_context_limit\":{}",
            serde_json::to_string(value).map_err(|_| CombineError::InvalidCapabilitySearchResult)?
        )
        .map_err(|_| CombineError::InvalidCapabilitySearchResult)?;
    }
    out.push('}');
    Ok(out)
}

fn check_projection(
    projected: &str,
    skills: &[Value],
    mcp_tools: &[Value],
    authentication_required: Option<&Value>,
) -> Result<ProjectionCheck, CombineError> {
    let parsed: Value = match serde_json::from_str(projected) {
        Ok(value) => value,
        Err(_) => return Ok(ProjectionCheck::Invalid),
    };
    let Some(object) = parsed.as_object() else {
        return Ok(ProjectionCheck::Invalid);
    };
    let Some(projected_skills) = object.get("skills").and_then(Value::as_array) else {
        return Ok(ProjectionCheck::Invalid);
    };
    let Some(projected_mcp) = object.get("mcp_tools").and_then(Value::as_array) else {
        return Ok(ProjectionCheck::Invalid);
    };
    if projected_skills.len() != skills.len() || projected_mcp.len() != mcp_tools.len() {
        return Ok(ProjectionCheck::Invalid);
    }
    for (projected_skill, skill) in projected_skills.iter().zip(skills) {
        if !object_string_fields_equal(projected_skill, skill, "name", "location") {
            return Ok(ProjectionCheck::Invalid);
        }
    }
    for (projected_tool, tool) in projected_mcp.iter().zip(mcp_tools) {
        if !object_string_fields_equal(projected_tool, tool, "name", "server") {
            return Ok(ProjectionCheck::Invalid);
        }
    }
    if let Some(expected) = authentication_required {
        let Some(projected_auth) = object.get("authentication_required") else {
            return Ok(ProjectionCheck::AuthenticationIdentityChanged);
        };
        if !object_string_field_equal(projected_auth, expected, "server") {
            return Ok(ProjectionCheck::AuthenticationIdentityChanged);
        }
    }
    Ok(ProjectionCheck::Valid)
}

fn object_string_fields_equal(actual: &Value, expected: &Value, first: &str, second: &str) -> bool {
    object_string_field_equal(actual, expected, first) && object_string_field_equal(actual, expected, second)
}

fn object_string_field_equal(actual: &Value, expected: &Value, field: &str) -> bool {
    let (Some(actual_object), Some(expected_object)) = (actual.as_object(), expected.as_object()) else {
        return false;
    };
    let (Some(actual_value), Some(expected_value)) = (actual_object.get(field), expected_object.get(field)) else {
        return false;
    };
    actual_value.as_str() == expected_value.as_str()
}

fn object_non_negative_count(value: &Value, field: &str) -> usize {
    value
        .as_object()
        .and_then(|object| object.get(field))
        .and_then(Value::as_i64)
        .filter(|count| *count >= 0)
        .and_then(|count| usize::try_from(count).ok())
        .unwrap_or(0)
}

fn presentation_for(arguments: &Value) -> CallPresentation {
    let Some(server) = arguments
        .as_object()
        .and_then(|object| object.get("server"))
        .and_then(Value::as_str)
        .filter(|text| !text.is_empty())
    else {
        return CallPresentation::new(ToolActivityKind::Read)
            .labelled("Searching capabilities", "Searched capabilities")
            .naming(LabelArgKind::Query, "capabilities");
    };
    CallPresentation::new(ToolActivityKind::Read)
        .labelled("Searching capabilities", "Searched capabilities")
        .naming(LabelArgKind::Name, server.to_owned())
}

/// Searches skills and MCP tools together.
pub struct CapabilitySearchTool {
    spec: ToolSpec,
    managed_skills_dir: PathBuf,
    limits: Limits,
    catalog: Option<Arc<dyn DynamicToolCatalog>>,
    max_tool_result_bytes: usize,
    authorities: SharedSymlinkAuthorities,
    no_skills: bool,
}

impl std::fmt::Debug for CapabilitySearchTool {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("CapabilitySearchTool")
            .field("catalog", &self.catalog.is_some())
            .finish_non_exhaustive()
    }
}

impl CapabilitySearchTool {
    /// The tool as it ships, with no MCP catalogue behind it.
    #[must_use]
    pub fn new(managed_skills_dir: impl Into<PathBuf>) -> Self {
        Self {
            spec: ToolSpec {
                name: shipped_name(TOOL),
                description: DESCRIPTION.to_owned(),
                input_schema: ObjectSchema::closed(
                    vec![
                        (
                            "query",
                            Property::string(QUERY_DESCRIPTION)
                                .min_length(1)
                                .max_length(lexical_relevance::MAX_QUERY_BYTES),
                        ),
                        ("server", Property::string(SERVER_DESCRIPTION).min_length(1)),
                    ],
                    vec!["query"],
                )
                .to_value(),
                risk: ToolRisk::ReadOnly,
                permission_target: PermissionTarget::ToolName,
                permission_category: None,
            },
            managed_skills_dir: managed_skills_dir.into(),
            limits: Limits::default(),
            catalog: None,
            max_tool_result_bytes: OutputLimit::DEFAULT.max_bytes,
            authorities: SharedSymlinkAuthorities::default(),
            no_skills: false,
        }
    }

    /// Judges linked skills against the run's directories rather than none.
    #[must_use]
    pub fn with_symlink_authorities(mut self, authorities: SharedSymlinkAuthorities) -> Self {
        self.authorities = authorities;
        self
    }

    /// The same tool, searching `catalog`.
    #[must_use]
    pub fn with_catalog(mut self, catalog: Arc<dyn DynamicToolCatalog>) -> Self {
        self.catalog = Some(catalog);
        self
    }

    /// Context limits applied to skill descriptions and MCP search output.
    #[must_use]
    pub fn with_limits(mut self, limits: Limits) -> Self {
        self.limits = limits;
        self
    }

    /// The largest combined result this tool may return.
    #[must_use]
    pub fn with_max_tool_result_bytes(mut self, max_bytes: usize) -> Self {
        self.max_tool_result_bytes = max_bytes;
        self
    }

    /// Search MCP tools only. Skill files stay unread and the skill side is empty.
    #[must_use]
    pub fn without_skills(mut self) -> Self {
        self.no_skills = true;
        self
    }

    /// Searches with the caller's captured MCP authority and existing skill configuration.
    ///
    /// # Errors
    /// Returns the same failures as the registered tool call.
    pub async fn call_with_catalog(
        &self,
        arguments: serde_json::Value,
        context: &ToolContext,
        catalog: Option<&dyn DynamicToolCatalog>,
        access: Access<'_>,
    ) -> Result<ToolOutcome, ToolError> {
        let input = decode(&arguments).map_err(ToolError::Failed)?;
        let output_cap = self.max_tool_result_bytes.min(LARGE_RESULT_THRESHOLD_BYTES);
        let request = input.request();
        let searches_skills =
            !self.no_skills && request.includes(trogonai_harness_tooling::capability_retrieval::Domain::Skill);
        let searches_mcp = request.includes(trogonai_harness_tooling::capability_retrieval::Domain::Mcp);
        let domain_cap = if searches_skills && searches_mcp && output_cap > 512 {
            (output_cap - 512) / 2
        } else {
            output_cap
        };

        let (skill_output, skill_notice) = if searches_skills {
            let workspace = context.workspace_roots.first().map(PathBuf::as_path);
            let discovery = load_visible_skills_with_authorities(
                SkillHost::from(&context.host),
                workspace,
                context.home.as_deref(),
                &self.managed_skills_dir,
                &ROOT_POLICY,
                &self.authorities.current(),
            )
            .await;
            search_request(
                &discovery.skills,
                &discovery.diagnostics,
                &request,
                self.limits.get(Name::SkillDescriptionBytes).effective_bytes(),
                domain_cap,
            )
            .await
            .map_err(|error| ToolError::Failed(format!("capability_search skill search failed: {error}")))?
        } else {
            (empty_skill_output(), None)
        };

        let mcp_result = if searches_mcp {
            search_mcp(
                catalog,
                &input,
                domain_cap,
                self.limits.get(Name::McpSearchResultBytes).effective_bytes(),
                &context.cancel,
                access,
            )
            .await?
        } else {
            McpSide {
                model_output: empty_mcp_output(),
                notice: None,
                selected_tools: Vec::new(),
            }
        };

        let combined = combine_projected(&skill_output, &mcp_result.model_output, output_cap)
            .map_err(|error| ToolError::Failed(format!("capability_search combined search failed: {error}")))?;

        let mut outcome = ToolOutcome::text(combined);
        if let Some(notice) = skill_notice {
            outcome = outcome.noticing(notice);
        }
        if let Some(notice) = mcp_result.notice {
            outcome = outcome.noticing(notice);
        }
        for selected in mcp_result.selected_tools {
            outcome = outcome.selecting_tool(selected);
        }
        Ok(outcome)
    }
}

#[async_trait(?Send)]
impl Tool for CapabilitySearchTool {
    fn runs_in_parallel(&self) -> bool {
        true
    }

    fn spec(&self) -> &ToolSpec {
        &self.spec
    }

    fn presentation(&self) -> CallPresentation {
        CallPresentation::new(ToolActivityKind::Read)
            .labelled("Searching capabilities", "Searched capabilities")
            .naming(LabelArgKind::Query, "capabilities")
    }

    fn presentation_for(&self, arguments: &serde_json::Value) -> CallPresentation {
        presentation_for(arguments)
    }

    fn validate(&self, arguments: &serde_json::Value) -> Result<(), String> {
        decode(arguments).map(|_| ())
    }

    async fn call(&self, arguments: serde_json::Value, context: &ToolContext) -> Result<ToolOutcome, ToolError> {
        self.call_with_catalog(arguments, context, self.catalog.as_deref(), Access::Unrestricted)
            .await
    }
}

struct McpSide {
    model_output: String,
    notice: Option<String>,
    selected_tools: Vec<SelectedDynamicTool>,
}

async fn search_mcp(
    catalog: Option<&dyn DynamicToolCatalog>,
    input: &Input,
    _max_bytes: usize,
    mcp_search_limit: usize,
    cancel: &CancelToken,
    access: Access<'_>,
) -> Result<McpSide, ToolError> {
    let Some(catalog) = catalog else {
        return Ok(McpSide {
            model_output: "{\"tools\":[],\"count\":0,\"state\":\"unavailable\"}".to_owned(),
            notice: None,
            selected_tools: Vec::new(),
        });
    };
    let limit = DEFAULT_LIMIT.min(mcp_search_limit);
    let query = if let Some(server) = &input.server {
        format!("{server} {}", input.query)
    } else {
        input.query.clone()
    };
    let found = match catalog.search(&query, limit, access, Some(cancel)).await {
        Ok(found) => found,
        Err(failure) => {
            return Ok(McpSide {
                model_output: format!(
                    "{{\"tools\":[],\"count\":0,\"error\":\"{}\"}}",
                    runtime_error_name(&failure)
                ),
                notice: None,
                selected_tools: Vec::new(),
            });
        }
    };
    // Cancellation may arrive during the catalog await, but RuntimeError has no
    // cancellation variant. Check the same token before publishing returned selections.
    if cancel.is_cancelled() {
        return Err(ToolError::Cancelled);
    }

    let selected_tools = found
        .selected_tools
        .into_iter()
        .filter_map(|tool| {
            ToolName::new(tool.name).ok().map(|name| SelectedDynamicTool {
                name,
                schema_json: tool.schema_json,
                binding: tool.mcp_binding,
            })
        })
        .collect();

    Ok(McpSide {
        model_output: found.model_output,
        notice: found.notice,
        selected_tools,
    })
}

fn empty_mcp_output() -> String {
    "{\"tools\":[],\"count\":0,\"total_matches\":0,\"more_available\":false,\"next_cursor\":null}".to_owned()
}

fn runtime_error_name(failure: &RuntimeError) -> String {
    let RuntimeError::Failed { message } = failure;
    message.clone()
}

#[cfg(test)]
mod tests;
