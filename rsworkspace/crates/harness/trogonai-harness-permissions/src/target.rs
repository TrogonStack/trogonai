//! What the rules are asked about.
//!
//! The reduction splits in two, and the split is the reason this is a trait.
//! Deciding *what* to reduce needs only the arguments and the tool's declared
//! [`PermissionTarget`]; turning a path argument into the location it names
//! needs a filesystem. [`ArgumentTargets`] does the first half and refuses the
//! second; [`WorkspaceTargets`] does both.

use std::path::Path;

use async_trait::async_trait;
use trogonai_harness_contracts::{PermissionTarget, ToolContext, ToolSpec};
use trogonai_harness_types::ToolName;
use trogonai_harness_workspace::{
    AccessScope, PathResolver, PathScope, ResolveError, ResolveMode, WorkspaceRoot, WorkspaceRootError,
};

use crate::domain::{DomainPattern, DomainPatternError};
use crate::rule::{WEB_FETCH_PERMISSION, WEB_SEARCH_PERMISSION};

/// The string a call is judged as.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CallTarget(String);

impl CallTarget {
    /// Names a target directly.
    #[must_use]
    pub fn new(target: impl Into<String>) -> Self {
        Self(target.into())
    }

    /// The target text.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl std::fmt::Display for CallTarget {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

/// What part one path plays in the call that names it.
///
/// An enum spells the set once, so a caller matching on the role cannot miss an arm and a typo
/// cannot invent a role nobody handles.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum TargetRole {
    /// The one thing the call is about.
    Target,
    /// Where a move or a copy reads from.
    Source,
    /// Where a move or a copy writes to.
    Destination,
    /// The directory that will hold something being created.
    Parent,
    /// One of several images a call presents.
    Image,
}

impl TargetRole {
    /// The role name used on the wire.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Target => "target",
            Self::Source => "source",
            Self::Destination => "destination",
            Self::Parent => "parent",
            Self::Image => "image",
        }
    }
}

impl std::fmt::Display for TargetRole {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

/// One target, and what it is to the call.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RoleTarget {
    /// What part this path plays.
    pub role: TargetRole,
    /// The string the rules are matched against.
    pub target: CallTarget,
}

impl RoleTarget {
    /// Names a target in a role.
    #[must_use]
    pub fn new(role: TargetRole, target: CallTarget) -> Self {
        Self { role, target }
    }
}

/// Every target one call must be judged against.
///
/// Never empty, by construction. Here the first target is a field, so there is no such branch
/// to write.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CallTargets {
    primary: RoleTarget,
    rest: Vec<RoleTarget>,
}

impl CallTargets {
    /// A call that names exactly one thing.
    #[must_use]
    pub fn one(role: TargetRole, target: CallTarget) -> Self {
        Self {
            primary: RoleTarget::new(role, target),
            rest: Vec::new(),
        }
    }

    /// A call that names several, most important first.
    #[must_use]
    pub fn of(primary: RoleTarget, rest: Vec<RoleTarget>) -> Self {
        Self { primary, rest }
    }

    /// The target a caller that can only handle one should use.
    #[must_use]
    pub fn primary(&self) -> &RoleTarget {
        &self.primary
    }

    /// Every target, primary first.
    pub fn iter(&self) -> impl Iterator<Item = &RoleTarget> {
        std::iter::once(&self.primary).chain(self.rest.iter())
    }

    /// How many targets this call names. Never zero.
    #[must_use]
    pub fn count(&self) -> usize {
        1 + self.rest.len()
    }

    /// The target playing a given part, when the call has one.
    #[must_use]
    pub fn get(&self, role: TargetRole) -> Option<&CallTarget> {
        self.iter().find(|entry| entry.role == role).map(|entry| &entry.target)
    }
}

