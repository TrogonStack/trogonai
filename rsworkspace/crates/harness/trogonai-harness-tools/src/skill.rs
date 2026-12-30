//! The tool that hands a skill's own text to the model.

use crate::tool_schema::{ObjectSchema, Property, shipped_name};
use std::borrow::Cow;
use std::path::{Path, PathBuf};

use async_trait::async_trait;
use trogonai_harness_config::context_limits::Limits;
use trogonai_harness_contracts::{
    CallPresentation, LabelArgKind, PermissionTarget, Tool, ToolContext, ToolError, ToolObservations, ToolOutcome,
    ToolRisk, ToolSpec,
};
use trogonai_harness_host::Tracer;
use trogonai_harness_skills::{
    CallPreparation, Catalog, ExecuteOutput, LoadEnv, PreparedSkill, RootPolicy, SharedSymlinkAuthorities, Skill,
    SkillDiagnostic, SkillExecution, SkillHost, SkillLoadLog, SkillLocationError, SkillLocations, SkillRequest,
    load_skill, load_visible_skills_with_authorities, load_whole_by_location, prepare_identity, resource_path_or_main,
    trace_diagnostics,
};
use trogonai_harness_tooling::limits::OutputLimit;
use trogonai_harness_types::ToolActivityKind;
use trogonai_harness_types::skill_use::SkillUse;

mod constants;
use constants::{MANAGED_SKILLS_SUFFIX, SKILL_DESCRIPTION};

/// The surface a `skill` call names.
///
/// That is worth keeping: the model is the only thing that can act on the answer.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct SkillArguments {
    /// The advertised name of the skill to read, when the caller named one.
    pub name: Option<String>,
    /// The exact advertised location, when the catalog listed one.
    pub location: Option<PathBuf>,
    /// A relative text resource inside the skill, defaulting to its own file.
    pub resource: Option<String>,
    /// Where in the resource to continue from.
    pub offset: usize,
}

/// The skill catalog a turn retained when this call was prepared.
///
/// Borrows the slices the runtime already holds so preparation can resolve
/// `skill:` locations against the same namespace and roots that advertised them.
#[derive(Debug, Clone, Copy)]
pub struct RetainedSkillCatalog<'a> {
    /// How retained locations are resolved.
    pub locations: SkillLocations<'a>,
    /// Skills visible when the catalog was built.
    pub skills: &'a [Skill],
    /// What discovery could not read when the catalog was built.
    pub diagnostics: &'a [SkillDiagnostic],
}

impl SkillArguments {
    /// Reads the arguments of one call.
    ///
    /// # Errors
    ///
    /// Returns [`ToolError::InvalidArguments`] naming the field at fault.
    pub fn from_value(arguments: &serde_json::Value) -> Result<Self, ToolError> {
        let object = arguments
            .as_object()
            .ok_or_else(|| invalid("skill arguments must be an object"))?;

        let name_value = object.get("name");
        if let Some(value) = name_value
            && !value.is_string()
        {
            return Err(invalid("skill field \"name\" must be a string"));
        }

        let location_value = object.get("location");
        if name_value.is_none() && location_value.is_none() {
            return Err(invalid("skill requires an advertised location"));
        }

        let location = match location_value {
            None => None,
            Some(value) => Some(
                value
                    .as_str()
                    .ok_or_else(|| invalid("skill field \"location\" must be a string"))?,
            ),
        };

        let resource_value = object.get("resource");
        if let Some(value) = resource_value
            && !value.is_string()
        {
            return Err(invalid("skill field \"resource\" must be a string"));
        }

        let offset_value = object.get("offset");
        if name_value.is_none() && offset_value.is_some() {
            return Err(invalid("skill offset requires the legacy named resource form"));
        }

        let offset = match offset_value {
            None => 0,
            Some(value) => {
                let Some(integer) = value.as_i64() else {
                    return Err(invalid("skill field \"offset\" must be a non-negative integer"));
                };
                if integer < 0 {
                    return Err(invalid("skill field \"offset\" must be a non-negative integer"));
                }
                usize::try_from(integer)
                    .map_err(|_| invalid("skill field \"offset\" must be a non-negative integer"))?
            }
        };

        Ok(Self {
            name: name_value.and_then(|value| value.as_str().map(str::to_owned)),
            location: location.map(PathBuf::from),
            resource: resource_value.and_then(|value| value.as_str().map(str::to_owned)),
            offset,
        })
    }
}

