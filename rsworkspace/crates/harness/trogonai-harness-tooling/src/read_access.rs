//! Immutable search roots and noninteractive held-file authorization.

use async_trait::async_trait;
use std::{
    future::{Future, poll_fn},
    path::{Component, Path, PathBuf},
    sync::Arc,
    task::Poll,
};
use trogonai_harness_contracts::permission::{HeldReadResource, ResolvedReadDecision, ResolvedReadTarget};
use trogonai_harness_contracts::{PermissionGate, ToolContext, ToolSpec};
use trogonai_harness_host::{
    CancelToken, Child, Directory, FinalSymlinkPolicy, OpenedRegularFile, SearchFileAccess, SearchFileRead,
    SearchReadError,
};
use trogonai_harness_types::FileIdentity;
use trogonai_harness_workspace::{PathResolver, PathScope, ResolveMode, WorkspaceRoot};

/// The original root retained before an interactive permission wait.
#[derive(Clone)]
pub struct ReadExecutionAuthority {
    root: Arc<ReadRoot>,
    session: trogonai_harness_types::SessionId,
    call: trogonai_harness_types::ToolCallId,
    tool: trogonai_harness_types::ToolName,
    arguments: serde_json::Value,
}

impl std::fmt::Debug for ReadExecutionAuthority {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ReadExecutionAuthority")
            .field("path", &self.root.path)
            .finish_non_exhaustive()
    }
}

/// Which descendant approval requirements the admitted root operation settles.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReadRootAuthorization {
    /// The default read-only fallback still respects each target's ask policy.
    DefaultRead,
    /// Explicit live root policy or the immutable answer covers its descendants.
    Descendants,
}

/// A held root whose canonical path and identity were acquired together.
pub struct ReadRoot {
    path: PathBuf,
    identity: FileIdentity,
    resource: RootResource,
}

enum RootResource {
    Directory(Arc<dyn Directory>),
    File(Arc<dyn OpenedRegularFile>),
}

impl ReadExecutionAuthority {
    /// Captures the root before presenting a permission question.
    pub async fn capture(
        spec: &ToolSpec,
        requested: &str,
        arguments: &serde_json::Value,
        context: &ToolContext,
    ) -> Result<Self, SearchReadError> {
        Self::capture_for_call(spec, requested, arguments, context, &context.call_id).await
    }

    /// Captures the root for `call`, which may not be the call `context` names.
    ///
    /// A front end judges every call of a turn under one context, whose call id
    /// is a placeholder. The authority must be bound to the call being approved,
    /// or [`Self::root_for`] refuses it when that call runs and the approval is
    /// lost.
    pub async fn capture_for_call(
        spec: &ToolSpec,
        requested: &str,
        arguments: &serde_json::Value,
        context: &ToolContext,
        call: &trogonai_harness_types::ToolCallId,
    ) -> Result<Self, SearchReadError> {
        Ok(Self {
            root: Arc::new(ReadRoot::capture(requested, context).await?),
            session: context.session_id.clone(),
            call: call.clone(),
            tool: spec.name.clone(),
            arguments: arguments.clone(),
        })
    }

    /// The frozen canonical root, including remembered approvals.
    pub fn canonical_path(&self) -> &Path {
        &self.root.path
    }

    /// Refuses using one approval for another session, call, tool or argument set.
    pub fn root_for(
        &self,
        spec: &ToolSpec,
        arguments: &serde_json::Value,
        context: &ToolContext,
    ) -> Result<Arc<ReadRoot>, SearchReadError> {
        if self.session != context.session_id
            || self.call != context.call_id
            || self.tool != spec.name
            || self.arguments != *arguments
        {
            return Err(SearchReadError::Denied);
        }
        Ok(Arc::clone(&self.root))
    }
}

impl ReadRoot {
    /// Resolves and holds the original root without reading content.
    pub async fn capture(requested: &str, context: &ToolContext) -> Result<Self, SearchReadError> {
        while_active(&context.cancel, Self::capture_inner(requested, context)).await
    }