/// What shape of thing a call's target is.
///
/// It is kept as an enum rather than collapsed to that one boolean because the arms also say
/// what the resolver had to do to produce the target, which a later phase needs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum TargetKind {
    /// Nothing in the call names a target.
    #[default]
    None,
    /// A path that had to already exist.
    ExistingPath,
    /// A path that was resolved if it existed and taken as written if not.
    OptionalExistingPath,
    /// A path being created, resolved through the parent that will hold it.
    CreatedPathParent,
    /// A path whose parent had to already exist.
    ExistingPathParent,
    /// The directory a command runs in.
    CommandCwd,
    /// A URL, reduced to the domain the rules are written against.
    Url,
}

impl From<PermissionTarget> for TargetKind {
    /// What a tool's declared target reduces to once a call has been resolved.
    ///
    /// The two enums stay separate because one is what a tool declares and the other is what a
    /// resolver produced, and a resolver that fell back to a different shape has to be able to
    /// say so.
    fn from(target: PermissionTarget) -> Self {
        match target {
            PermissionTarget::ToolName => Self::None,
            PermissionTarget::PathExisting => Self::ExistingPath,
            PermissionTarget::PathOptionalExisting => Self::OptionalExistingPath,
            PermissionTarget::PathCreateParent => Self::CreatedPathParent,
            PermissionTarget::PathExistingParent => Self::ExistingPathParent,
            PermissionTarget::CommandCwd => Self::CommandCwd,
            PermissionTarget::Url => Self::Url,
        }
    }
}

impl TargetKind {
    /// Whether the target names a path in the filesystem.
    ///
    /// A command's cwd is a path but not the thing being judged, so it answers
    /// `false`: widening a shell approval to every command under a directory is
    /// not the same offer as widening a read to every file under one.
    #[must_use]
    pub const fn is_path(self) -> bool {
        matches!(
            self,
            Self::ExistingPath | Self::OptionalExistingPath | Self::CreatedPathParent | Self::ExistingPathParent
        )
    }
}

/// Why a call could not be reduced to a target.
///
/// Every arm is a refusal, never a fallback. A gate that guesses a target judges
/// the wrong string, and judging the wrong string is how an allow rule written
/// for one path comes to cover another.
#[derive(Debug, thiserror::Error)]
pub enum TargetError {
    /// The arguments were not a JSON object.
    #[error("arguments were not a JSON object")]
    NotAnObject,
    /// A required argument was absent or not a string.
    #[error("{tool} needs a string `{argument}` argument")]
    MissingArgument {
        /// Tool that was called.
        tool: ToolName,
        /// Argument that was missing.
        argument: &'static str,
    },
    /// A URL argument had no host to scope the permission to.
    #[error(transparent)]
    Domain(#[from] DomainPatternError),
    /// The target is a path, and this resolver cannot reach a filesystem.
    #[error(
        "judging {0} needs workspace path resolution; supply a resolver that can \
         canonicalize paths"
    )]
    NeedsPathResolution(ToolName),
    /// The tool authorizes itself through the file-mutation contract instead.
    ///
    /// A tool that declares a file mutation is judged against the entry it
    /// replaces and the identity it had when it was read, which no argument
    /// string carries. Reducing it to a path here would authorize the
    /// arguments rather than the file. Whether a tool is one is read from its
    /// declaration, which this module never sees, so the caller holding the
    /// tool refuses with this before planning a target at all.
    #[error("{0} is authorized through the file mutation contract, not by target")]
    TypedMutationRequired(ToolName),
    /// The call needs a workspace and none was supplied.
    #[error("no workspace root is available to judge {0} against")]
    NoWorkspace(ToolName),
    /// The configured workspace root cannot bound anything.
    #[error(transparent)]
    Workspace(#[from] WorkspaceRootError),
    /// The path could not be resolved.
    #[error(transparent)]
    Resolve(#[from] ResolveError),
}

impl TargetError {
    /// Why a call to a tool that declares a file mutation has no target.
    ///
    /// Arguments that are not an object are refused for that first, the way
    /// planning any other call's target refuses them, so a declared change is
    /// refused for the same reason in the same order wherever it is asked.
    #[must_use]
    pub fn declared_mutation(tool: &ToolName, arguments: &serde_json::Value) -> Self {
        if !arguments.is_object() {
            return Self::NotAnObject;
        }
        Self::TypedMutationRequired(tool.clone())
    }
}

/// Reduces a call to the string the rules are matched against.
#[async_trait]
pub trait TargetResolver: Send + Sync {
    /// Derives the target, or explains why it cannot.
    async fn resolve(
        &self,
        spec: &ToolSpec,
        arguments: &serde_json::Value,
        context: &ToolContext,
    ) -> Result<CallTarget, TargetError>;

    /// Derives every target the call names, most important first.
    ///
    /// Kept separate from [`TargetResolver::resolve`] rather than derived from
    /// it, because for a creation the two genuinely disagree: the singular
    /// reduction judges the directory that will hold the new entry, while this
    /// names the entry first and the directory second. Collapsing them would
    /// silently change which string a rule is matched against.
    async fn resolve_all(
        &self,
        spec: &ToolSpec,
        arguments: &serde_json::Value,
        context: &ToolContext,
    ) -> Result<CallTargets, TargetError> {
        Ok(CallTargets::one(
            TargetRole::Target,
            self.resolve(spec, arguments, context).await?,
        ))
    }
}

mod constants;
use constants::EXTERNAL_PATH_TOOLS;

/// A path argument, and what the rules want made of it.
struct PathPlan {
    input: String,
    mode: ResolveMode,
    reach: Reach,
    /// Judge the directory the entry sits in rather than the entry.
    parent: bool,
    /// Appended as `{resolved}::{command}` once the location is known.
    command: Option<String>,
}

/// Which directories a path argument is allowed to name.
///
/// That leaves the answer depending on which function a call site reached for rather than on
/// the tool. Here it is a property of the tool, decided once in [`reach_for`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Reach {
    /// Resolved against the primary root alone, under this scope rule.
    PrimaryRoot(PathScope),
}

