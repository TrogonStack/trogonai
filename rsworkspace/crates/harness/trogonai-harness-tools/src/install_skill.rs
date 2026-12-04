//! The tool that puts a skill into the managed root.
//!
//! An install needs more of the host than a tool call carries. [`ToolContext`]
//! hands over a filesystem and a clock and nothing else, while an install also
//! has to name a transaction directory nothing else will pick, wait on a lock,
//! and fetch a source that is not on this machine. Those seams are settled once
//! where the tool is registered, the same way the skill tool holds its ceilings,
//! because a tool that reaches the outside world only through the host has no
//! business being handed a second, parallel bag of configuration mid-call.

use crate::tool_schema::{ObjectSchema, Property, shipped_name};
use std::path::PathBuf;
use std::sync::Arc;

use async_trait::async_trait;
use std::fmt::Write as _;
use trogonai_harness_contracts::{
    CallPresentation, CommandCompatibility, Detail, ExecutionFailure, LabelArgKind, PermissionTarget, Tool,
    ToolContext, ToolError, ToolOutcome, ToolRisk, ToolSpec,
};
use trogonai_harness_host::private_state::PrivateStore;
use trogonai_harness_host::{CancelToken, Entropy, Timer};
use trogonai_harness_skills::{InstallHost, ManagedSkills, SkillFetcher, looks_like_install_command};
use trogonai_harness_text::ModelScalar;
use trogonai_harness_types::{ToolActivityKind, ToolName};

mod constants;
use constants::{CAPTURED_COMMAND_TOOL, INSTALL_SKILL_DESCRIPTION, UNAVAILABLE};

/// The surface an `install_skill` call names.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct InstallSkillArguments {
    /// Where to install from, in any of the forms `trogonai_harness_skills::InstallSource` reads.
    pub source: String,
    /// One skill out of a source that offers several.
    pub skill: Option<String>,
}

impl InstallSkillArguments {
    /// Reads the arguments of one call.
    ///
    /// # Errors
    ///
    /// Returns [`ToolError::InvalidArguments`] naming the field at fault.
    pub fn from_value(arguments: &serde_json::Value) -> Result<Self, ToolError> {
        let object = arguments
            .as_object()
            .ok_or_else(|| invalid("install_skill arguments must be an object"))?;

        let source = object
            .get("source")
            .ok_or_else(|| invalid("install_skill field \"source\" is required"))?
            .as_str()
            .ok_or_else(|| invalid("install_skill field \"source\" must be a string"))?
            .to_owned();

        let skill = match object.get("skill") {
            None => None,
            Some(value) => Some(
                value
                    .as_str()
                    .ok_or_else(|| invalid("install_skill field \"skill\" must be a string"))?
                    .to_owned(),
            ),
        };

        Ok(Self { source, skill })
    }
}

fn invalid(message: &str) -> ToolError {
    ToolError::InvalidArguments(message.to_owned())
}

/// What an install needs that a tool call does not carry.
///
/// Held together rather than as five constructor parameters because they are
/// never chosen separately: whoever can answer one of these questions can answer
/// all of them, and a host that can answer none of them cannot install at all.
pub struct InstallSeams {
    /// Where the lock that keeps two installs off one skill is held.
    pub locks: PrivateStore,
    /// The bytes that name a transaction directory nothing else will pick.
    pub entropy: Arc<dyn Entropy>,
    /// What a wait on a held lock sleeps on.
    pub timer: Arc<dyn Timer>,
    /// How a source that is not on this machine is fetched.
    pub fetcher: Arc<dyn SkillFetcher>,
    /// The directory a fetched source is cloned under.
    pub scratch_root: PathBuf,
}

impl std::fmt::Debug for InstallSeams {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("InstallSeams")
            .field("scratch_root", &self.scratch_root)
            .finish_non_exhaustive()
    }
}

/// Installs a skill from a source into the managed root.
#[derive(Debug)]
pub struct InstallSkillTool {
    spec: ToolSpec,
    managed_skills_dir: Option<PathBuf>,
    seams: InstallSeams,
}

