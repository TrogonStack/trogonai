//! Host-retained file changes, carried through the shared admission.
//!
//! The host stages a change, the shared ladder judges it against the host's
//! preview, and it is committed once, on the approval it was given. The core
//! component and the terminal both carry changes this way, so this one file
//! is compiled into each of them (both include it by `#[path]`).
//! Each guest generates its own bindings from `wit/`, which is why the code is
//! shared as source rather than as a crate: `crate::bindings` and
//! `crate::rich_content` resolve to the including guest's own.
use crate::bindings::trogonstack::trogonai::{host_mutations as wit, host_tools};
use async_trait::async_trait;
use std::cell::Cell;
use std::path::PathBuf;
use std::rc::Rc;
use trogonai_harness_contracts::mutation::{
    FileTargetDisposition, PermissionTargetKind, ResolutionFailure, ResolvedFileMutationTargets,
    ResolvedPermissionTarget, TraversalAnchor, TraversalDirectory, TraversalScope, TraversalState,
};
use trogonai_harness_contracts::{
    MutationApprover, RetainedFileMutation, RetainedMutation, Risk, ToolError, ToolOutcome,
};
use trogonai_harness_host::CancelToken;
use trogonai_harness_text::{FileChangePreview, PreviewPath, PreviewRow, PreviewSummary};
use trogonai_harness_types::{ContentHash, FileIdentity, FileKind, PathSpan, ToolCall, ToolCallId};