/// How a surface describes one call before it runs.
///
/// K5: resource reads put the path in `label_arg_default` with
/// [`LabelArgKind::None`] because `trogonai-harness-contracts` has no `Resource` kind yet.
#[must_use]
pub fn skill_presentation(arguments: &serde_json::Value) -> Option<CallPresentation> {
    let object = arguments.as_object()?;
    let resource = resource_path_or_main(object.get("resource").and_then(|value| value.as_str()));
    let offset = match object.get("offset") {
        None => 0,
        Some(value) => {
            let integer = value.as_i64()?;
            if integer < 0 {
                return None;
            }
            usize::try_from(integer).ok()?
        }
    };
    if offset == 0 && resource == "SKILL.md" {
        return None;
    }
    let label_default = if resource == "SKILL.md" {
        Cow::Borrowed("SKILL.md")
    } else {
        Cow::Owned(resource.to_owned())
    };
    Some(
        CallPresentation::new(ToolActivityKind::Read)
            .labelled("Reading skill resource", "Read skill resource")
            .naming(LabelArgKind::None, label_default),
    )
}

fn invalid(message: &str) -> ToolError {
    ToolError::InvalidArguments(message.to_owned())
}

/// Reads an installed skill, or one of its resources, a chunk at a time.
pub struct SkillTool {
    spec: ToolSpec,
    managed_skills_dir: PathBuf,
    policy: RootPolicy<'static>,
    limits: Limits,
    max_tool_result_bytes: Option<OutputLimit>,
    tracer: Tracer,
    authorities: SharedSymlinkAuthorities,
    load_log: SkillLoadLog,
}

/// [`prepare_input`](Self::prepare_input)'s own failure, widening
/// [`SkillLocationError`] with [`Self::Cancelled`](PrepareInputError::Cancelled)
/// rather than adding that variant to `trogonai_harness_skills::SkillLocationError`
/// itself: that type names why a location string failed to resolve, and
/// a cancelled call is not a location error, so overloading it there
/// would misname the reason to every other reader of it.
enum PrepareInputError {
    /// The call was cancelled before discovery could run.
    Cancelled,
    /// The location a caller gave could not be resolved.
    Location(SkillLocationError),
}

impl From<SkillLocationError> for PrepareInputError {
    fn from(error: SkillLocationError) -> Self {
        Self::Location(error)
    }
}

/// Input for a skill selected from a host-supplied catalog.
#[must_use]
pub fn host_skill_input_schema() -> serde_json::Value {
    let mut schema = ObjectSchema::open(
        vec![
            ("name", Property::string("From the available skills list.")),
            ("location", Property::string("As advertised.")),
            ("resource", Property::string("Relative resource; defaults to SKILL.md.")),
            ("offset", Property::integer("Byte offset from next_offset.")),
        ],
        vec!["name"],
    )
    .to_value();
    schema["additionalProperties"] = true.into();
    schema
}

impl SkillTool {
    /// Builds the tool around the directory a managed install writes to and the
    /// roots the product wants searched.
    #[must_use]
    pub fn new(managed_skills_dir: impl Into<PathBuf>, policy: RootPolicy<'static>) -> Self {
        Self {
            spec: ToolSpec {
                name: shipped_name("skill"),
                description: SKILL_DESCRIPTION.into(),
                input_schema: ObjectSchema::open(
                    vec![
                        ("name", Property::string("From the list.")),
                        ("location", Property::string("As advertised.")),
                        ("resource", Property::string("Relative resource; defaults to SKILL.md.")),
                        ("offset", Property::integer("The next_offset.")),
                    ],
                    vec!["name"],
                )
                .to_value(),
                risk: ToolRisk::Reversible,
                permission_target: PermissionTarget::ToolName,
                permission_category: None,
            },
            managed_skills_dir: managed_skills_dir.into(),
            policy,
            limits: Limits::default(),
            max_tool_result_bytes: Some(OutputLimit::DEFAULT),
            tracer: Tracer::disabled(),
            authorities: SharedSymlinkAuthorities::default(),
            load_log: SkillLoadLog::default(),
        }
    }