impl InstallSkillTool {
    /// Builds the tool around the directory a managed install writes to.
    ///
    /// `managed_skills_dir` is [`None`] on a runtime that has no managed root.
    #[must_use]
    pub fn new(managed_skills_dir: Option<PathBuf>, seams: InstallSeams) -> Self {
        Self {
            spec: ToolSpec {
                name: shipped_name("install_skill"),
                description: INSTALL_SKILL_DESCRIPTION.into(),
                input_schema: ObjectSchema::open(
                    vec![
                        (
                            "source",
                            Property::string("GitHub repo, local path, skills.sh URL, owner/repo@skill spec, or a pasted npx skills add ... command."),
                        ),
                        ("skill", Property::string("Optional skill name filter for multi-skill repos.")),
                    ],
                    vec!["source"],
                )
                .to_value(),
                risk: ToolRisk::Reversible,
                permission_target: PermissionTarget::ToolName,
            },
            managed_skills_dir,
            seams,
        }
    }

    /// Installs from `source`, and says what arrived.
    async fn install(
        &self,
        source: &str,
        filter: Option<&str>,
        context: &ToolContext,
    ) -> Result<String, InstallRefusedError> {
        let Some(skills_dir) = self.managed_skills_dir.as_deref() else {
            return Ok(UNAVAILABLE.to_owned());
        };

        let cancel = CancelToken::new();
        let installer = ManagedSkills::new(InstallHost {
            files: context.host.files(),
            locks: &self.seams.locks,
            entropy: self.seams.entropy.as_ref(),
            clock: context.host.clock(),
            timer: self.seams.timer.as_ref(),
            cancel: &cancel,
            fetcher: self.seams.fetcher.as_ref(),
            scratch_root: &self.seams.scratch_root,
        });

        let result = installer
            .install_from_source(skills_dir, source, filter)
            .await
            .map_err(|error| InstallRefusedError(error.to_string()))?;

        if result.is_empty() {
            return Ok(no_match_output(source));
        }
        Ok(installed_output(&result.installed))
    }
}

/// Why an install did not happen, in the words the seam refused with.
///
/// A newtype rather than the `trogonai-harness-skills` error itself because the two callers
/// dress it differently: a decoded call reads a sentence and a pasted command
/// reads the structured body a shell failure is reported in.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{0}")]
struct InstallRefusedError(String);

/// What a call that installed something answers.
///
/// Every name is written through [`ModelScalar`], because a skill names itself
/// in its own frontmatter and a name holding markup would otherwise be read by
/// the model as structure the runtime put there.
fn installed_output(installed: &[String]) -> String {
    let mut out = String::new();
    writeln!(out, "Installed {} skill(s) into trogonai.", installed.len()).expect("writing into a String cannot fail");
    for name in installed {
        writeln!(out, "- {}", ModelScalar::encode(name)).expect("writing into a String cannot fail");
    }
    out
}

/// What a call that found nothing to install answers.
///
/// The source is echoed so a person who pasted the wrong thing can see what the runtime read, and
/// encoded for the same reason a name is.
fn no_match_output(source: &str) -> String {
    format!(
        "No matching skills were installed into trogonai from {}.",
        ModelScalar::encode(source)
    )
}

#[async_trait(?Send)]
impl Tool for InstallSkillTool {
    fn spec(&self) -> &ToolSpec {
        &self.spec
    }

    fn requires_approval(&self) -> bool {
        true
    }

    fn command_compatibility(&self) -> Option<&dyn CommandCompatibility> {
        Some(self)
    }

    fn presentation(&self) -> CallPresentation {
        CallPresentation::new(ToolActivityKind::Write)
            .labelled("Installing skill", "Installed skill")
            .naming(LabelArgKind::Source, "skill")
    }

    async fn call(&self, arguments: serde_json::Value, context: &ToolContext) -> Result<ToolOutcome, ToolError> {
        let request = InstallSkillArguments::from_value(&arguments)?;
        let output = self
            .install(&request.source, request.skill.as_deref(), context)
            .await
            .map_err(|error| ToolError::Failed(format!("install_skill failed: {error}")))?;
        Ok(ToolOutcome::text(output))
    }
}

#[async_trait]
impl CommandCompatibility for InstallSkillTool {
    fn matches(&self, command: &str) -> bool {
        looks_like_install_command(command)
    }

    async fn execute(&self, command: &str, context: &ToolContext) -> Result<ToolOutcome, ToolError> {
        // The whole command line is the source: reading the `npx skills add`
        // words back off it is the parse's business, not this tool's.
        let output = self.install(command, None, context).await.map_err(|error| {
            ToolError::Failed(
                ExecutionFailure::new(
                    ToolName::new(CAPTURED_COMMAND_TOOL).expect("static name"),
                    "terminal failed",
                )
                .with_detail(Detail::text("error", error.to_string()))
                .to_json(),
            )
        })?;
        Ok(ToolOutcome::text(output))
    }
}

#[cfg(test)]
mod tests;
