//! Delivering a bracketed paste to the field that owned its opening marker.

use std::fmt::Display;

use trogonai_harness_host::{Tracer, trace_log};
use trogonai_harness_images::{
    CaptureAdmission, IMAGE_TOO_LARGE_NOTICE, ImageAdmission, ImageIdCounter, ImageReader, ImageSource,
    ImageUnreadableError, capture_image_attachment_for_admission, has_image_path_token, image_placeholder,
    is_whitespace, next_shell_token_end, split_image_path_token,
};
use trogonai_harness_input::{
    Destination, FinalizeFailure, Owner, PasteId, PastedBlock, PickerPolicy, ResetReason, Settlement, WriteOutcome,
    discard_pending_scalar, should_use_placeholder,
};
use trogonai_harness_skills::menu::mention_menu_open;
use trogonai_harness_skills::{MenuOrigin, SkillRuntime, SourceFilter};
use trogonai_harness_text::{InsertOutcome, is_model_safe};
use trogonai_harness_types::{ImageId, ImageToken, NoticeTone, SemanticNotice, Span, chat::ImageAttachment};
use trogonai_harness_workspace::WorkspaceRoot;

use crate::input_limit_feedback::{InputLimitFeedbackSink, InputLimitSurface, report as report_input_limit};
use crate::runtime::Runtime;

/// Which field owns a newly opened bracketed paste.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PasteFocus {
    /// The composer at the bottom of the screen.
    Composer,
    /// A question's freeform answer.
    QuestionFreeform,
    /// A modal that accepts choices but no text.
    DecisionPrompt,
    /// The note attached to an approval answer.
    ApprovalAmendment,
}

impl PasteFocus {
    /// Resolves the active prompt using its precedence order.
    #[must_use]
    pub const fn resolve(
        question_active: bool,
        question_freeform_selected: bool,
        approval_active: bool,
        approval_amending: bool,
    ) -> Self {
        if question_active {
            if question_freeform_selected {
                Self::QuestionFreeform
            } else {
                Self::DecisionPrompt
            }
        } else if approval_amending {
            Self::ApprovalAmendment
        } else if approval_active {
            Self::DecisionPrompt
        } else {
            Self::Composer
        }
    }

    const fn destination(self) -> Destination {
        match self {
            Self::Composer => Destination::Field(Owner::Composer),
            Self::QuestionFreeform => Destination::Field(Owner::QuestionFreeform),
            Self::DecisionPrompt => Destination::Nowhere,
            Self::ApprovalAmendment => Destination::Field(Owner::ApprovalAmendment),
        }
    }
}

/// A question or approval field that can receive a whole paste atomically.
pub trait PasteField {
    /// Inserts `text` at the field's cursor under `ceiling`.
    fn insert_paste(&mut self, text: &str, ceiling: usize) -> InsertOutcome;
}

/// Effects the paste runtime applies outside the input state it owns.
pub trait PasteRuntimeSink: InputLimitFeedbackSink {
    /// Resets the terminal escape decoder at the start of a paste.
    fn reset_escape_decoder(&mut self);
}

/// Image state borrowed while a composer paste is delivered.
pub struct ImagePasteContext<'a> {
    /// Reads path tokens through the host filesystem.
    pub reader: &'a ImageReader,
    /// Resolves relative paths from this workspace.
    pub workspace_root: &'a WorkspaceRoot,
    /// Captures snapshots and reports image-specific rejection notices.
    pub admission: &'a dyn ImageAdmission,
    /// Attachments already waiting with the draft.
    pub pending_images: &'a mut Vec<ImageAttachment>,
    /// The id the next accepted image receives.
    pub image_ids: &'a mut ImageIdCounter,
}

/// Everything needed to deliver a completed paste.
pub struct PasteDelivery<'a, S: PasteRuntimeSink> {
    /// The unified input owner.
    pub runtime: &'a mut Runtime,
    /// Trace destination for discarded input.
    pub tracer: &'a Tracer,
    /// Rendering, decoder, and domain-notice effects.
    pub sink: &'a mut S,
    /// The active question field, when one exists.
    pub question: Option<&'a mut dyn PasteField>,
    /// The active approval amendment field, when one exists.
    pub approval: Option<&'a mut dyn PasteField>,
    /// Image services and pending attachment state.
    pub images: ImagePasteContext<'a>,
    /// The session's skill catalog and picker, when installed.
    pub skills: Option<&'a mut SkillRuntime>,
}

