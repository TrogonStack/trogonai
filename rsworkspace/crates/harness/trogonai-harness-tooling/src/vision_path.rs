//! Naming the files a vision call is really about.
//!
//! A vision call is judged by its images rather than by its name, so the rules
//! are read against every path it presents and a person is asked about the same
//! list. What the answer authorizes is that list too, pinned by what the host
//! reported at each path, so a file swapped between the answer and the read is
//! caught rather than followed.
//!
//! Binding is the last step and it only ever narrows: a call already carrying an
//! authority of its own keeps it, because a change to a file and a command are
//! authorized for something the image list does not describe.

use std::path::Path;

use trogonai_harness_host::FileSystem;
use trogonai_harness_permissions::target::{CallTarget, CallTargets, RoleTarget, TargetRole};
use trogonai_harness_types::{FileKind, ToolCall};

use crate::command_admission::{
    PermissionOutcome, ToolExecutionAuthority, VisionPathExecutionAuthority, VisionPathExecutionTarget,
};
use crate::vision_request::parse_vision_request;

mod constants;
use constants::{VISION_LABEL_PREFIX, VISION_TOOL_NAME, WRITE_CANNOT_FAIL};

/// What the rules are read against for a vision call.
///
/// Answers `None` for an authority that names no file, which is not something
/// the admission that builds one produces: a call presenting no image is not a
/// vision call and never reaches here.
#[must_use]
pub fn vision_path_permission_targets(authority: &VisionPathExecutionAuthority) -> Option<CallTargets> {
    let mut targets = authority
        .targets
        .iter()
        .map(|target| RoleTarget::new(TargetRole::Image, CallTarget::new(target.canonical_path.clone())));
    let primary = targets.next()?;
    Some(CallTargets::of(primary, targets.collect()))
}

/// The label a vision call is asked about under.
#[must_use]
pub fn vision_path_permission_label(authority: &VisionPathExecutionAuthority) -> String {
    let paths: Vec<&str> = authority
        .targets
        .iter()
        .map(|target| target.canonical_path.as_str())
        .collect();
    format!("{VISION_LABEL_PREFIX}{}", paths.join(", "))
}

/// The same outcome, authorized for these files rather than for the call.
///
/// A refused call has nothing to bind, and an admitted one that already knows
/// what it may do keeps it: only the ordinary authority, which says the call is
/// simply itself, is narrowed to the image list.
#[must_use]
pub fn bound_to_vision_paths<'mutation>(
    outcome: PermissionOutcome<'mutation>,
    authority: Option<VisionPathExecutionAuthority>,
) -> PermissionOutcome<'mutation> {
    let Some(authority) = authority else {
        return outcome;
    };
    let PermissionOutcome::Admitted {
        authority: ToolExecutionAuthority::Ordinary,
        human_approval,
        feedback,
        auto_review,
    } = outcome
    else {
        return outcome;
    };
    PermissionOutcome::Admitted {
        authority: ToolExecutionAuthority::VisionPaths(authority),
        human_approval,
        feedback,
        auto_review,
    }
}

/// A vision call named something that cannot be read as an image file.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("Vision paths must reference regular files.")]
pub struct VisionPathsUnusableError;
/// Former name of [`VisionPathsUnusableError`].
pub type VisionPathsUnusable = VisionPathsUnusableError;

/// The files a vision call is really asking about, pinned as they are right now.
///
/// `None` means this is not a call judged by paths at all, which is the only
/// shape that earns an authority of its own: a call naming catalog ids is asking
/// about images this turn already read, and there is nothing on disk to pin.
///
/// [`CallTargets`] is never empty by construction, so there is no such case to answer here.
///
/// Each path is identified without following a final link, and anything that is
/// not a regular file is refused rather than described: the identity exists to
/// catch a file swapped between the answer and the read, and a link followed
/// here would record the target's identity and hide exactly that swap.
///
/// # Errors
///
/// Returns [`VisionPathsUnusableError`] when a target is not an image, when a path is
/// relative, or when no regular file is there.
pub async fn vision_path_execution_authority(
    files: &dyn FileSystem,
    call: &ToolCall,
    targets: &CallTargets,
) -> Result<Option<VisionPathExecutionAuthority>, VisionPathsUnusableError> {
    if call.name.as_str() != VISION_TOOL_NAME || targets.primary().role != TargetRole::Image {
        return Ok(None);
    }
    let mut authorized = Vec::new();
    for target in targets.iter() {
        if target.role != TargetRole::Image {
            return Err(VisionPathsUnusableError);
        }
        let path = Path::new(target.target.as_str());
        if !path.is_absolute() {
            return Err(VisionPathsUnusableError);
        }
        let identity = files.entry_identity(path).await.map_err(|_| VisionPathsUnusableError)?;
        if identity.kind != FileKind::File {
            return Err(VisionPathsUnusableError);
        }
        authorized.push(VisionPathExecutionTarget {
            canonical_path: target.target.as_str().to_owned(),
            identity,
        });
    }
    Ok(Some(VisionPathExecutionAuthority { targets: authorized }))
}

/// The same call, written against the files its authority names.
///
/// A live authority is re-read against the paths permission was decided about
/// rather than against the ones the model wrote, because the two differ exactly
/// where a link or a relative segment was resolved, and re-reading the model's
/// spelling would ask the policy about a path nobody approved.
///
/// Everything the call carries beyond its arguments travels with it, so a
/// re-read still knows who ran it and what it was announced as.
///
/// # Errors
///
/// Returns [`VisionPathsUnusableError`] when the arguments are not a vision request
/// that names paths, or when they name a different number of files than the
/// authority does.
#[expect(clippy::expect_used, reason = "a string and a list of strings are always JSON")]
pub fn canonical_vision_path_call(
    call: &ToolCall,
    authority: &VisionPathExecutionAuthority,
) -> Result<ToolCall, VisionPathsUnusableError> {
    let request = parse_vision_request(&call.arguments_json).map_err(|_| VisionPathsUnusableError)?;
    let paths = request.paths().ok_or(VisionPathsUnusableError)?;
    if paths.len() != authority.targets.len() {
        return Err(VisionPathsUnusableError);
    }
    let canonical: Vec<&str> = authority
        .targets
        .iter()
        .map(|target| target.canonical_path.as_str())
        .collect();
    let mut arguments = String::from("{\"paths\":");
    arguments.push_str(&serde_json::to_string(&canonical).expect(WRITE_CANNOT_FAIL));
    arguments.push_str(",\"focus\":");
    arguments.push_str(&serde_json::to_string(&request.focus).expect(WRITE_CANNOT_FAIL));
    arguments.push('}');
    Ok(ToolCall {
        arguments_json: arguments,
        ..call.clone()
    })
}
