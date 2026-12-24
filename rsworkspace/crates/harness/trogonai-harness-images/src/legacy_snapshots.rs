//! Giving images bytes the runtime owns, in sessions written before it kept any.

use trogonai_harness_types::history::HistoryTurn;

use crate::legacy_ids::repair_legacy_zero_image_ids;
use crate::snapshot::SnapshotCapturer;

/// Records bytes for every image in the conversation that has none.
///
/// An image whose capture fails is dropped from its turn: the runtime would otherwise
/// carry an attachment it can never show.
///
/// Answers whether anything changed.
pub async fn repair_legacy_image_snapshots(history: &mut [HistoryTurn], capturer: &dyn SnapshotCapturer) -> bool {
    let mut changed = false;
    for turn in history.iter_mut() {
        let Some(user) = turn.user_mut() else {
            continue;
        };
        if user.images.iter().all(is_captured) {
            continue;
        }

        let mut retained = Vec::with_capacity(user.images.len());
        for image in &user.images {
            if is_captured(image) {
                retained.push(image.clone());
                continue;
            }
            if let Ok(captured) = capturer.capture(image).await {
                retained.push(captured);
            }
        }
        user.images = retained;
        changed = true;
    }
    changed
}

/// Brings a conversation written by an older runtime up to what the runtime expects of it.
///
/// The ids come first, because the snapshot an image gets is named after the id
/// it ends up with.
///
/// Answers whether anything changed.
pub async fn repair_legacy_images(history: &mut [HistoryTurn], capturer: &dyn SnapshotCapturer) -> bool {
    let ids_changed = repair_legacy_zero_image_ids(history);
    let snapshots_changed = repair_legacy_image_snapshots(history, capturer).await;
    ids_changed || snapshots_changed
}

/// Whether an image already says where its bytes are and what they hash to.
fn is_captured(attachment: &trogonai_harness_types::ImageAttachment) -> bool {
    attachment.snapshot_path.is_some() && attachment.snapshot_sha256.is_some()
}

#[cfg(test)]
mod tests;