    async fn capture_inner(requested: &str, context: &ToolContext) -> Result<Self, SearchReadError> {
        if context.cancel.is_cancelled() {
            return Err(SearchReadError::Cancelled);
        }
        let workspace = WorkspaceRoot::new(context.primary_root().ok_or(SearchReadError::Unsupported)?)
            .map_err(|_| SearchReadError::Unsupported)?;
        let mut resolver = PathResolver::new(context.host.file_system());
        if let Some(home) = &context.home {
            resolver = resolver.with_home(home.clone());
        }
        let path = resolver
            .resolve(
                &workspace,
                requested,
                ResolveMode::Existing,
                PathScope::WorkspaceOrExternal,
            )
            .await
            .map_err(|error| match error {
                trogonai_harness_workspace::ResolveError::Fs(error) => SearchReadError::Host(error),
                other => SearchReadError::InvalidRoot(other.to_string()),
            })?
            .into_path();
        let tree = context.host.directories().ok_or(SearchReadError::Unsupported)?;
        let metadata = context.host.files().metadata(&path).await?;
        if metadata.is_dir {
            let directory = walk_directory(tree, &path).await?;
            let identity = directory.identity().await?;
            // A second nofollow walk must identify the same canonical object.
            let check = walk_directory(tree, &path).await?;
            if check.identity().await? != identity {
                return Err(SearchReadError::Denied);
            }
            Ok(Self {
                path,
                identity,
                resource: RootResource::Directory(Arc::from(directory)),
            })
        } else {
            let root = tree.root().await?;
            let file: Arc<dyn OpenedRegularFile> =
                Arc::from(root.open_read_only_regular(&path, FinalSymlinkPolicy::NoFollow).await?);
            let evidence = file.path_evidence().await.map_err(|_| SearchReadError::Denied)?;
            let identity = file.state().await?.identity;
            if evidence != path {
                return Err(SearchReadError::Denied);
            }
            Ok(Self {
                path,
                identity,
                resource: RootResource::File(file),
            })
        }
    }

    /// The path held by this root.
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// The identity of the object held, acquired with its path.
    pub fn identity(&self) -> FileIdentity {
        self.identity
    }
    /// The open resource this root's path and identity were read from.
    ///
    /// Lent to whoever reads the root on the caller's behalf, so the object
    /// they reach is the one policy judged rather than whatever the path
    /// names by then.
    pub fn held(&self) -> HeldReadResource {
        match &self.resource {
            RootResource::Directory(directory) => HeldReadResource::Directory(Arc::clone(directory)),
            RootResource::File(file) => HeldReadResource::File(Arc::clone(file)),
        }
    }

    /// Whether discovery should walk this root.
    pub fn is_directory(&self) -> bool {
        matches!(self.resource, RootResource::Directory(_))
    }

    /// Checks root identity and policy before any discovery or content read.
    pub async fn authorize(
        &self,
        gate: &dyn PermissionGate,
        spec: &ToolSpec,
        context: &ToolContext,
        approved: bool,
    ) -> Result<ReadRootAuthorization, SearchReadError> {
        while_active(&context.cancel, self.authorize_inner(gate, spec, context, approved)).await
    }

    async fn authorize_inner(
        &self,
        gate: &dyn PermissionGate,
        spec: &ToolSpec,
        context: &ToolContext,
        approved: bool,
    ) -> Result<ReadRootAuthorization, SearchReadError> {
        match &self.resource {
            RootResource::Directory(directory) => {
                let tree = context.host.directories().ok_or(SearchReadError::Unsupported)?;
                if directory.identity().await? != self.identity
                    || walk_directory(tree, &self.path).await?.identity().await? != self.identity
                {
                    return Err(SearchReadError::Denied);
                }
            }
            RootResource::File(file) => {
                if file.state().await?.identity != self.identity
                    || file.path_evidence().await.map_err(|_| SearchReadError::Denied)? != self.path
                {
                    return Err(SearchReadError::Denied);
                }
            }
        }
        match gate.resolved_read(
            spec,
            &ResolvedReadTarget {
                canonical_path: self.path.clone(),
                identity: self.identity,
            },
            context,
        ) {
            ResolvedReadDecision::Allow => Ok(ReadRootAuthorization::Descendants),
            ResolvedReadDecision::Unspecified => Ok(ReadRootAuthorization::DefaultRead),
            ResolvedReadDecision::NeedsApproval if approved => Ok(ReadRootAuthorization::Descendants),
            ResolvedReadDecision::Unsupported => Err(SearchReadError::Unsupported),
            _ => Err(SearchReadError::Denied),
        }
    }
}

