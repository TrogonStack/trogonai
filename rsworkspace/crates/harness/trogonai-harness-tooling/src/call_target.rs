//! What the rules are matched against, for any call at all.

use trogonai_harness_contracts::{PermissionTarget, Tool, is_explicit_permission_identity};
use trogonai_harness_host::fs::FsError;
use trogonai_harness_mcp::runtime::{DynamicToolAvailability, RuntimeCapabilities, ToolSchemaResult};
use trogonai_harness_permissions::target::{
    CallTarget, CallTargets, TargetError, TargetResolver, TargetRole, WorkspaceTargets,
};
use trogonai_harness_types::ToolName;
use trogonai_harness_workspace::ResolveError;

use crate::registry::Registry;
use crate::run_command::{CommandHost, RunCommandError, run_command_context};
use trogonai_harness_contracts::ToolContext;

/// Which tools reached the runtime over a protocol rather than being built in.
#[async_trait::async_trait(?Send)]
pub trait DynamicToolCatalog {
    /// Whether a tool of this name is being advertised right now.
    async fn is_available(&self, name: &ToolName) -> bool;

    /// The argument schema a reviewer should be shown for one of these tools.
    ///
    /// Nothing is a hole in the evidence rather than a tool with no arguments, which is why a
    /// reviewer is told which it is.
    async fn schema(&self, name: &ToolName) -> Option<String> {
        let _ = name;
        None
    }
}

/// A catalog for a build that advertises nothing.
#[derive(Debug, Clone, Copy, Default)]
pub struct NoDynamicTools;

#[async_trait::async_trait(?Send)]
impl DynamicToolCatalog for NoDynamicTools {
    async fn is_available(&self, _name: &ToolName) -> bool {
        false
    }
}

/// The dynamic tools one model step advertised, asked of the runtime that holds
/// them.
///
/// The advertised list is what the MODEL selected, so trusting it alone would let a model name
/// a tool into existence on a path whose whole job is deciding what it may do. The runtime is
/// what actually holds the tool, so trusting it alone would make every tool on a connected
/// server callable without selection. A catalog with no runtime to ask answers no, which is
/// what [`NoDynamicTools`] answers, for the same reason rather than by coincidence.
pub struct AdvertisedDynamicTools<'step> {
    advertised: &'step [&'step str],
    runtime: RuntimeCapabilities<'step>,
}

impl<'step> AdvertisedDynamicTools<'step> {
    /// The tools `advertised` to this step, answered against `runtime`.
    ///
    /// `advertised` is borrowed rather than owned because it is settled once per step and read
    /// once per call.
    #[must_use]
    pub const fn new(advertised: &'step [&'step str], runtime: RuntimeCapabilities<'step>) -> Self {
        Self { advertised, runtime }
    }
}

impl std::fmt::Debug for AdvertisedDynamicTools<'_> {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("AdvertisedDynamicTools")
            .field("advertised", &self.advertised)
            .field("runtime", &self.runtime)
            .finish()
    }
}

#[async_trait::async_trait(?Send)]
impl DynamicToolCatalog for AdvertisedDynamicTools<'_> {
    /// Both callers apply it before asking: `name_or_command_target` reaches
    /// this only where `Registry::get` returned nothing, and
    /// `resolved_admission.rs` writes `!admission.is_registered() &&` in front
    /// of the call. Re-deriving it would mean holding a second registry
    /// reference that could disagree with the one the caller judged against,
    /// and a disagreement there decides whether a name is judged as a builtin
    /// or as a protocol tool. One registry, held by the caller.
    async fn is_available(&self, name: &ToolName) -> bool {
        DynamicToolAvailability {
            is_registered_tool: false,
            advertised: self.advertised,
            runtime: self.runtime,
        }
        .is_available(name.as_str())
        .await
    }

    /// A rejected schema and an unreadable runtime both read as no schema.
    ///
    /// That is the safe direction on this path, since a reviewer shown no schema asks about the
    /// call rather than about arguments it was told nothing about, but it is a real narrowing
    /// and it is recorded as one rather than hidden here.
    async fn schema(&self, name: &ToolName) -> Option<String> {
        let catalog = self.runtime.catalog?;
        // This reviewer-facing lookup has no cancel token of its own to
        // forward; see `mcp_dispatch::run_select` for the same gap on the
        // meta-tool path.
        match catalog.schema_for(name.as_str(), self.runtime.access, None).await {
            Ok(Some(ToolSchemaResult::Selected(payload))) => Some(payload.model_output),
            Ok(Some(ToolSchemaResult::Rejected(_)) | None) | Err(_) => None,
        }
    }
}