    /// Replaces the context ceilings a load is measured against.
    #[must_use]
    pub fn with_limits(mut self, limits: Limits) -> Self {
        self.limits = limits;
        self
    }

    /// Replaces the cap the result is written at.
    #[must_use]
    pub fn with_max_tool_result_bytes(mut self, limit: Option<OutputLimit>) -> Self {
        self.max_tool_result_bytes = limit;
        self
    }

    /// Replaces the trace an unreadable candidate is reported to.
    #[must_use]
    pub fn with_tracer(mut self, tracer: Tracer) -> Self {
        self.tracer = tracer;
        self
    }

    /// Judges linked skills against the run's directories rather than none.
    #[must_use]
    pub fn with_symlink_authorities(mut self, authorities: SharedSymlinkAuthorities) -> Self {
        self.authorities = authorities;
        self
    }

    /// Records every file a load reads in the run's shared log.
    #[must_use]
    pub fn with_load_log(mut self, load_log: SkillLoadLog) -> Self {
        self.load_log = load_log;
        self
    }

    /// The home directory this call's roots resolve against.
    ///
    /// Here the host answers the first question, because a call running under WASM has no
    /// environment to read, and the fallback is kept because a directory named by convention
    /// still says where home is.
    fn home_for(&self, context: &ToolContext) -> Option<PathBuf> {
        context
            .home
            .clone()
            .or_else(|| home_from_skills_dir(&self.managed_skills_dir))
    }

    fn resolve_input_location(
        retained: Option<&RetainedSkillCatalog<'_>>,
        location: Option<&Path>,
    ) -> Result<Option<PathBuf>, SkillLocationError> {
        let Some(location) = location else {
            return Ok(None);
        };
        let Some(location_str) = location.to_str() else {
            return Err(SkillLocationError::Invalid);
        };
        let Some(retained) = retained else {
            return Ok(Some(location.to_path_buf()));
        };
        retained.locations.resolve(location_str).map(Some)
    }

    fn prepare_identity_at(
        catalog: Catalog<'_>,
        name: Option<&str>,
        location: Option<&Path>,
        max_tool_result_bytes: OutputLimit,
    ) -> Result<CallPreparation, SkillLocationError> {
        prepare_identity(catalog, name, location, max_tool_result_bytes).map_err(|_| SkillLocationError::Invalid)
    }

    async fn prepare_input(
        &self,
        host: SkillHost<'_>,
        context: &ToolContext,
        input: &SkillArguments,
        retained: Option<&RetainedSkillCatalog<'_>>,
    ) -> Result<CallPreparation, PrepareInputError> {
        if context.cancel.is_cancelled() {
            return Err(PrepareInputError::Cancelled);
        }
        let resolved = Self::resolve_input_location(retained, input.location.as_deref())?;
        let catalog = retained.map(|value| Catalog {
            skills: value.skills,
            diagnostics: value.diagnostics,
        });

        if let Some(path) = resolved.as_deref() {
            if let Some(catalog) = catalog
                && catalog.skills.iter().any(|skill| skill.path() == path)
            {
                return Self::prepare_identity_at(
                    catalog,
                    input.name.as_deref(),
                    Some(path),
                    self.max_tool_result_bytes.unwrap_or(OutputLimit { max_bytes: 4096 }),
                )
                .map_err(PrepareInputError::from);
            }
            if input
                .location
                .as_ref()
                .and_then(|value| value.to_str())
                .is_some_and(|value| value.starts_with("skill:"))
            {
                let catalog = catalog.unwrap_or_default();
                return Self::prepare_identity_at(
                    catalog,
                    input.name.as_deref(),
                    Some(path),
                    self.max_tool_result_bytes.unwrap_or(OutputLimit { max_bytes: 4096 }),
                )
                .map_err(PrepareInputError::from);
            }
        }

        let home = self.home_for(context);
        let discovery = load_visible_skills_with_authorities(
            host,
            context.primary_root(),
            home.as_deref(),
            &self.managed_skills_dir,
            &self.policy,
            &self.authorities.current(),
        )
        .await;
        trace_diagnostics(&self.tracer, "skill_tool", &discovery.diagnostics);
        Self::prepare_identity_at(
            Catalog {
                skills: &discovery.skills,
                diagnostics: &discovery.diagnostics,
            },
            input.name.as_deref(),
            resolved.as_deref(),
            self.max_tool_result_bytes.unwrap_or(OutputLimit { max_bytes: 4096 }),
        )
        .map_err(PrepareInputError::from)
    }