async fn walk_directory(
    tree: &dyn trogonai_harness_host::DirectoryTree,
    path: &Path,
) -> Result<Box<dyn Directory>, SearchReadError> {
    let mut directory = tree.root().await?;
    for part in path.components() {
        match part {
            Component::RootDir => {}
            Component::Normal(name) => {
                let name = name.to_str().ok_or(SearchReadError::Denied)?;
                let expected = directory.child_identity(name).await?;
                let Child::Directory(child) = directory.open_child(name).await? else {
                    return Err(SearchReadError::Denied);
                };
                if child.identity().await? != expected || directory.child_identity(name).await? != expected {
                    return Err(SearchReadError::Denied);
                }
                directory = child;
            }
            _ => return Err(SearchReadError::Denied),
        }
    }
    Ok(directory)
}

/// A dispatched search's held root and live target policy.
pub struct AuthorizedSearchRead<'a> {
    /// The immutable resource anchoring descendant names.
    pub root: Arc<ReadRoot>,
    /// The gate rechecks actual descriptor evidence without prompting.
    pub gate: &'a dyn PermissionGate,
    /// The admitted tool.
    pub spec: &'a ToolSpec,
    /// This exact call's context.
    pub context: &'a ToolContext,
    /// The descendant requirements settled by actual held-root admission.
    pub authorization: ReadRootAuthorization,
}

#[async_trait]
impl SearchFileAccess for AuthorizedSearchRead<'_> {
    async fn open_file(&self, path: &Path, cancel: &CancelToken) -> Result<SearchFileRead, SearchReadError> {
        while_active(cancel, async {
            if cancel.is_cancelled() {
                return Err(SearchReadError::Cancelled);
            }
            let file = match &self.root.resource {
                RootResource::File(file) if path == self.root.path => Arc::clone(file),
                RootResource::Directory(directory) => {
                    let relative = path
                        .strip_prefix(&self.root.path)
                        .map_err(|_| SearchReadError::Denied)?;
                    if relative.components().any(|part| !matches!(part, Component::Normal(_))) {
                        return Err(SearchReadError::Denied);
                    }
                    Arc::from(
                        directory
                            .open_read_only_regular(relative, FinalSymlinkPolicy::Follow)
                            .await?,
                    )
                }
                _ => return Err(SearchReadError::Denied),
            };
            let target = ResolvedReadTarget {
                canonical_path: file.path_evidence().await.map_err(|_| SearchReadError::Denied)?,
                identity: file.state().await?.identity,
            };
            let within = match &self.root.resource {
                RootResource::Directory(_) => target.canonical_path.starts_with(&self.root.path),
                RootResource::File(_) => {
                    target.canonical_path == self.root.path && target.identity == self.root.identity
                }
            };
            let in_workspace = self
                .context
                .primary_root()
                .is_some_and(|root| target.canonical_path.starts_with(root));
            if !within && !in_workspace {
                return Ok(SearchFileRead::OutsideSearchRoots);
            }
            match self.gate.resolved_read(self.spec, &target, self.context) {
                ResolvedReadDecision::Allow => {}
                ResolvedReadDecision::Unspecified if within => {}
                ResolvedReadDecision::NeedsApproval
                    if within && self.authorization == ReadRootAuthorization::Descendants => {}
                ResolvedReadDecision::Unsupported => return Err(SearchReadError::Unsupported),
                _ => return Err(SearchReadError::Denied),
            }
            if cancel.is_cancelled() {
                return Err(SearchReadError::Cancelled);
            }
            Ok(SearchFileRead::Opened(file))
        })
        .await
    }
}

async fn while_active<T>(
    cancel: &CancelToken,
    work: impl std::future::Future<Output = Result<T, SearchReadError>>,
) -> Result<T, SearchReadError> {
    let mut work = std::pin::pin!(work);
    let mut cancelled = std::pin::pin!(cancel.cancelled());
    poll_fn(|task| {
        if cancelled.as_mut().poll(task).is_ready() {
            return Poll::Ready(Err(SearchReadError::Cancelled));
        }
        let result = work.as_mut().poll(task);
        if cancel.is_cancelled() {
            return Poll::Ready(Err(SearchReadError::Cancelled));
        }
        result
    })
    .await
}
