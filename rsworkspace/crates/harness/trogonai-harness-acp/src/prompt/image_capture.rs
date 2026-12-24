//! Where prompt images are snapshotted and kept for the turn.

use trogonai_harness_host::LeafName;
use trogonai_harness_images::calculate_next_image_id;
use trogonai_harness_images::store::{SnapshotDirectory, SnapshotFailureError};
use trogonai_harness_session::recover_copy::image_snapshot_storage_dir as image_snapshot_display_path;

use crate::prompt::handle_prompt::snapshot_failure_as_input;
use crate::prompt::input::{ParsedPromptInput, parse_prompt_input_with_first_image_id};
use crate::prompt::prompt_failure::PromptInputFailure;
use crate::prompt_seam::PromptHandles;
use crate::wire::ProtocolVersion;

/// Reads a `session/prompt` from a client speaking `version`, decoding its
/// images and numbering them after the ones the conversation already holds.
///
/// The server reads every prompt once, before it admits the operation, so a
/// prompt refused here leaves nothing behind that a retry or a resume could run.
///
/// # Errors
///
/// What [`parse_prompt_input_with_first_image_id`] refuses.
pub(crate) async fn read_prompt_input<Transport>(
    handles: &PromptHandles<Transport>,
    version: ProtocolVersion,
    params: Option<&serde_json::Value>,
) -> Result<ParsedPromptInput, PromptInputFailure> {
    let first_image_id = handles
        .session
        .runtime
        .borrow()
        .snapshot_image_catalog(&[])
        .ok()
        .and_then(|catalog| calculate_next_image_id(catalog.attachments()).ok())
        .map_or(1, |bounds| bounds.next_id);
    parse_prompt_input_with_first_image_id(version, handles.host.files.as_ref(), params, first_image_id).await
}

/// Snapshots the images `input` decoded, once, before its input is journaled:
/// a prompt refused here was never journaled, so a retry under the same
/// request id runs and a resume has nothing to run.
///
/// # Errors
///
/// [`PromptInputFailure::UnsupportedPromptImage`] when the session cannot open
/// its `images` directory, and what a failure to open it or to write a
/// snapshot amounts to otherwise. Nothing captured is left behind.
pub(crate) async fn capture_prompt_images<Transport>(
    handles: &PromptHandles<Transport>,
    input: &mut ParsedPromptInput,
) -> Result<(), PromptInputFailure> {
    if input.pending_images.is_empty() {
        return Ok(());
    }
    match prompt_image_snapshot_directory(handles).await {
        // A failed capture lets go of what it took before failing.
        Ok(dir) => input.capture_images(dir).await.map_err(snapshot_failure_as_input),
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