/// What is left to do after the arguments have been read.
enum Plan {
    /// The target needs nothing further.
    Ready(CallTarget),
    /// A path has to be resolved first.
    Path(PathPlan),
}

/// The call's arguments, read as the object every target rule assumes.
struct Arguments<'a> {
    object: &'a serde_json::Map<String, serde_json::Value>,
    tool: &'a ToolName,
}

impl<'a> Arguments<'a> {
    fn read(arguments: &'a serde_json::Value, tool: &'a ToolName) -> Result<Self, TargetError> {
        let object = if arguments.is_null() {
            &EMPTY
        } else {
            arguments.as_object().ok_or(TargetError::NotAnObject)?
        };
        Ok(Self { object, tool })
    }

    fn string(&self, key: &str) -> Option<&'a str> {
        self.object.get(key).and_then(serde_json::Value::as_str)
    }

    fn required(&self, key: &'static str) -> Result<&'a str, TargetError> {
        self.string(key).ok_or_else(|| TargetError::MissingArgument {
            tool: self.tool.clone(),
            argument: key,
        })
    }
}

/// Reads the arguments and decides what the target is, or what it depends on.
fn plan(spec: &ToolSpec, arguments: &serde_json::Value, context: &ToolContext) -> Result<Plan, TargetError> {
    let args = Arguments::read(arguments, &spec.name)?;
    let name = spec.name.as_str();
    let existing_path = |input: &str, parent: bool| {
        Plan::Path(PathPlan {
            input: input.to_string(),
            mode: ResolveMode::Existing,
            reach: reach_for(name),
            parent,
            command: None,
        })
    };

    match name {
        "install_skill" => {
            let source = args.required("source")?;
            return Ok(Plan::Ready(match args.string("skill") {
                Some(skill) => CallTarget::new(format!("{source}#{skill}")),
                None => CallTarget::new(source),
            }));
        }
        "skill" => return Ok(Plan::Ready(CallTarget::new(args.required("name")?))),
        WEB_SEARCH_PERMISSION => return Ok(Plan::Ready(CallTarget::new(WEB_SEARCH_PERMISSION))),
        WEB_FETCH_PERMISSION => {
            return Ok(Plan::Ready(CallTarget::new(
                DomainPattern::from_url(args.required("url")?)?.as_str(),
            )));
        }
        _ => {}
    }

    Ok(match spec.permission_target {
        PermissionTarget::CommandCwd => {
            let command = args.required("command")?.to_string();
            match args.string("cwd") {
                None | Some(".") => {
                    let root = context
                        .primary_root()
                        .ok_or_else(|| TargetError::NoWorkspace(spec.name.clone()))?;
                    Plan::Ready(CallTarget::new(format!("{}::{command}", root.display())))
                }
                Some(cwd) if cwd.trim_ascii().eq_ignore_ascii_case("null") => {
                    let root = context
                        .primary_root()
                        .ok_or_else(|| TargetError::NoWorkspace(spec.name.clone()))?;
                    Plan::Ready(CallTarget::new(format!("{}::{command}", root.display())))
                }
                Some(cwd) => Plan::Path(PathPlan {
                    input: cwd.to_string(),
                    mode: ResolveMode::Existing,
                    reach: Reach::PrimaryRoot(PathScope::WorkspaceOrExternal),
                    parent: false,
                    command: Some(command),
                }),
            }
        }
        PermissionTarget::Url => Plan::Ready(CallTarget::new(args.required("url")?)),
        PermissionTarget::PathOptionalExisting => match args.string("path") {
            None | Some("") | Some(".") => {
                let root = context
                    .primary_root()
                    .ok_or_else(|| TargetError::NoWorkspace(spec.name.clone()))?;
                Plan::Ready(CallTarget::new(root.display().to_string()))
            }
            Some(path) => existing_path(path, false),
        },
        PermissionTarget::PathExisting => existing_path(args.required("path")?, false),
        PermissionTarget::PathExistingParent => existing_path(args.required("path")?, true),
        PermissionTarget::PathCreateParent => Plan::Path(PathPlan {
            input: args.required("path")?.to_string(),
            mode: ResolveMode::Create,
            reach: reach_for(name),
            parent: true,
            command: None,
        }),
        PermissionTarget::ToolName => Plan::Ready(CallTarget::new(name)),
    })
}