/// Why a call could not be reduced to something the rules can be read against.
#[derive(Debug, thiserror::Error)]
pub enum CallTargetError {
    /// Nothing is registered under this name and nothing advertises it.
    #[error("no tool is registered under {0}")]
    UnsupportedTool(ToolName),
    /// The call runs a command, and the command could not be settled.
    #[error(transparent)]
    Command(#[from] RunCommandError),
    /// The call names paths, and they could not be resolved.
    #[error(transparent)]
    Target(#[from] TargetError),
    /// The command's target would not read back as the command that runs.
    #[error("the command cannot be judged: {0}")]
    AmbiguousCommand(&'static str),
}

/// Everything needed to say what one call is judged against.
///
/// Held together in one value because a caller that mixed a registry from one place with a
/// workspace from another would judge calls against a workspace their tools cannot reach.
pub struct CallJudgement<'a> {
    /// The tools this build has.
    pub registry: &'a Registry,
    /// How a path argument becomes a target.
    pub targets: &'a WorkspaceTargets,
    /// The call's own surroundings, which carry the reachable directories.
    pub context: &'a ToolContext,
    /// What a command decision would be made against.
    pub command: &'a CommandHost<'a>,
    /// What is being advertised over a protocol.
    pub dynamic: &'a dyn DynamicToolCatalog,
}

impl CallJudgement<'_> {
    /// The same judgement, with what is being advertised answered by `dynamic`.
    #[must_use]
    pub fn judging_by<'d>(&'d self, dynamic: &'d dyn DynamicToolCatalog) -> CallJudgement<'d> {
        CallJudgement {
            registry: self.registry,
            targets: self.targets,
            context: self.context,
            command: self.command,
            dynamic,
        }
    }

    /// Every target this call must be judged against, most important first.
    ///
    /// # Errors
    ///
    /// Returns [`CallTargetError`] when nothing answers to the name, when the
    /// command cannot be settled, or when a path argument cannot be resolved.
    /// A tool that declares a file mutation is refused with
    /// [`TargetError::TypedMutationRequired`], because it is judged by the
    /// change it makes rather than by a target.
    pub async fn targets(
        &self,
        name: &ToolName,
        arguments: &serde_json::Value,
    ) -> Result<CallTargets, CallTargetError> {
        if let Some(tool) = self.registry.get(name) {
            refuse_declared_mutation(tool.as_ref(), arguments)?;
        }
        if let Some(target) = self.name_or_command_target(name, arguments).await? {
            return Ok(CallTargets::one(TargetRole::Target, target));
        }
        let tool = self
            .registry
            .get(name)
            .ok_or_else(|| CallTargetError::UnsupportedTool(name.clone()))?;
        Ok(self.targets.resolve_all(tool.spec(), arguments, self.context).await?)
    }

    /// The single target a caller that can only handle one judges this call by.
    ///
    /// # Errors
    ///
    /// Returns [`CallTargetError`] for the same three reasons as
    /// [`CallJudgement::targets`].
    pub async fn target(&self, name: &ToolName, arguments: &serde_json::Value) -> Result<CallTarget, CallTargetError> {
        if let Some(tool) = self.registry.get(name) {
            refuse_declared_mutation(tool.as_ref(), arguments)?;
        }
        if let Some(target) = self.name_or_command_target(name, arguments).await? {
            return Ok(target);
        }
        let tool = self
            .registry
            .get(name)
            .ok_or_else(|| CallTargetError::UnsupportedTool(name.clone()))?;
        Ok(self.targets.resolve(tool.spec(), arguments, self.context).await?)
    }

    /// The target an inherited authority is asked about, even when there is
    /// nothing there.
    ///
    /// Three of the four adapters call the plain [`CallJudgement::target`] and only the
    /// subagent adapter calls this one, because a child inherits an authority and needs a
    /// decision for a path that does not exist yet: the tool's own "no such file" is a report
    /// about the workspace, and letting it out before anyone has said the child may look there
    /// answers a question nobody permitted.
    ///
    /// So a resolution that failed only because the filesystem could not find
    /// the entry falls back to where the entry would be, and then to what the
    /// call asked for, normalized and checked against the reachable
    /// directories. Every other failure is returned as it arrived. Neither
    /// fallback establishes that anything exists, and neither is an
    /// authorization.
    ///
    /// Both declare [`PermissionTarget::PathExisting`] and neither carries a `path` argument,
    /// so both fallbacks would refuse them for the wrong reason and bury the real resolution
    /// failure under a complaint about a missing argument.
    ///
    /// # Errors
    ///
    /// Returns [`CallTargetError`] for the same three reasons as
    /// [`CallJudgement::target`], and for whatever a fallback ran into when a
    /// fallback was taken.
    pub async fn live_authority_target(
        &self,
        name: &ToolName,
        arguments: &serde_json::Value,
    ) -> Result<CallTarget, CallTargetError> {
        let refused = match self.target(name, arguments).await {
            Ok(target) => return Ok(target),
            Err(refused) => refused,
        };
        if !recoverable_call_failure(&refused) {
            return Err(refused);
        }
        let Some(tool) = self.registry.get(name) else {
            return Err(refused);
        };
        let spec = tool.spec();
        if spec.permission_target != PermissionTarget::PathExisting
            || matches!(name.as_str(), "rename_file" | "copy_file")
        {
            return Err(refused);
        }
        match self.targets.missing_path_target(spec, arguments, self.context).await {
            Ok(target) => Ok(target),
            Err(missing) if recoverable_target_failure(&missing) => {
                Ok(self.targets.unresolved_path_target(spec, arguments, self.context)?)
            }
            Err(missing) => Err(missing.into()),
        }
    }

    /// The target of a call judged by something other than its arguments.
    ///
    /// Nothing here means the call is judged by its arguments after all.
    async fn name_or_command_target(
        &self,
        name: &ToolName,
        arguments: &serde_json::Value,
    ) -> Result<Option<CallTarget>, CallTargetError> {
        let Some(tool) = self.registry.get(name) else {
            return if self.dynamic.is_available(name).await {
                Ok(Some(CallTarget::new(name.as_str())))
            } else {
                Err(CallTargetError::UnsupportedTool(name.clone()))
            };
        };
        if !tool.uses_command_authority(arguments) {
            return Ok(None);
        }
        Ok(Some(self.command_target(name, arguments).await?))
    }

    /// What a command is judged as: where it runs, and what it is.
    ///
    /// The identity rather than the command text, so a command approved under one environment
    /// cannot be replayed under another, and the directory alongside it, so an approval given
    /// here is not an approval given anywhere.
    async fn command_target(
        &self,
        name: &ToolName,
        arguments: &serde_json::Value,
    ) -> Result<CallTarget, CallTargetError> {
        let context = run_command_context(self.registry, name, arguments, self.command)
            .await
            .map_err(|error| match error {
                // A directory to run in that the model named wrong is a path like any other.
                RunCommandError::Resolve(failure) => CallTargetError::Target(failure.into()),
                other => CallTargetError::Command(other),
            })?;
        // The target is read back by splitting at its first `::` and then
        // stripping an encoded environment from what follows, so a directory
        // holding `::` or a command spelled like an encoded environment would
        // be matched against the rules as some other command than the one that
        // runs. Neither can be written unambiguously, so neither is judged.
        if context.resolved_cwd.contains("::") {
            return Err(CallTargetError::AmbiguousCommand("its directory contains `::`"));
        }
        if is_explicit_permission_identity(&context.command) {
            return Err(CallTargetError::AmbiguousCommand(
                "it starts like an encoded shell environment",
            ));
        }
        let identity = crate::run_command::command_permission_identity(&context);
        Ok(CallTarget::new(format!(
            "{}::{}",
            context.resolved_cwd,
            identity.as_str()
        )))
    }
}

/// Refuses to reduce a declared file mutation to a target.
///
/// A tool that declares a change to a file is judged by the change it makes, through the
/// file-mutation contract, never by a path its arguments name. The declaration is what makes it
/// one, whatever the tool is called. Arguments that are not an object are refused for that first,
/// the way planning any other call's target refuses them.
fn refuse_declared_mutation(tool: &dyn Tool, arguments: &serde_json::Value) -> Result<(), TargetError> {
    if tool.file_mutation().is_none() {
        return Ok(());
    }
    Err(TargetError::declared_mutation(&tool.spec().name, arguments))
}

/// Whether a target refusal is the filesystem saying it could not find the
/// entry, rather than the call being unjudgeable.
fn recoverable_target_failure(error: &TargetError) -> bool {
    matches!(
        error,
        TargetError::Resolve(ResolveError::Fs(
            FsError::NotFound(_) | FsError::WrongKind(_) | FsError::PermissionDenied(_)
        ))
    )
}

/// The same question about the refusal a whole judgement came back with.
///
/// Only a target refusal can qualify. Narrowing it here cannot change an outcome and says which
/// failures the fallback is for.
fn recoverable_call_failure(error: &CallTargetError) -> bool {
    matches!(error, CallTargetError::Target(target) if recoverable_target_failure(target))
}