/// Why a completed paste could not be delivered.
#[derive(Debug, thiserror::Error)]
pub enum PasteRuntimeError<E> {
    /// Recording an input-limit notice failed.
    #[error("input-limit feedback failed: {0}")]
    Feedback(E),
    /// Capturing an image failed in a way the image layer could not present.
    #[error(transparent)]
    ImageCapture(#[from] trogonai_harness_images::SnapshotFailureError),
    /// Every image id has already been handed out.
    #[error("there are no image ids left to give")]
    ImageIdsExhausted,
    /// Every pasted-block id has already been handed out.
    #[error("there are no pasted-block ids left to give")]
    PasteIdsExhausted,
}

/// Starts a paste and clears state that cannot survive its first byte.
pub fn begin_paste<S: PasteRuntimeSink>(
    runtime: &mut Runtime,
    tracer: &Tracer,
    sink: &mut S,
    focus: PasteFocus,
    max_input_len: usize,
) {
    let destination = focus.destination();
    let buffer_limit = match destination {
        Destination::Field(Owner::Composer) => runtime.editor().available_bytes_within(max_input_len),
        Destination::Field(Owner::QuestionFreeform | Owner::ApprovalAmendment)
        | Destination::Nowhere
        | Destination::AuthCode => max_input_len,
    };

    discard_pending_scalar(tracer, runtime.scalar_mut(), "paste_started");
    runtime.paste_mut().begin(tracer, destination, buffer_limit);
    runtime.editor_mut().rejection_mut().clear();

    let cleared = runtime.gestures_mut().reset();
    if cleared.ctrl_c_exit() {
        trace_log!(
            tracer,
            "input",
            "event=ctrl_c_exit_disarmed reason=pending_gesture_reset"
        );
    }
    if cleared.escape_clear() {
        trace_log!(tracer, "input", "event=esc_clear_disarmed reason=pending_gesture_reset");
    }
    if cleared.escape_interrupt() {
        trace_log!(
            tracer,
            "input",
            "event=esc_interrupt_disarmed reason=pending_gesture_reset"
        );
    }
    sink.reset_escape_decoder();
    if cleared.any() {
        sink.request_render(InputLimitSurface::Footer);
    }
    trace_log!(tracer, "input", "paste begin owner={}", destination_name(destination));
}

/// Feeds one byte to the active paste.
pub fn handle_active_paste_byte(runtime: &mut Runtime, byte: u8) {
    runtime.paste_mut().consume_byte(byte);
}

/// Delivers a paste whose terminal read has ended.
///
/// # Errors
///
/// Returns a notice failure, image capture failure, or exhausted image id.
pub async fn settle_paste_delivery_epoch<S>(
    delivery: &mut PasteDelivery<'_, S>,
    max_input_len: usize,
) -> Result<bool, PasteRuntimeError<S::Error>>
where
    S: PasteRuntimeSink,
    S::Error: Display,
{
    match delivery.runtime.paste().settle_delivery_epoch() {
        Settlement::Unsettled => return Ok(false),
        Settlement::Finish(finish) => {
            let destination = delivery.runtime.paste().destination();
            let owner = destination.map_or("none", destination_name);
            trace_log!(
                delivery.tracer,
                "input",
                "paste end owner={} bytes={}",
                owner,
                delivery.runtime.paste().byte_count()
            );
            if finish.dropped_suffix.any() {
                trace_log!(
                    delivery.tracer,
                    "input",
                    "paste suffix dropped owner={} bytes={} reason=same_delivery_as_end_marker",
                    owner,
                    finish.dropped_suffix.get()
                );
            }
            finish_paste(delivery, max_input_len).await?;
            if finish.dropped_suffix.any() {
                delivery
                    .sink
                    .write_domain_notice(SemanticNotice::new(
                        "input",
                        NoticeTone::Warning,
                        "Input that arrived right after the paste was ignored.",
                    ))
                    .map_err(PasteRuntimeError::Feedback)?;
            }
        }
    }
    Ok(true)
}

/// Delivers the bytes held by a completed paste to its original field.
///
/// # Errors
///
/// Returns a notice failure, image capture failure, or exhausted image id.
pub async fn finish_paste<S>(
    delivery: &mut PasteDelivery<'_, S>,
    max_input_len: usize,
) -> Result<(), PasteRuntimeError<S::Error>>
where
    S: PasteRuntimeSink,
    S::Error: Display,
{
    let Some(destination) = delivery.runtime.paste().destination() else {
        return Ok(());
    };
    if delivery.runtime.paste().overflow_bytes() > 0 {
        if destination == Destination::AuthCode {
            delivery
                .runtime
                .paste_mut()
                .reset_secret_with_trace(delivery.tracer, ResetReason::SessionReset);
            delivery.sink.request_render(InputLimitSurface::Footer);
            delivery
                .sink
                .write_domain_notice(SemanticNotice::new(
                    "auth",
                    NoticeTone::Error,
                    "The authorization code is too long.",
                ))
                .map_err(PasteRuntimeError::Feedback)?;
            return Ok(());
        }
        let owner = owner_for_destination(destination).expect("only a field destination retains overflow bytes");
        let attempted = delivery.runtime.paste().attempted_bytes();
        delivery
            .runtime
            .paste_mut()
            .reset_with_trace(delivery.tracer, ResetReason::InputLimit(owner));
        report_limit(delivery, owner, attempted)?;
        return Ok(());
    }

    normalize_captured(delivery.runtime.paste_mut(), destination);
    if !matches!(destination, Destination::Nowhere) && !is_model_safe(delivery.runtime.paste().captured()) {
        if destination == Destination::AuthCode {
            delivery
                .runtime
                .paste_mut()
                .reset_secret_with_trace(delivery.tracer, ResetReason::InvalidUtf8);
        } else {
            delivery
                .runtime
                .paste_mut()
                .reset_with_trace(delivery.tracer, ResetReason::InvalidUtf8);
        }
        delivery.sink.request_render(surface_for_destination(destination));
        delivery
            .sink
            .write_domain_notice(SemanticNotice::new(
                "input",
                NoticeTone::Error,
                "Pasted text contains unsupported bytes and was not added to the draft.",
            ))
            .map_err(PasteRuntimeError::Feedback)?;
        return Ok(());
    }

    match destination {
        Destination::Nowhere => {
            delivery
                .runtime
                .paste_mut()
                .reset_with_trace(delivery.tracer, ResetReason::DecisionPromptActive);
        }
        Destination::AuthCode => {
            // Sign-in code delivery is owned by the auth surface; without it the
            // capture must still be zeroed rather than left in memory.
            delivery
                .runtime
                .paste_mut()
                .reset_secret_with_trace(delivery.tracer, ResetReason::SessionReset);
        }
        Destination::Field(Owner::QuestionFreeform) => {
            finish_field_paste(delivery, Owner::QuestionFreeform, max_input_len)?;
        }
        Destination::Field(Owner::ApprovalAmendment) => {
            finish_field_paste(delivery, Owner::ApprovalAmendment, max_input_len)?;
        }
        Destination::Field(Owner::Composer) => {
            delivery.runtime.paste_mut().begin_handling();
            if let Err(error) = finalize_pasted_block(delivery, max_input_len).await {
                let label = error.to_string();
                delivery.runtime.paste_mut().reset_with_trace(
                    delivery.tracer,
                    ResetReason::FinalizeFailed(FinalizeFailure::new(Owner::Composer, &label)),
                );
                return Err(error);
            }
            delivery.runtime.paste_mut().finish_handled();
            delivery.sink.request_render(InputLimitSurface::Footer);
        }
    }
    Ok(())
}

/// Inserts the composer's captured bytes, collapsing large text and promoting
/// image path tokens.
///
/// # Errors
///
/// Returns a notice failure, image capture failure, or exhausted image id.
pub async fn finalize_pasted_block<S>(
    delivery: &mut PasteDelivery<'_, S>,
    max_input_len: usize,
) -> Result<(), PasteRuntimeError<S::Error>>
where
    S: PasteRuntimeSink,
    S::Error: Display,
{
    if delivery.runtime.paste().captured().is_empty() {
        return Ok(());
    }
    let text = std::str::from_utf8(delivery.runtime.paste().captured())
        .expect("finish_paste checked model-safe UTF-8")
        .to_owned();

    if has_image_path_token(&text) {
        handle_pasted_bytes(delivery, &text, max_input_len).await?;
        delivery.runtime.paste_mut().captured_mut().clear();
        return Ok(());
    }

    let start = selection_start_or_cursor(delivery.runtime.editor());
    if !should_use_placeholder(&text) {
        match delivery.runtime.editor_mut().replace_selection_or_insert_within(
            delivery.tracer,
            Some(delivery.images.pending_images),
            &text,
            max_input_len,
            PickerPolicy::Preserve,
        ) {
            WriteOutcome::Written => maybe_open_pasted_skill_menu(
                delivery.skills.as_deref_mut(),
                delivery.runtime.editor().composer().text(),
                start,
                start.saturating_add(text.len()),
            ),
            WriteOutcome::OverLimit => {
                report_limit(delivery, Owner::Composer, text.len())?;
            }
            WriteOutcome::NothingToReplace => {
                unreachable!("insertion or a live selection always has a target")
            }
        }
        delivery.runtime.paste_mut().captured_mut().clear();
        return Ok(());
    }

    if !delivery
        .runtime
        .editor()
        .can_replace_selection_or_insert(text.len(), max_input_len)
    {
        report_limit(delivery, Owner::Composer, text.len())?;
        delivery.runtime.paste_mut().captured_mut().clear();
        return Ok(());
    }

    let id = delivery.runtime.editor().entities().next_paste_id();
    let provisional = PastedBlock::new(id, text, Span::empty());
    let placeholder = provisional.placeholder();
    let outcome = delivery.runtime.editor_mut().replace_selection_or_insert_within(
        delivery.tracer,
        Some(delivery.images.pending_images),
        &placeholder,
        max_input_len,
        PickerPolicy::Preserve,
    );
    debug_assert_eq!(outcome, WriteOutcome::Written);
    let span = Span::new(start, start + placeholder.len()).expect("a nonempty placeholder span");
    delivery
        .runtime
        .editor_mut()
        .entities_mut()
        .register_pasted_block(PastedBlock::new(id, provisional.text(), span));
    let next = id.number().checked_add(1).ok_or(PasteRuntimeError::PasteIdsExhausted)?;
    delivery
        .runtime
        .editor_mut()
        .entities_mut()
        .set_next_paste_id(PasteId::new(next));
    delivery.runtime.history_boundary();
    delivery.runtime.paste_mut().captured_mut().clear();
    Ok(())
}

/// Rewrites image path tokens in `text` and commits the resulting structured
/// edit atomically.
///
/// # Errors
///
/// Returns a notice failure, image capture failure, or exhausted image id.
pub async fn handle_pasted_bytes<S>(
    delivery: &mut PasteDelivery<'_, S>,
    text: &str,
    max_input_len: usize,
) -> Result<(), PasteRuntimeError<S::Error>>
where
    S: PasteRuntimeSink,
    S::Error: Display,
{
    let first_image_id = delivery
        .images
        .image_ids
        .peek()
        .ok_or(PasteRuntimeError::ImageIdsExhausted)?;
    let mut replacement = String::new();
    let mut images = Vec::new();
    let mut tokens = Vec::new();
    let bytes = text.as_bytes();
    let mut previous = 0usize;
    let mut index = 0usize;

    while index < bytes.len() {
        while index < bytes.len() && is_whitespace(bytes[index]) {
            index += 1;
        }
        if index >= bytes.len() {
            break;
        }
        let start = index;
        index = next_shell_token_end(text, start);
        let raw = &text[start..index];
        let Some(token) = split_image_path_token(raw) else {
            continue;
        };
        let mut attached = match delivery
            .images
            .reader
            .load_user(delivery.images.workspace_root, token.path)
            .await
        {
            Ok(image) => image,
            Err(ImageUnreadableError::TooLarge) => {
                delivery
                    .images
                    .admission
                    .write_domain_notice(SemanticNotice::new("images", NoticeTone::Error, IMAGE_TOO_LARGE_NOTICE))
                    .await;
                continue;
            }
            Err(_) => continue,
        };
        let Some(id) = first_image_id.checked_add(images.len()) else {
            delivery.images.admission.discard_image_snapshots(&mut images).await;
            return Err(PasteRuntimeError::ImageIdsExhausted);
        };
        attached.id = id;
        match capture_image_attachment_for_admission(delivery.images.admission, &mut attached, ImageSource::AtPath)
            .await
        {
            Ok(CaptureAdmission::Captured) => {}
            Ok(CaptureAdmission::Rejected) => continue,
            Ok(CaptureAdmission::PartiallyWithheld) => {
                unreachable!("a single image's admission never withholds a batch")
            }
            Err(error) => {
                images.push(attached);
                delivery.images.admission.discard_image_snapshots(&mut images).await;
                return Err(PasteRuntimeError::ImageCapture(error));
            }
        }

        replacement.push_str(&text[previous..start]);
        let placeholder = image_placeholder(id);
        let relative_start = replacement.len();
        replacement.push_str(&placeholder);
        tokens.push(ImageToken {
            span: Span::new(relative_start, relative_start + placeholder.len()).expect("a placeholder span"),
            id: ImageId::new(id),
        });
        replacement.push_str(token.suffix);
        images.push(attached);
        previous = index;
    }
    replacement.push_str(&text[previous..]);

    let start = selection_start_or_cursor(delivery.runtime.editor());
    if images.is_empty() {
        match delivery.runtime.editor_mut().replace_selection_or_insert_within(
            delivery.tracer,
            Some(delivery.images.pending_images),
            &replacement,
            max_input_len,
            PickerPolicy::Preserve,
        ) {
            WriteOutcome::Written => {
                delivery.runtime.editor_mut().rejection_mut().clear();
                maybe_open_pasted_skill_menu(
                    delivery.skills.as_deref_mut(),
                    delivery.runtime.editor().composer().text(),
                    start,
                    start.saturating_add(replacement.len()),
                );
            }
            WriteOutcome::OverLimit => {
                report_limit(delivery, Owner::Composer, text.len())?;
            }
            WriteOutcome::NothingToReplace => {
                unreachable!("insertion or a live selection always has a target")
            }
        }
        return Ok(());
    }

    if first_image_id.checked_add(images.len()).is_none() {
        delivery.images.admission.discard_image_snapshots(&mut images).await;
        return Err(PasteRuntimeError::ImageIdsExhausted);
    }

    if !delivery
        .runtime
        .editor()
        .can_replace_selection_or_insert(replacement.len(), max_input_len)
    {
        delivery.images.admission.discard_image_snapshots(&mut images).await;
        report_limit(delivery, Owner::Composer, text.len())?;
        return Ok(());
    }

    let outcome = delivery.runtime.editor_mut().replace_selection_or_insert_within(
        delivery.tracer,
        Some(delivery.images.pending_images),
        &replacement,
        max_input_len,
        PickerPolicy::Preserve,
    );
    debug_assert_eq!(outcome, WriteOutcome::Written);
    for mut token in tokens {
        token.span = Span::new(start + token.span.start(), start + token.span.end())
            .expect("the structured start preserves span order");
        delivery.runtime.editor_mut().entities_mut().register_image_token(token);
    }
    for image in images {
        let expected = image.id;
        delivery.images.pending_images.push(image);
        debug_assert_eq!(delivery.images.image_ids.allocate(), Some(expected));
    }
    delivery.runtime.history_boundary();
    delivery.runtime.editor_mut().rejection_mut().clear();
    maybe_open_pasted_skill_menu(
        delivery.skills.as_deref_mut(),
        delivery.runtime.editor().composer().text(),
        start,
        start.saturating_add(replacement.len()),
    );
    delivery.runtime.editor_mut().pickers_mut().clear_model_picker_flow();
    delivery.runtime.editor_mut().pickers_mut().reset_file_picker();
    Ok(())
}

fn finish_field_paste<S>(
    delivery: &mut PasteDelivery<'_, S>,
    owner: Owner,
    max_input_len: usize,
) -> Result<(), PasteRuntimeError<S::Error>>
where
    S: PasteRuntimeSink,
    S::Error: Display,
{
    let text = std::str::from_utf8(delivery.runtime.paste().captured())
        .expect("finish_paste checked model-safe UTF-8")
        .to_owned();
    let target = match owner {
        Owner::QuestionFreeform => delivery.question.as_deref_mut(),
        Owner::ApprovalAmendment => delivery.approval.as_deref_mut(),
        Owner::Composer => unreachable!("the composer has its own finalizer"),
    };
    let Some(target) = target else {
        delivery
            .runtime
            .paste_mut()
            .reset_with_trace(delivery.tracer, ResetReason::SessionReset);
        return Ok(());
    };
    match target.insert_paste(&text, max_input_len) {
        InsertOutcome::Inserted => {
            delivery.runtime.editor_mut().rejection_mut().clear();
            delivery.runtime.paste_mut().finish_handled();
            delivery.sink.request_render(InputLimitSurface::Modal);
        }
        InsertOutcome::Inactive => {
            delivery
                .runtime
                .paste_mut()
                .reset_with_trace(delivery.tracer, ResetReason::SessionReset);
        }
        InsertOutcome::LimitExceeded => {
            let attempted = text.len();
            delivery
                .runtime
                .paste_mut()
                .reset_with_trace(delivery.tracer, ResetReason::InputLimit(owner));
            report_limit(delivery, owner, attempted)?;
        }
    }
    Ok(())
}

fn report_limit<S>(
    delivery: &mut PasteDelivery<'_, S>,
    owner: Owner,
    attempted_bytes: usize,
) -> Result<(), PasteRuntimeError<S::Error>>
where
    S: PasteRuntimeSink,
{
    report_input_limit(
        delivery.tracer,
        delivery.runtime.editor_mut().rejection_mut(),
        delivery.sink,
        owner,
        attempted_bytes,
    )
    .map_err(PasteRuntimeError::Feedback)
}

fn normalize_captured(paste: &mut trogonai_harness_input::BracketedPaste, destination: Destination) {
    if matches!(destination, Destination::Nowhere | Destination::AuthCode) {
        return;
    }
    normalize_line_endings_in_place(paste.captured_mut());
    if destination == Destination::Field(Owner::ApprovalAmendment) {
        normalize_approval_amendment_paste_in_place(paste.captured_mut());
    }
}

fn normalize_line_endings_in_place(bytes: &mut Vec<u8>) {
    let mut read = 0usize;
    let mut write = 0usize;
    while read < bytes.len() {
        let byte = bytes[read];
        if byte == b'\r' {
            bytes[write] = b'\n';
            write += 1;
            read += 1;
            if bytes.get(read) == Some(&b'\n') {
                read += 1;
            }
        } else {
            bytes[write] = byte;
            write += 1;
            read += 1;
        }
    }
    bytes.truncate(write);
}

fn normalize_approval_amendment_paste_in_place(bytes: &mut [u8]) {
    for byte in bytes {
        if matches!(*byte, b'\n' | b'\t') {
            *byte = b' ';
        }
    }
}

fn maybe_open_pasted_skill_menu(skills: Option<&mut SkillRuntime>, input: &str, start: usize, end: usize) {
    let Some(skills) = skills else {
        return;
    };
    if skills.menu().is_active() {
        return;
    }
    let limit = end.min(input.len());
    let mut index = start.min(input.len());
    while index < limit {
        if input.as_bytes()[index] != b'$' {
            index += 1;
            continue;
        }
        let query_start = index + 1;
        let query_end = skill_token_end(input, query_start);
        if query_end == query_start {
            index += 1;
            continue;
        }
        let query = &input[query_start..query_end];
        if !mention_menu_open(skills.skills(), SourceFilter::All, query) {
            index += 1;
            continue;
        }
        let target = Span::new(index, query_end);
        skills.open_menu_with_query(MenuOrigin::Paste, target, query);
        return;
    }
}

fn skill_token_end(input: &str, start: usize) -> usize {
    let mut end = start;
    while let Some(byte) = input.as_bytes().get(end) {
        if !(byte.is_ascii_alphanumeric() || matches!(*byte, b'_' | b'-' | b'.' | b':')) {
            break;
        }
        end += 1;
    }
    end
}

fn selection_start_or_cursor(editor: &trogonai_harness_input::Editor) -> usize {
    editor
        .composer()
        .selection()
        .map_or(editor.composer().cursor(), |selection| selection.start())
}

const fn owner_for_destination(destination: Destination) -> Option<Owner> {
    match destination {
        Destination::Field(owner) => Some(owner),
        Destination::Nowhere | Destination::AuthCode => None,
    }
}

const fn surface_for_destination(destination: Destination) -> InputLimitSurface {
    match destination {
        Destination::Field(Owner::Composer) | Destination::AuthCode => InputLimitSurface::Footer,
        Destination::Field(Owner::QuestionFreeform | Owner::ApprovalAmendment) | Destination::Nowhere => {
            InputLimitSurface::Modal
        }
    }
}

const fn destination_name(destination: Destination) -> &'static str {
    match destination {
        Destination::Field(Owner::Composer) => "composer",
        Destination::Field(Owner::QuestionFreeform) => "question_freeform",
        Destination::Field(Owner::ApprovalAmendment) => "approval_amendment",
        Destination::Nowhere => "decision_prompt",
        Destination::AuthCode => "authorization_code",
    }
}

#[cfg(test)]
mod tests;