/// Whether a tool's path arguments may deliberately name somewhere outside the
/// workspace.
///
/// Public because the answer is keyed on the tool's advertised name, and only
/// the crate registering that name can check the two still agree.
#[must_use]
pub fn reaches_outside_the_workspace(tool: &str) -> bool {
    EXTERNAL_PATH_TOOLS.contains(&tool)
}

fn reach_for(tool: &str) -> Reach {
    Reach::PrimaryRoot(scope_for(tool))
}

fn scope_for(tool: &str) -> PathScope {
    if reaches_outside_the_workspace(tool) {
        PathScope::WorkspaceOrExternal
    } else {
        PathScope::WorkspaceOnly
    }
}

/// Turns a resolved location into the string the rules see.
fn judged(resolved: &Path, plan: &PathPlan) -> CallTarget {
    let path = if plan.parent {
        resolved.parent().unwrap_or(resolved)
    } else {
        resolved
    };
    match &plan.command {
        Some(command) => CallTarget::new(format!("{}::{command}", path.display())),
        None => CallTarget::new(path.display().to_string()),
    }
}

/// Derives every target that needs no filesystem.
///
/// Web, skill, and shell targets are argument text; path targets are not,
/// because a rule is matched against the location a call actually touches, and
/// finding that means following symlinks. Those tools refuse here rather than
/// being judged on the path the model happened to type.
#[derive(Debug, Clone, Copy, Default)]
pub struct ArgumentTargets;

