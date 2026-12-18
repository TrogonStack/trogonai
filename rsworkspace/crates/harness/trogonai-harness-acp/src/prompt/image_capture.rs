//! Where prompt images are snapshotted and kept for the turn.

use trogonai_harness_host::LeafName;
use trogonai_harness_images::store::{SnapshotDirectory, SnapshotFailureError};
use trogonai_harness_session::recover_copy::image_snapshot_storage_dir as image_snapshot_display_path;

use crate::prompt::handle_prompt::snapshot_failure_as_input;
use crate::prompt::prompt_failure::PromptInputFailure;
use crate::prompt_seam::PromptHandles;

/// Refuses a prompt with an image block when this session has nowhere to
/// snapshot it, before the turn is admitted or its input journaled.
///
/// # Errors
///
/// [`PromptInputFailure::UnsupportedPromptImage`] when the session cannot open
/// its `images` directory, and what the failure to open it amounts to otherwise.
pub(crate) async fn check_prompt_images<Transport>(
    handles: &PromptHandles<Transport>,
    params: Option<&serde_json::Value>,
) -> Result<(), PromptInputFailure> {
    let has_image = params
        .and_then(|params| params.get("prompt"))
        .and_then(serde_json::Value::as_array)
        .is_some_and(|blocks| {
            blocks
                .iter()
                .any(|block| block.get("type").and_then(serde_json::Value::as_str) == Some("image"))
        });
    if !has_image {
        return Ok(());
    }
    match prompt_image_snapshot_directory(handles).await {
        Ok(_) => Ok(()),
        Err(SnapshotFailureError::NotFound) => Err(PromptInputFailure::UnsupportedPromptImage),
        Err(failure) => Err(snapshot_failure_as_input(failure)),
    }
}

/// Resolves where this turn's prompt images are snapshotted.
///
/// A session with a durable store snapshots under that store's own `images`
/// directory. A session with no store yet, such as an embedded or wasm host,
/// snapshots into memory for the turn instead of refusing the image.
///
/// # Errors
///
/// Returns whatever stopped a durable session from opening its own `images`
/// directory.
pub async fn prompt_image_snapshot_directory<Transport>(
    handles: &PromptHandles<Transport>,
) -> Result<SnapshotDirectory, SnapshotFailureError> {
    let session_id = handles.session.session_id.clone();
    let Some(store) = handles.session.store.as_ref() else {
        let directory = handles.session.component_image_snapshots.clone();
        if let Some(wasm) = handles.session.wasm.borrow().as_ref() {
            for attachment in wasm.state.image_attachments() {
                if let Some(bytes) = attachment
                    .snapshot_sha256
                    .as_ref()
                    .and_then(|digest| wasm.state.component_images.get(digest))
                    .and_then(Option::as_ref)
                {
                    let leaf = trogonai_harness_session::SnapshotLeaf::of(attachment)
                        .map_err(|_| SnapshotFailureError::PathUnsafe)?;
                    directory.put_file(leaf.as_str(), bytes.clone(), trogonai_harness_host::Mode::PRIVATE_FILE);
                }
            }
        }
        return Ok(SnapshotDirectory::new(directory, "images"));
    };
    let root = store.root();
    let sessions = root.require_writable().map_err(|_| SnapshotFailureError::NotFound)?;
    let session_leaf = LeafName::new(session_id.as_str()).map_err(|_error| SnapshotFailureError::PathUnsafe)?;
    let session_dir = sessions
        .child(&session_leaf)
        .await
        .map_err(|_| SnapshotFailureError::NotFound)?;
    let display_path = image_snapshot_display_path(root.display_root(), &session_id);
    let images_leaf_name = display_path
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or(SnapshotFailureError::PathUnsafe)?;
    let images_leaf = LeafName::new(images_leaf_name).map_err(|_error| SnapshotFailureError::PathUnsafe)?;
    let images = session_dir
        .child(&images_leaf)
        .await
        .map_err(|_| SnapshotFailureError::NotFound)?;
    Ok(SnapshotDirectory::new(images.handle().clone(), display_path))
}

#[cfg(test)]
mod tests;