struct Retained {
    call: ToolCall,
    session: trogonai_harness_types::SessionId,
    invocation: trogonai_harness_contracts::AdmittedToolInvocation,
    resource: wit::StagedMutation,
    proof: ResolvedFileMutationTargets,
    preview: FileChangePreview<String>,
    before: Option<ContentHash>,
    after: ContentHash,
    consumed: Cell<bool>,
}
impl std::fmt::Debug for Retained {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RetainedMutation")
            .field("call", &self.call.id)
            .finish_non_exhaustive()
    }
}
impl Drop for Retained {
    fn drop(&mut self) {
        self.resource.cancel();
    }
}
/// Stages `request`'s change with the host, or `None` when the host does not
/// stage changes for this tool.
pub(crate) async fn stage(
    id: ToolCallId,
    request: host_tools::ToolCall,
    session: trogonai_harness_types::SessionId,
    invocation: trogonai_harness_contracts::AdmittedToolInvocation,
) -> Result<Option<RetainedMutation>, ToolError> {
    if !wit::required(&request.name) {
        return Ok(None);
    }
    let call = ToolCall::local(
        id,
        trogonai_harness_types::ToolName::new(&request.name).map_err(|e| ToolError::Failed(e.to_string()))?,
        request.input_json.clone(),
    );
    let resource = wit::stage(request).await.map_err(|e| host_tool_error(&call.name, e))?;
    let mut projected = resource.preview().map_err(|e| host_tool_error(&call.name, e))?;
    let proof = proof_from_wit(&projected.proof).map_err(|e| ToolError::Failed(e.to_string()))?;
    let hash = |bytes: Vec<u8>| -> Result<ContentHash, ToolError> {
        let bytes: [u8; 32] = bytes
            .try_into()
            .map_err(|_| ToolError::Failed("invalid mutation digest".into()))?;
        Ok(ContentHash::from_bytes(bytes))
    };
    let before = projected.before_sha256.take().map(hash).transpose()?;
    let after = hash(std::mem::take(&mut projected.after_sha256))?;
    // Every staged change keeps its preview, so its rows are moved rather than copied.
    let preview = preview_from_wit(projected).map_err(ToolError::Failed)?;
    Ok(Some(RetainedMutation(Rc::new(Retained {
        call,
        session,
        invocation,
        resource,
        proof,
        preview,
        before,
        after,
        consumed: Cell::new(false),
    }))))
}
#[async_trait(?Send)]
impl RetainedFileMutation for Retained {
    fn session_id(&self) -> &trogonai_harness_types::SessionId {
        &self.session
    }
    fn invocation(&self) -> trogonai_harness_contracts::AdmittedToolInvocation {
        self.invocation
    }
    fn call(&self) -> &ToolCall {
        &self.call
    }
    fn proof(&self) -> &ResolvedFileMutationTargets {
        &self.proof
    }
    fn preview(&self) -> &FileChangePreview<String> {
        &self.preview
    }
    fn before_hash(&self) -> Option<ContentHash> {
        self.before
    }
    fn after_hash(&self) -> ContentHash {
        self.after
    }
    async fn commit(&self, approver: &MutationApprover, cancel: &CancelToken) -> Result<ToolOutcome, ToolError> {
        if cancel.is_cancelled() {
            self.resource.cancel();
            return Err(ToolError::Cancelled);
        }
        if self.consumed.replace(true) {
            return Err(ToolError::Denied("retained mutation was already consumed".into()));
        }
        self.resource
            .approve(&approval_to_wit(approver))
            .map_err(|e| host_tool_error(&self.call.name, e))?;
        let commit = self.resource.commit();
        let cancelled = cancel.cancelled();
        futures_util::pin_mut!(commit, cancelled);
        let publication = match futures_util::future::select(commit, cancelled).await {
            futures_util::future::Either::Left((result, _)) => result,
            futures_util::future::Either::Right(((), _)) => {
                self.resource.cancel();
                return Err(ToolError::Cancelled);
            }
        };
        let cleanup = self.resource.cleanup();
        let note = if cleanup.is_empty() {
            String::new()
        } else {
            let paths = cleanup
                .iter()
                .map(|r| {
                    trogonai_harness_text::TerminalSafe::encode(
                        r.path.as_bytes(),
                        trogonai_harness_text::MAX_ENCODED_PATH_BYTES,
                    )
                    .into_string()
                })
                .collect::<Vec<_>>()
                .join(", ");
            format!("; approved parent cleanup residue: {paths}")
        };
        match publication {
            wit::Publication::Applied(result) => {
                trogonai_harness_tooling::host_tool_runtime::bind_result_to_call(&self.call.id, &result.call_id)
                    .map_err(|e| ToolError::Failed(e.to_string()))?;
                let (mut content, images, fragments) =
                    crate::rich_content(result.content).map_err(|e| ToolError::Failed(e.into()))?;
                content.push_str(&note);
                let mut outcome = ToolOutcome::text(content)
                    .with_images(images)
                    .with_output_fragments(fragments);
                outcome.touched_paths = result.touched_paths.into_iter().map(PathBuf::from).collect();
                Ok(if result.is_error { outcome.as_error() } else { outcome })
            }
            wit::Publication::NotApplied(host_tools::ToolError::Denied) => {
                Err(ToolError::Denied(format!("the host refused the file mutation{note}")))
            }
            wit::Publication::NotApplied(error) => {
                Err(ToolError::Failed(format!("file mutation not applied: {error:?}{note}")))
            }
            wit::Publication::Indeterminate(error) => Err(ToolError::Failed(format!(
                "file mutation outcome is indeterminate: {error:?}{note}; inspect target before a new call"
            ))),
        }
    }
}