    async fn load_selected(
        &self,
        host: SkillHost<'_>,
        input: &SkillArguments,
        prepared: &PreparedSkill,
        cancel: &trogonai_harness_host::CancelToken,
    ) -> Result<SkillExecution, trogonai_harness_skills::SkillResourceError> {
        let catalog = Catalog {
            skills: std::slice::from_ref(&prepared.skill),
            diagnostics: &prepared.diagnostics,
        };
        let authorities = self.authorities.current();
        let env = LoadEnv {
            host,
            tracer: &self.tracer,
            catalog,
            limits: &self.limits,
            max_tool_result_bytes: self.max_tool_result_bytes,
            authorities: &authorities,
        };
        let execution = if input.name.is_some() {
            load_skill(
                env,
                SkillRequest {
                    name: input.name.as_deref().unwrap_or(""),
                    location: Some(prepared.skill.path()),
                    resource: input.resource.as_deref(),
                    offset: input.offset,
                },
            )
            .await?
        } else {
            load_whole_by_location(env, prepared.skill.path(), input.resource.as_deref(), cancel).await?
        };
        if let Some(file) = execution.loaded_file() {
            self.load_log.record(file);
        }
        Ok(execution)
    }

    async fn load_input(
        &self,
        host: SkillHost<'_>,
        context: &ToolContext,
        input: &SkillArguments,
        resolved: Option<&PreparedSkill>,
        retained: Option<&RetainedSkillCatalog<'_>>,
    ) -> Result<(SkillExecution, Option<SkillUse>), ToolError> {
        if context.cancel.is_cancelled() {
            return Err(ToolError::Cancelled);
        }

        let selected;
        let prepared = if let Some(prepared) = resolved {
            prepared
        } else {
            let preparation =
                self.prepare_input(host, context, input, retained)
                    .await
                    .map_err(|error| match error {
                        PrepareInputError::Cancelled => ToolError::Cancelled,
                        PrepareInputError::Location(error) => {
                            ToolError::Failed(format!("skill failed: {}", skill_location_error_name(error)))
                        }
                    })?;
            match preparation {
                CallPreparation::Failure(output) => return Ok((execution_from_prepare_failure(output), None)),
                CallPreparation::Selected(prepared) => {
                    selected = prepared;
                    &selected
                }
            }
        };

        let execution = self
            .load_selected(host, input, prepared, &context.cancel)
            .await
            .map_err(skill_resource_error_to_tool_error)?;
        let skill = trogonai_harness_skills::skill_use(prepared.skill.name().as_str(), input.resource.as_deref());
        Ok((execution, skill))
    }

    /// The outcome of `execution`, naming the `skill` it used so telemetry can
    /// report it as `gen_ai.skill.name` and `gen_ai.skill.resource.name`.
    fn execution_to_outcome(
        &self,
        execution: SkillExecution,
        skill: Option<SkillUse>,
    ) -> Result<ToolOutcome, ToolError> {
        let mut notices = Vec::new();
        if let Some(notice) = execution.context_notice() {
            notices.push(notice.to_owned());
        }
        if let Some(notice) = execution.diagnostic_notice() {
            notices.push(notice.to_owned());
        }

        let refused = matches!(execution, SkillExecution::Failure(_));
        let complete =
            matches!(execution, SkillExecution::Loaded(_)) && execution.model_output().contains("complete=\"true\"");
        let content = execution.into_model_output();
        if refused {
            return Err(ToolError::Reported {
                message: content,
                observations: Box::new(ToolObservations {
                    context_notices: notices,
                    ..ToolObservations::default()
                }),
            });
        }

        let mut outcome = ToolOutcome::text(content);
        if complete {
            outcome = outcome.as_complete_skill();
        }
        if let Some(skill) = skill {
            outcome = outcome.using_skill(skill);
        }
        for notice in notices {
            outcome = outcome.noticing(notice);
        }
        Ok(outcome)
    }
}