#[async_trait]
impl TargetResolver for ArgumentTargets {
    async fn resolve(
        &self,
        spec: &ToolSpec,
        arguments: &serde_json::Value,
        context: &ToolContext,
    ) -> Result<CallTarget, TargetError> {
        match plan(spec, arguments, context)? {
            Plan::Ready(target) => Ok(target),
            Plan::Path(_) => Err(TargetError::NeedsPathResolution(spec.name.clone())),
        }
    }
}

/// Derives every target, resolving paths against the workspace.
pub struct WorkspaceTargets {
    resolver: PathResolver,
}

impl WorkspaceTargets {
    /// Wraps a path resolver.
    #[must_use]
    pub fn new(resolver: PathResolver) -> Self {
        Self { resolver }
    }

    /// The resolver every target here is found with.
    ///
    /// A caller that resolves a path of its own alongside these targets has to
    /// resolve it against the same filesystem, or it judges one call against two
    /// different pictures of the disk.
    #[must_use]
    pub const fn resolver(&self) -> &PathResolver {
        &self.resolver
    }

    /// Resolves one path argument to the location it actually names.
    ///
    /// Stops before the parent and command steps in [`judged`], so a caller that
    /// needs both an entry and the directory holding it pays for one resolution
    /// rather than two.
    async fn locate(
        &self,
        plan: &PathPlan,
        spec: &ToolSpec,
        context: &ToolContext,
    ) -> Result<std::path::PathBuf, TargetError> {
        let scope = scope_of(spec, context)?;
        let Reach::PrimaryRoot(rule) = plan.reach;
        Ok(self
            .resolver
            .resolve(scope.primary(), &plan.input, plan.mode, rule)
            .await?
            .into_path())
    }

    /// The location an existing-path call names, without requiring it to be there.
    ///
    /// A call whose path is not there still has to be judged before the tool may say so: the
    /// tool's own "no such file" is a report about the workspace, and handing it to a model
    /// that was never allowed to look would answer a question nobody permitted. Resolving in
    /// create mode names where the entry would be, which is enough to ask the rules about and
    /// not enough to read anything.
    ///
    /// # Errors
    ///
    /// Returns [`TargetError`] when the call carries no usable `path` argument,
    /// when no workspace is configured, or when even the create-mode resolution
    /// cannot reach a location, which happens when an ancestor directory is the
    /// part that is missing.
    pub async fn missing_path_target(
        &self,
        spec: &ToolSpec,
        arguments: &serde_json::Value,
        context: &ToolContext,
    ) -> Result<CallTarget, TargetError> {
        let args = Arguments::read(arguments, &spec.name)?;
        let plan = PathPlan {
            input: args.required("path")?.to_string(),
            mode: ResolveMode::Create,
            reach: reach_for(spec.name.as_str()),
            parent: false,
            command: None,
        };
        let resolved = self.locate(&plan, spec, context).await?;
        Ok(judged(&resolved, &plan))
    }

    /// What the call asked for, when the filesystem could not say what it is.
    ///
    /// What is left is the request itself, normalized and checked against the directories the
    /// session may reach.
    ///
    /// Not async, because no filesystem is reached. It establishes that the
    /// request stayed in scope. It does not establish that anything exists, and
    /// it is not an authorization.
    ///
    /// # Errors
    ///
    /// Returns [`TargetError`] when the call carries no usable `path` argument,
    /// when no workspace is configured, or when the request normalizes to
    /// somewhere outside every reachable directory.
    pub fn unresolved_path_target(
        &self,
        spec: &ToolSpec,
        arguments: &serde_json::Value,
        context: &ToolContext,
    ) -> Result<CallTarget, TargetError> {
        let args = Arguments::read(arguments, &spec.name)?;
        let input = args.required("path")?;
        let resolved = scope_of(spec, context)?.resolve_lexically(input)?;
        Ok(CallTarget::new(resolved.display().to_string()))
    }
}

