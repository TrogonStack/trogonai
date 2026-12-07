#![cfg_attr(test, allow(clippy::expect_used, clippy::panic, clippy::unwrap_used))]

//! Image attachments a turn carries, and the placeholders that stand for them
//! in text.
//!
//! A turn's images live in a catalog ordered by id. Text never carries a path:
//! it carries `[Image #N]`, and the catalog says what `N` is. Everything here
//! is about keeping those two halves agreeing with each other.

#![forbid(unsafe_code)]

pub mod admission;
pub mod badge;
pub mod budget;
pub mod catalog;
pub mod clipboard;
pub mod commands;
pub mod expand;
pub mod history_catalog;
pub mod image_data;
pub mod legacy_ids;
pub mod legacy_snapshots;
pub mod media_resize;
pub mod pasted_paths;
pub mod path_token;
pub mod placeholder;
pub mod provider_limits;
pub mod snapshot;
pub mod source;
pub mod store;
pub mod vision_attempt;
pub mod vision_pending;
pub mod vision_policy;

pub use admission::{
    CaptureAdmission, ImageAdmission, ImageSource, capture_image_attachment_for_admission,
    capture_image_attachments_for_admission, capture_rejection_notice,
};
pub use badge::{
    IMAGE_TOO_LARGE_NOTICE, MAX_IMAGE_BYTES, find_by_id, image_badge_visible_width,
    project_offset_through_placeholder_rewrite, write_image_badge, write_image_badge_clipped,
};
pub use budget::{CaptureAbandonedError, CaptureBudget, CaptureDeadline};
pub use catalog::{
    ImageIdBounds, ImageIdBoundsError, ImageIdCounter, ImageIdError, ResolveImagesError, calculate_next_image_id,
    find_image_index_by_id, find_image_index_by_id_sorted, image_attachments_sorted_by_id, resolve_authorized_images,
    validate_image_ids,
};
pub use clipboard::{ClipboardImage, ClipboardImageError, load_clipboard_image};
pub use commands::{
    ImageComposer, ImageNotInsertedError, InsertImageResult, attach_clipboard, attach_path, insert_image_at_cursor,
    manage_pending, write_input_full_notice,
};
pub use expand::{ExpandWithBadgesResult, expand_placeholders_with_badges, expand_placeholders_with_linked_badges};
pub use history_catalog::{ImageCatalog, ImageCatalogError, history_contains_image_id};
pub use image_data::{
    ImageDataError, MAX_ENCODED_IMAGE_BYTES, MAX_RESULT_FRAME_BYTES, MAX_TOOL_IMAGES, detect_media_type_from_bytes,
    supported_media_type, validate_image,
};
pub use legacy_ids::repair_legacy_zero_image_ids;
pub use legacy_snapshots::{repair_legacy_image_snapshots, repair_legacy_images};
pub use media_resize::{DerivedImageView, MediaAdmission, admit_for_provider};
pub use pasted_paths::{PastePromotionError, PromotedPaste, promote_pasted_image_paths};
pub use path_token::{
    ImagePathToken, has_image_path_token, is_whitespace, looks_like_image_path_token, next_shell_token_end,
    normalize_path_input, split_image_path_token,
};
pub use placeholder::{
    IMAGE_PLACEHOLDER_PREFIX, ImagePlaceholderMatch, ImagePlaceholderSpan, enclosing_image_placeholder,
    image_placeholder, image_placeholder_span_ending_at, image_placeholder_span_starting_at, match_image_placeholder,
    write_image_placeholder,
};
pub use provider_limits::{ImageProviderFamily, ProviderImageLimits, family_for_model, family_for_provider};
pub use snapshot::{
    NoSnapshots, SnapshotCapturer, SnapshotCopier, SnapshotDiscarder, SnapshotLoader, SnapshotRejectedError,
    SnapshotUnavailableError, SnapshotUnreadableError, VerifiedSnapshot, discard_unreferenced_snapshots,
};
pub use source::{ExtractedInlineImages, ImageReader, ImageUnreadableError, VisionRegularFile};
pub use store::{SnapshotDirectory, SnapshotFailureError, cleanup_snapshot_dir, create_temp_snapshot_dir};
pub use vision_attempt::{
    append_authorized_vision_attempt_ids, is_post_vision_assistant_prefill_rejection, vision_call_uses_paths,
};
pub use vision_pending::{
    MAX_PROVIDER_IMAGES_PER_BATCH, PendingImageTransition, PendingTransitionDisposition, VisionAttempt,
    VisionBatchIterator, VisionGate, VisionRoute, transition_pending_images,
};
pub use vision_policy::{ImageInputSupport, ImageRoute, VisionPolicy, VisionToolMode, vision_policy};