fn prepare_failure_message(error_name: &str) -> String {
    format!("skill failed: {error_name}. Refresh available skills and retry with an exact advertised location.")
}

fn skill_location_error_name(error: SkillLocationError) -> &'static str {
    match error {
        SkillLocationError::Stale => "StaleSkillLocation",
        SkillLocationError::Invalid => "InvalidSkillLocation",
    }
}

/// Widens a failed read into a tool error, keeping cancellation distinct.
///
/// A whole-by-location read (no `input.name`) checks `context.cancel` between
/// chunks, matching `loadWholeByLocation`'s `cancel_flag`; a by-name read
/// does not, matching `loadByIdentity`'s absence of one. Either way, when
/// [`trogonai_harness_skills::SkillResourceError::Cancelled`] does come back, it is
/// refused the same way [`PrepareInputError::Cancelled`] already is above,
/// rather than reported as `"skill failed: ..."`.
fn skill_resource_error_to_tool_error(error: trogonai_harness_skills::SkillResourceError) -> ToolError {
    match error {
        trogonai_harness_skills::SkillResourceError::Cancelled => ToolError::Cancelled,
        error => ToolError::Failed(format!("skill failed: {error}")),
    }
}

fn execution_from_prepare_failure(output: ExecuteOutput) -> SkillExecution {
    SkillExecution::Failure(trogonai_harness_skills::SkillOutput {
        model_output: output.model_output,
        notice: output.notice,
        diagnostic_notice: output.diagnostic_notice,
        loaded_file: None,
    })
}

/// Selects a skill without reading it yet.
///
/// Decode failures are returned as [`CallPreparation::Failure`] rather than
/// [`ToolError::InvalidArguments`], because dispatch uses this on the path that
/// already passed validation.
pub async fn prepare_skill(
    tool: &SkillTool,
    arguments: &serde_json::Value,
    context: &ToolContext,
    retained: Option<&RetainedSkillCatalog<'_>>,
) -> Result<CallPreparation, ToolError> {
    let input = match SkillArguments::from_value(arguments) {
        Ok(input) => input,
        Err(ToolError::InvalidArguments(message)) => {
            return Ok(CallPreparation::Failure(ExecuteOutput {
                model_output: message,
                ..ExecuteOutput::default()
            }));
        }
        Err(error) => return Err(error),
    };

    match tool
        .prepare_input(SkillHost::from(&context.host), context, &input, retained)
        .await
    {
        Ok(preparation) => Ok(preparation),
        Err(PrepareInputError::Cancelled) => Err(ToolError::Cancelled),
        Err(PrepareInputError::Location(error)) => Ok(CallPreparation::Failure(ExecuteOutput {
            model_output: prepare_failure_message(skill_location_error_name(error)),
            ..ExecuteOutput::default()
        })),
    }
}

/// The home directory a conventionally named managed skills directory sits in.
fn home_from_skills_dir(directory: &Path) -> Option<PathBuf> {
    let mut walked = directory;
    for expected in MANAGED_SKILLS_SUFFIX.iter().rev() {
        if walked.file_name()? != *expected {
            return None;
        }
        walked = walked.parent()?;
    }
    if walked.as_os_str().is_empty() {
        return None;
    }
    Some(walked.to_path_buf())
}

#[async_trait(?Send)]
impl Tool for SkillTool {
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
        let request = SkillArguments::from_value(&arguments)?;
        let (execution, skill) = self
            .load_input(SkillHost::from(&context.host), context, &request, None, None)
            .await?;
        self.execution_to_outcome(execution, skill)
    }
}

#[cfg(test)]
mod tests;