/// The directories the call may reach, read off the context it runs in.
///
/// Here the roots are already on [`ToolContext`], so there is one function per question and the
/// scope is derived where it is needed.
fn scope_of(spec: &ToolSpec, context: &ToolContext) -> Result<AccessScope, TargetError> {
    let mut roots = context.workspace_roots.iter();
    let primary = roots
        .next()
        .ok_or_else(|| TargetError::NoWorkspace(spec.name.clone()))?;
    Ok(AccessScope::new(
        WorkspaceRoot::new(primary.clone())?,
        roots.cloned().map(WorkspaceRoot::new).collect::<Result<Vec<_>, _>>()?,
    ))
}

#[async_trait]
impl TargetResolver for WorkspaceTargets {
    async fn resolve(
        &self,
        spec: &ToolSpec,
        arguments: &serde_json::Value,
        context: &ToolContext,
    ) -> Result<CallTarget, TargetError> {
        let plan = match plan(spec, arguments, context)? {
            Plan::Ready(target) => return Ok(target),
            Plan::Path(plan) => plan,
        };
        let resolved = self.locate(&plan, spec, context).await?;
        Ok(judged(&resolved, &plan))
    }

    async fn resolve_all(
        &self,
        spec: &ToolSpec,
        arguments: &serde_json::Value,
        context: &ToolContext,
    ) -> Result<CallTargets, TargetError> {
        if let Some(keys) = two_path_keys(spec.name.as_str()) {
            return self.resolve_both_ends(spec, arguments, context, keys).await;
        }
        Ok(CallTargets::one(
            TargetRole::Target,
            self.resolve(spec, arguments, context).await?,
        ))
    }
}

/// The argument names of a tool that reads from one entry and writes to another.
///
/// Keyed on the tool rather than on which arguments are present, so a tool cannot acquire a
/// second, differently judged target by naming a key.
fn two_path_keys(tool: &str) -> Option<(&'static str, &'static str)> {
    match tool {
        "rename_file" => Some(("old_path", "new_path")),
        "copy_file" => Some(("source", "destination")),
        _ => None,
    }
}

impl WorkspaceTargets {
    /// Both ends of a move or a copy: the entry it reads from, which has to be there, and
    /// the entry it writes, which need not be yet. Either end can carry rules of its own,
    /// so both are named rather than only the first.
    async fn resolve_both_ends(
        &self,
        spec: &ToolSpec,
        arguments: &serde_json::Value,
        context: &ToolContext,
        (source_key, destination_key): (&'static str, &'static str),
    ) -> Result<CallTargets, TargetError> {
        let args = Arguments::read(arguments, &spec.name)?;
        let end = |key: &'static str, mode: ResolveMode| -> Result<PathPlan, TargetError> {
            Ok(PathPlan {
                input: args.required(key)?.to_string(),
                mode,
                reach: reach_for(spec.name.as_str()),
                parent: false,
                command: None,
            })
        };
        let source = end(source_key, ResolveMode::Existing)?;
        let destination = end(destination_key, ResolveMode::Create)?;
        // A source that is not there is still judged where it would be, as
        // `missing_path_target` does for a single path, so the tool can be the one to
        // say it is missing rather than the rules refusing a question nobody asked.
        let located = match self.locate(&source, spec, context).await {
            Err(TargetError::Resolve(_)) => {
                let missing = PathPlan {
                    input: source.input.clone(),
                    mode: ResolveMode::Create,
                    reach: source.reach,
                    parent: source.parent,
                    command: None,
                };
                self.locate(&missing, spec, context).await?
            }
            located => located?,
        };
        let source = judged(&located, &source);
        let destination = judged(&self.locate(&destination, spec, context).await?, &destination);
        Ok(CallTargets::of(
            RoleTarget::new(TargetRole::Source, source),
            vec![RoleTarget::new(TargetRole::Destination, destination)],
        ))
    }
}

impl std::fmt::Debug for WorkspaceTargets {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WorkspaceTargets").finish_non_exhaustive()
    }
}

static EMPTY: std::sync::LazyLock<serde_json::Map<String, serde_json::Value>> =
    std::sync::LazyLock::new(serde_json::Map::new);

#[cfg(test)]
mod tests;