fn identity_from_wit(identity: &wit::Identity) -> FileIdentity {
    FileIdentity {
        birth: trogonai_harness_types::FileBirth::Unreported,
        device: identity.device,
        inode: identity.inode,
        kind: match identity.kind {
            wit::EntryKind::File => FileKind::File,
            wit::EntryKind::Directory => FileKind::Directory,
            wit::EntryKind::SymLink => FileKind::SymLink,
            wit::EntryKind::Other => FileKind::Other,
        },
    }
}
fn proof_from_wit(proof: &wit::TargetProof) -> Result<ResolvedFileMutationTargets, ResolutionFailure> {
    ResolvedFileMutationTargets::new(
        proof.canonical_path.clone(),
        TraversalAnchor {
            scope: TraversalScope::Workspace,
            path_end: proof.anchor.path_end as usize,
            identity: identity_from_wit(&proof.anchor.identity),
            relative_components: proof
                .anchor
                .components
                .iter()
                .map(|span| PathSpan {
                    start: span.start as usize,
                    end: span.end as usize,
                })
                .collect(),
        },
        proof
            .directories
            .iter()
            .map(|directory| TraversalDirectory {
                component_index: directory.component_index as usize,
                path_end: directory.path_end as usize,
                state: match &directory.state {
                    wit::DirectoryState::Existing(identity) => TraversalState::Existing(identity_from_wit(identity)),
                    wit::DirectoryState::Create(index) => TraversalState::Create {
                        permission_target_index: *index as usize,
                    },
                },
            })
            .collect(),
        proof
            .targets
            .iter()
            .map(|target| ResolvedPermissionTarget {
                kind: match target.kind {
                    wit::TargetKind::Target => PermissionTargetKind::Target,
                    wit::TargetKind::Parent => PermissionTargetKind::Parent,
                },
                disposition: match target.disposition {
                    wit::Disposition::TargetEntry => FileTargetDisposition::TargetEntry,
                    wit::Disposition::ExistingParent => FileTargetDisposition::ExistingParent,
                    wit::Disposition::CreateParent => FileTargetDisposition::CreateParent,
                },
                path_end: target.path_end as usize,
                expected_identity: target.expected.as_ref().map(identity_from_wit),
            })
            .collect(),
    )
    .map_err(ResolutionFailure::from)
}
fn preview_from_wit(preview: wit::Preview) -> Result<FileChangePreview<String>, String> {
    let path = PreviewPath::new(
        preview.display_path,
        preview.basename_start as usize,
        preview.path_truncated,
    )
    .map_err(|error| error.to_string())?;
    let rows = preview
        .rows
        .into_iter()
        .map(|row| {
            let text = row.text;
            match row.kind {
                wit::RowKind::Context => PreviewRow::Context {
                    old_line: row.old_line,
                    new_line: row.new_line,
                    text,
                },
                wit::RowKind::Addition => PreviewRow::Addition {
                    new_line: row.new_line,
                    text,
                },
                wit::RowKind::Deletion => PreviewRow::Deletion {
                    old_line: row.old_line,
                    text,
                },
                wit::RowKind::Elision => PreviewRow::Elision { text },
                wit::RowKind::Notice => PreviewRow::Notice { text },
            }
        })
        .collect();
    FileChangePreview::new(
        path,
        rows,
        PreviewSummary {
            additions: preview.additions as usize,
            deletions: preview.deletions as usize,
            truncated: preview.truncated,
        },
    )
    .map_err(|error| error.to_string())
}

/// Who approved a change, as the host that commits it is told.
fn approval_to_wit(approver: &MutationApprover) -> wit::Approval {
    match approver {
        MutationApprover::PersonOnce => wit::Approval::PersonOnce,
        MutationApprover::PersonAlways => wit::Approval::PersonAlways,
        MutationApprover::Rule => wit::Approval::Rule,
        MutationApprover::Reviewer { risk, rationale } => wit::Approval::Reviewer(wit::Review {
            risk: match risk {
                Risk::Low => wit::ReviewRisk::Low,
                Risk::Medium => wit::ReviewRisk::Medium,
                Risk::High => wit::ReviewRisk::High,
                Risk::Critical => wit::ReviewRisk::Critical,
            },
            rationale: rationale.as_str().to_owned(),
        }),
    }
}

/// Keeps the host's refusal category instead of flattening it to a failure,
/// so the agent can tell a denied call from a tool that ran and broke.
pub(crate) fn host_tool_error(name: &trogonai_harness_types::ToolName, error: host_tools::ToolError) -> ToolError {
    let name = name.as_str();
    match error {
        host_tools::ToolError::Unavailable => ToolError::Unsupported(format!("host tool `{name}` is unavailable")),
        host_tools::ToolError::InvalidRequest => {
            ToolError::InvalidArguments(format!("the host rejected the `{name}` request"))
        }
        host_tools::ToolError::Denied => ToolError::Denied(format!("the host denied `{name}`")),
        host_tools::ToolError::Cancelled => ToolError::Cancelled,
        host_tools::ToolError::Deadline => ToolError::Failed(format!("host tool `{name}` exceeded its deadline")),
        host_tools::ToolError::Failed => ToolError::Failed(format!("host tool `{name}` failed")),
    }
}
