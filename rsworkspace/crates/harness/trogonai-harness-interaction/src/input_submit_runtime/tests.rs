use std::sync::{Arc, Mutex};

use trogonai_harness_commands::SLASH_REGISTRY;
use trogonai_harness_host::memory::MemoryFileSystem;
use trogonai_harness_images::ImageSource;
use trogonai_harness_input::{PasteId, PickerPolicy};
use trogonai_harness_types::{ImageId, SemanticNotice, Span, TurnId};

use super::*;

fn draft(text: &str) -> SubmissionDraft<'_, 'static> {
    SubmissionDraft {
        expanded_text: text,
        expanded_len: Some(text.len()),
        max_input_len: usize::MAX,
        slash_registry: SLASH_REGISTRY,
        slash_picker: SlashPicker::NotTriggered,
        has_pending_images: false,
        direct_terminal_available: true,
    }
}

#[test]
fn direct_terminal_route_requires_the_literal_first_character() {
    assert_eq!(direct_command("!printf ready"), Some("printf ready"));
    assert_eq!(direct_command("!"), Some(""));
    assert_eq!(direct_command(" !printf prompt"), None);
    assert_eq!(direct_command("ordinary prompt"), None);
}

#[test]
fn input_limit_refusal_precedes_direct_terminal_routing() {
    let mut input = draft("!printf ready");
    input.expanded_len = Some(13);
    input.max_input_len = 12;

    assert_eq!(
        classify_submission(input),
        SubmissionRoute::Refused(SubmissionRefusal::InputLimit { attempted_bytes: 13 })
    );
}

#[test]
fn direct_terminal_routing_precedes_slash_and_empty_prompt_guards() {
    assert_eq!(
        classify_submission(draft("!")),
        SubmissionRoute::DirectTerminal { command: "" }
    );
    assert_eq!(
        classify_submission(draft("!/help")),
        SubmissionRoute::DirectTerminal { command: "/help" }
    );
}

#[test]
fn a_known_slash_command_routes_before_prompt_admission() {
    let mut input = draft(" \t/help");
    input.slash_picker = SlashPicker::Dismissed;

    assert_eq!(
        classify_submission(input),
        SubmissionRoute::SlashCommand {
            command: "/help",
            requires_prompt_credential: false,
        }
    );
}

#[test]
fn a_visible_slash_completion_resolves_before_known_command_lookup() {
    let mut input = draft("/he");
    input.slash_picker = SlashPicker::Active {
        candidate_count: 1,
        visible_completion_count: 1,
        selected_index: 0,
    };

    assert_eq!(
        classify_submission(input),
        SubmissionRoute::SlashCommand {
            command: "/help",
            requires_prompt_credential: false,
        }
    );
}

#[test]
fn unknown_slash_routes_only_while_the_empty_picker_is_active() {
    let mut input = draft("/unknown");
    assert_eq!(classify_submission(input), SubmissionRoute::Prompt { text: "/unknown" });

    input.slash_picker = SlashPicker::Dismissed;
    assert_eq!(classify_submission(input), SubmissionRoute::Prompt { text: "/unknown" });

    input.slash_picker = SlashPicker::Active {
        candidate_count: 0,
        visible_completion_count: 0,
        selected_index: 0,
    };
    assert_eq!(
        classify_submission(input),
        SubmissionRoute::SlashCommand {
            command: "/unknown",
            requires_prompt_credential: false,
        }
    );
}

#[test]
fn slash_text_with_arguments_stays_a_prompt_when_unknown() {
    let mut input = draft("/unknown argument");
    input.slash_picker = SlashPicker::Active {
        candidate_count: 0,
        visible_completion_count: 0,
        selected_index: 0,
    };

    assert_eq!(
        classify_submission(input),
        SubmissionRoute::Prompt {
            text: "/unknown argument"
        }
    );
}

#[test]
fn empty_prompt_guard_uses_only_the_contract_ascii_trim_set() {
    assert_eq!(
        classify_submission(draft(" \t\r\n")),
        SubmissionRoute::EmptyDraft {
            has_pending_images: false
        }
    );
    assert_eq!(
        classify_submission(draft("\u{000b}")),
        SubmissionRoute::Prompt { text: "\u{000b}" }
    );
    assert_eq!(
        classify_submission(draft("\u{00a0}")),
        SubmissionRoute::Prompt { text: "\u{00a0}" }
    );
}

#[test]
fn image_only_submission_is_distinct_from_a_blank_draft() {
    let mut input = draft("");
    input.has_pending_images = true;

    assert_eq!(
        classify_submission(input),
        SubmissionRoute::EmptyDraft {
            has_pending_images: true
        }
    );
}

#[test]
fn model_selection_requires_credentials_but_bare_model_status_does_not() {
    assert_eq!(
        classify_submission(draft("/model")),
        SubmissionRoute::SlashCommand {
            command: "/model",
            requires_prompt_credential: false,
        }
    );
    assert_eq!(
        classify_submission(draft("/model claude")),
        SubmissionRoute::SlashCommand {
            command: "/model claude",
            requires_prompt_credential: true,
        }
    );
}

#[test]
fn prompt_boundary_whitespace_survives_classification() {
    let text = "    if True:\n        print(\"x\")\n";

    assert_eq!(classify_submission(draft(text)), SubmissionRoute::Prompt { text });
}

#[test]
fn acceptance_records_history_before_clearing_the_composer() {
    let tracer = Tracer::disabled();
    let mut runtime = Runtime::new();
    runtime.editor_mut().insert(&tracer, "accepted", PickerPolicy::Clear);

    commit_accepted_draft(
        &mut runtime,
        &tracer,
        100,
        AcceptedDraft {
            text: "accepted",
            pasted_blocks: &[],
            images: &[],
            image_tokens: &[],
            skill_tokens: &[],
        },
    );

    assert_eq!(runtime.prompts().entry_text(0), Some("accepted"));
    assert!(runtime.editor().composer().text().is_empty());
}

#[derive(Default)]
struct Handler {
    events: Vec<String>,
    credential_available: bool,
    admission: Option<PromptAdmission>,
    paused_queue: bool,
}

impl SubmitRuntimeHandler for Handler {
    type Error = ();
    type PreparedPrompt = String;

    fn report_input_limit(&mut self, attempted_bytes: usize) -> Result<(), Self::Error> {
        self.events.push(format!("limit:{attempted_bytes}"));
        Ok(())
    }

    fn submit_direct_terminal(&mut self, command: &str) -> Result<(), Self::Error> {
        self.events.push(format!("direct:{command}"));
        Ok(())
    }

    fn ensure_prompt_credential(&mut self) -> Result<CredentialPreflight, Self::Error> {
        self.events.push("preflight".to_owned());
        Ok(if self.credential_available {
            CredentialPreflight::Ready
        } else {
            CredentialPreflight::Unavailable
        })
    }

    fn submit_slash_command(
        &mut self,
        command: &str,
        retained_prefix: Option<&str>,
        max_prompt_history: usize,
    ) -> Result<(), Self::Error> {
        self.events.push(format!(
            "slash:{command}:{}:{max_prompt_history}",
            retained_prefix.unwrap_or("-")
        ));
        Ok(())
    }

    fn enqueue_image_only_prompt(&mut self) -> Result<PromptAdmission, Self::Error> {
        self.events.push("enqueue-image-only".to_owned());
        Ok(self.admission.unwrap_or(PromptAdmission::Accepted))
    }

    fn commit_image_only_prompt(&mut self) -> Result<(), Self::Error> {
        self.events.push("commit-image-only".to_owned());
        Ok(())
    }

    fn submit_paused_queue_unchanged(&mut self) -> Result<PausedQueueSubmission, Self::Error> {
        self.events.push("paused-queue".to_owned());
        Ok(if self.paused_queue {
            PausedQueueSubmission::Submitted
        } else {
            PausedQueueSubmission::NotActive
        })
    }

    fn begin_idle_submitted_prompt_transition(&mut self) {
        self.events.push("begin-idle-transition".to_owned());
    }

    fn clear_empty_draft(&mut self) {
        self.events.push("clear-empty".to_owned());
    }

    fn prepare_prompt(&mut self, text: &str) -> Result<Self::PreparedPrompt, Self::Error> {
        self.events.push(format!("prepare:{text}"));
        Ok(text.to_owned())
    }

    fn enqueue_prompt(&mut self, prompt: &mut Self::PreparedPrompt) -> Result<PromptAdmission, Self::Error> {
        self.events.push(format!("enqueue:{prompt}"));
        Ok(self.admission.unwrap_or(PromptAdmission::Accepted))
    }

    fn commit_prompt(&mut self, prompt: Self::PreparedPrompt, max_prompt_history: usize) -> Result<(), Self::Error> {
        self.events.push(format!("commit:{prompt}:{max_prompt_history}"));
        Ok(())
    }
}

fn submit_input<'draft>(
    raw_text: &'draft str,
    expanded_text: &'draft str,
    pasted_blocks: &'draft PastedBlocks,
    image_tokens: &'draft [ImageToken],
    pending_images: &'draft [ImageAttachment],
) -> SubmitInput<'draft, 'static> {
    SubmitInput {
        raw_text,
        expanded_text,
        expanded_len: Some(expanded_text.len()),
        max_input_len: usize::MAX,
        slash_registry: SLASH_REGISTRY,
        slash_picker: SlashPicker::NotTriggered,
        pasted_blocks,
        image_tokens,
        pending_images,
        direct_terminal_available: true,
    }
}

fn attachment(id: usize) -> ImageAttachment {
    ImageAttachment {
        id,
        path: format!("/image-{id}.png"),
        media_type: "image/png".to_owned(),
        snapshot_path: None,
        snapshot_sha256: None,
    }
}

#[derive(Default)]
struct Admission {
    captured: Mutex<Vec<usize>>,
    discarded: Mutex<Vec<usize>>,
    said: Mutex<Vec<SemanticNotice>>,
    reject: Option<usize>,
}

struct PreparedHandler {
    credential: CredentialPreflight,
    admission: PromptAdmission,
    transition: Option<SubmittedPromptTransition>,
}

impl PreparedSubmissionHandler for PreparedHandler {
    type Error = ();

    fn ensure_prompt_credential(&mut self) -> Result<CredentialPreflight, Self::Error> {
        Ok(self.credential)
    }

    fn enqueue_prepared(&mut self, _prepared: &PreparedSubmission) -> Result<PromptAdmission, Self::Error> {
        Ok(self.admission)
    }

    fn apply_submitted_transition(&mut self, transition: SubmittedPromptTransition) {
        self.transition = Some(transition);
    }
}

#[async_trait::async_trait]
impl ImageAdmission for Admission {
    async fn capture_image_attachment(
        &self,
        attachment: &mut ImageAttachment,
        _source: ImageSource<'_>,
    ) -> Result<(), SnapshotFailureError> {
        if self.reject == Some(attachment.id) {
            return Err(SnapshotFailureError::TooLarge);
        }
        self.captured.lock().unwrap().push(attachment.id);
        attachment.snapshot_path = Some(format!("snapshots/{}.png", attachment.id));
        attachment.snapshot_sha256 = Some("00".repeat(32));
        Ok(())
    }

    async fn discard_image_snapshots(&self, attachments: &mut [ImageAttachment]) {
        self.discarded
            .lock()
            .unwrap()
            .extend(attachments.iter().map(|image| image.id));
        for attachment in attachments {
            attachment.snapshot_path = None;
            attachment.snapshot_sha256 = None;
        }
    }

    async fn write_domain_notice(&self, notice: SemanticNotice) {
        self.said.lock().unwrap().push(notice);
    }
}

#[test]
fn an_image_prefixed_command_routes_after_plain_slash_guards_and_before_prompt_preparation() {
    let placeholder = "[Image #7]";
    let text = format!("{placeholder} /help");
    let tokens = [ImageToken {
        span: Span::new(0, placeholder.len()).expect("forward span"),
        id: ImageId::new(7),
    }];
    let images = [attachment(7)];
    let pastes = PastedBlocks::new();
    let mut handler = Handler {
        credential_available: true,
        ..Handler::default()
    };

    let outcome = SubmitRuntime::submit(&mut handler, submit_input(&text, &text, &pastes, &tokens, &images), 25)
        .expect("slash callback succeeds");

    assert_eq!(outcome, SubmitOutcome::SlashCommand);
    assert_eq!(handler.events, ["slash:/help:[Image #7] :25"]);
}

#[test]
fn an_image_prefix_is_projected_through_paste_expansion_before_command_routing() {
    let block = PastedBlock::new(PasteId::new(1), "   ", Span::empty());
    let paste_placeholder = block.placeholder();
    let image_placeholder = "[Image #7]";
    let raw = format!("{paste_placeholder}{image_placeholder} /help");
    let block = PastedBlock::new(
        PasteId::new(1),
        "   ",
        Span::new(0, paste_placeholder.len()).expect("forward span"),
    );
    let pastes: PastedBlocks = [block].into_iter().collect();
    let image_start = paste_placeholder.len();
    let tokens = [ImageToken {
        span: Span::new(image_start, image_start + image_placeholder.len()).expect("forward span"),
        id: ImageId::new(7),
    }];
    let images = [attachment(7)];
    let expanded = format!("   {image_placeholder} /help");
    let mut handler = Handler::default();

    let outcome = SubmitRuntime::submit(
        &mut handler,
        submit_input(&raw, &expanded, &pastes, &tokens, &images),
        10,
    )
    .expect("slash callback succeeds");

    assert_eq!(outcome, SubmitOutcome::SlashCommand);
    assert_eq!(handler.events, ["slash:/help:   [Image #7] :10"]);
}

#[test]
fn prompt_preparation_precedes_credential_preflight_but_refusal_prevents_enqueue_and_commit() {
    let pastes = PastedBlocks::new();
    let mut handler = Handler::default();

    let outcome = SubmitRuntime::submit(&mut handler, submit_input("hello", "hello", &pastes, &[], &[]), 10)
        .expect("preflight succeeds as an operation");

    assert_eq!(outcome, SubmitOutcome::CredentialUnavailable);
    assert_eq!(handler.events, ["prepare:hello", "preflight"]);
}

#[test]
fn rejected_prompt_admission_does_not_run_commit_effects() {
    let pastes = PastedBlocks::new();
    let mut handler = Handler {
        credential_available: true,
        admission: Some(PromptAdmission::Rejected),
        ..Handler::default()
    };

    let outcome = SubmitRuntime::submit(&mut handler, submit_input("hello", "hello", &pastes, &[], &[]), 10)
        .expect("admission callback succeeds");

    assert_eq!(outcome, SubmitOutcome::PromptRejected);
    assert_eq!(handler.events, ["prepare:hello", "preflight", "enqueue:hello"]);
}

#[test]
fn accepted_prompt_admission_commits_only_after_enqueue() {
    let pastes = PastedBlocks::new();
    let mut handler = Handler {
        credential_available: true,
        ..Handler::default()
    };

    let outcome = SubmitRuntime::submit(&mut handler, submit_input("hello", "hello", &pastes, &[], &[]), 37)
        .expect("submission succeeds");

    assert_eq!(outcome, SubmitOutcome::PromptAccepted);
    assert_eq!(
        handler.events,
        ["prepare:hello", "preflight", "enqueue:hello", "commit:hello:37"]
    );
}

#[test]
fn a_typed_image_lookalike_forces_the_registered_image_to_a_fresh_id() {
    let text = "[Image #1] [Image #1]";
    let mut occurrences = [ImageOccurrence {
        span: Span::new(0, "[Image #1]".len()).expect("forward span"),
        attachment_index: 0,
        source_id: 1,
        submitted_id: 0,
    }];

    let submitted = map_submitted_images(text, vec![attachment(1)], &mut occurrences, 1).expect("coherent occurrence");

    assert_eq!(submitted.text, "[Image #2] [Image #1]");
    assert_eq!(submitted.images.len(), 1);
    assert_eq!(submitted.images[0].id, 2);
    assert_eq!(submitted.next_image_id, Some(3));
    assert_eq!(occurrences[0].submitted_id, 2);
}

#[test]
fn existing_and_extracted_images_are_queued_in_placeholder_order() {
    let raw = "before [Image #7] then typed.png";
    let effective = "before [Image #7] then [Image #8]";
    let image_start = "before ".len();
    let tokens = [ImageToken {
        span: Span::new(image_start, image_start + "[Image #7]".len()).expect("forward span"),
        id: ImageId::new(7),
    }];
    let pending = [attachment(7)];
    let extracted = [attachment(8)];
    let extracted_start = "before [Image #7] then ".len();
    let extracted_spans = [ImagePlaceholderSpan {
        start: extracted_start,
        end: extracted_start + "[Image #8]".len(),
        id: 8,
    }];

    let mut occurrences = project_image_occurrences_for_submit(
        raw,
        raw,
        raw,
        effective,
        &PastedBlocks::new(),
        &tokens,
        &pending,
        &extracted_spans,
        &extracted,
        true,
    );
    let submitted = map_submitted_images(effective, vec![attachment(7), attachment(8)], &mut occurrences, 9)
        .expect("coherent occurrences");

    assert_eq!(submitted.text, effective);
    assert_eq!(
        submitted.images.iter().map(|image| image.id).collect::<Vec<_>>(),
        [7, 8]
    );
    assert_eq!(
        occurrences
            .iter()
            .map(|occurrence| occurrence.attachment_index)
            .collect::<Vec<_>>(),
        [0, 1]
    );
}

#[test]
fn a_selected_skill_tracks_an_inline_image_replacement_and_its_punctuation() {
    let source = "photo.png, $review";
    let effective = "[Image #1], $review";
    let skill_start = "photo.png, ".len();
    let skill = SkillToken::new(
        Span::new(skill_start, source.len()).expect("forward span"),
        "review",
        "/tmp/review/SKILL.md",
        None,
    );
    let extracted_spans = [ImagePlaceholderSpan {
        start: 0,
        end: "[Image #1]".len(),
        id: 1,
    }];
    let extracted = [attachment(1)];
    let mut occurrences = project_image_occurrences_for_submit(
        source,
        source,
        source,
        effective,
        &PastedBlocks::new(),
        &[],
        &[],
        &extracted_spans,
        &extracted,
        true,
    );
    let submitted =
        map_submitted_images(effective, vec![attachment(1)], &mut occurrences, 2).expect("coherent occurrence");

    let projected = project_skill_tokens_for_submit(
        source,
        source,
        source,
        effective,
        &submitted.text,
        &PastedBlocks::new(),
        &[skill],
        true,
        &occurrences,
    );

    assert_eq!(submitted.text, "[Image #1], $review");
    assert_eq!(projected.len(), 1);
    assert_eq!(
        projected[0].span(),
        Span::new("[Image #1], ".len(), effective.len()).expect("forward span")
    );
}

#[test]
fn pasted_dollar_text_does_not_steal_the_selected_skill_span() {
    let placeholder = "[Pasted text #7, 1 line]";
    let raw = format!("{placeholder} $review");
    let block = PastedBlock::new(
        PasteId::new(7),
        "raw $review inside",
        Span::new(0, placeholder.len()).expect("forward span"),
    );
    let pastes: PastedBlocks = [block].into_iter().collect();
    let expanded = "raw $review inside $review";
    let selected_start = placeholder.len() + 1;
    let selected = SkillToken::new(
        Span::new(selected_start, raw.len()).expect("forward span"),
        "review",
        "/tmp/review/SKILL.md",
        None,
    );

    let projected = project_skill_tokens_for_submit(
        &raw,
        expanded,
        expanded,
        expanded,
        expanded,
        &pastes,
        &[selected],
        false,
        &[],
    );

    assert_eq!(projected.len(), 1);
    assert_eq!(
        projected[0].span(),
        Span::new("raw $review inside ".len(), expanded.len()).expect("forward span")
    );
}

#[test]
fn duplicate_occurrences_cannot_consume_one_attachment_twice() {
    let text = "[Image #1] [Image #1]";
    let mut occurrences = [
        ImageOccurrence {
            span: Span::new(0, "[Image #1]".len()).expect("forward span"),
            attachment_index: 0,
            source_id: 1,
            submitted_id: 0,
        },
        ImageOccurrence {
            span: Span::new("[Image #1] ".len(), text.len()).expect("forward span"),
            attachment_index: 0,
            source_id: 1,
            submitted_id: 0,
        },
    ];

    assert_eq!(
        map_submitted_images(text, vec![attachment(1)], &mut occurrences, 2),
        Err(ImageProjectionError::InvalidImageOccurrence)
    );
}

fn image_reader() -> ImageReader {
    ImageReader::new(Arc::new(
        MemoryFileSystem::new().with_bytes("/work/typed.png", b"\x89PNG\r\n\x1a\nimage".to_vec()),
    ))
}

fn prepare_request<'a>(
    text: &'a str,
    pastes: &'a PastedBlocks,
    pending: &'a [ImageAttachment],
    workspace_root: &'a WorkspaceRoot,
    next_id: usize,
) -> PrepareSubmission<'a> {
    PrepareSubmission {
        raw_input: text,
        expanded_text: text,
        pasted_blocks: pastes,
        image_tokens: &[],
        skill_tokens: &[],
        pending_images: pending,
        workspace_root,
        next_stable_image_id: Some(next_id),
    }
}

#[test]
fn extracted_images_receive_stable_ids_before_snapshot_capture() {
    let reader = image_reader();
    let admission = Admission::default();
    let pastes = PastedBlocks::new();
    let root = WorkspaceRoot::new("/work").expect("workspace root");

    let outcome = futures_executor::block_on(prepare_submission(
        &reader,
        &admission,
        prepare_request("inspect typed.png", &pastes, &[], &root, 8),
    ))
    .expect("preparation succeeds");
    let PrepareSubmissionOutcome::Prepared(prepared) = outcome;

    assert_eq!(prepared.text, "inspect [Image #8]");
    assert_eq!(prepared.images[0].id, 8);
    assert_eq!(*admission.captured.lock().unwrap(), [8]);
    assert_eq!(prepared.accepted_draft.input, "inspect [Image #8]");
    assert!(prepared.accepted_draft.pasted_blocks.is_empty());
}

#[test]
fn accepted_large_paste_keeps_compact_editable_provenance() {
    let placeholder = "[Pasted text #7, 1 line]";
    let raw = format!("before {placeholder} after");
    let block = PastedBlock::new(
        PasteId::new(7),
        "expanded backing",
        Span::new("before ".len(), "before ".len() + placeholder.len()).unwrap(),
    );
    let pastes: PastedBlocks = [block].into_iter().collect();
    let expanded = pastes.expand(&raw).into_owned();
    let reader = ImageReader::new(Arc::new(MemoryFileSystem::new()));
    let admission = Admission::default();
    let root = WorkspaceRoot::new("/work").expect("workspace root");

    let outcome = futures_executor::block_on(prepare_submission(
        &reader,
        &admission,
        PrepareSubmission {
            raw_input: &raw,
            expanded_text: &expanded,
            pasted_blocks: &pastes,
            image_tokens: &[],
            skill_tokens: &[],
            pending_images: &[],
            workspace_root: &root,
            next_stable_image_id: Some(1),
        },
    ))
    .expect("preparation succeeds");
    let PrepareSubmissionOutcome::Prepared(prepared) = outcome;

    assert_eq!(prepared.text, expanded);
    assert_eq!(prepared.accepted_draft.input, raw);
    assert_eq!(prepared.accepted_draft.pasted_blocks, pastes);
    assert_eq!(
        prepared
            .accepted_draft
            .pasted_blocks
            .expand(&prepared.accepted_draft.input),
        prepared.text
    );
}

#[test]
fn queue_commit_advances_reserved_ids_records_provenance_and_releases_images() {
    let reader = image_reader();
    let admission = Admission::default();
    let pastes = PastedBlocks::new();
    let root = WorkspaceRoot::new("/work").expect("workspace root");
    let mut pending = Vec::new();
    let PrepareSubmissionOutcome::Prepared(prepared) = futures_executor::block_on(prepare_submission(
        &reader,
        &admission,
        prepare_request("typed.png", &pastes, &pending, &root, 4),
    ))
    .expect("preparation succeeds");
    pending.push(attachment(99));
    let mut ids = ImageIdCounter::starting_at(4);
    let tracer = Tracer::disabled();
    let mut runtime = Runtime::new();
    runtime.editor_mut().insert(&tracer, "typed.png", PickerPolicy::Clear);

    commit_prepared_submission(&mut runtime, &mut pending, &mut ids, &tracer, 10, &prepared)
        .expect("reservation remains current");

    assert_eq!(ids.peek(), Some(5));
    assert!(pending.is_empty());
    assert!(runtime.editor().composer().text().is_empty());
    assert_eq!(runtime.prompts().entry_text(0), Some("[Image #4]"));
    assert_eq!(runtime.prompts().entry(0).unwrap().images()[0].id, 4);
}

#[test]
fn withheld_inline_capture_falls_back_to_plain_text_rather_than_rejecting_the_turn() {
    let reader = image_reader();
    let admission = Admission {
        reject: Some(3),
        ..Admission::default()
    };
    let pastes = PastedBlocks::new();
    let root = WorkspaceRoot::new("/work").expect("workspace root");
    let ids = ImageIdCounter::starting_at(3);
    let tracer = Tracer::disabled();
    let mut runtime = Runtime::new();
    runtime.editor_mut().insert(&tracer, "typed.png", PickerPolicy::Clear);

    let PrepareSubmissionOutcome::Prepared(prepared) = futures_executor::block_on(prepare_submission(
        &reader,
        &admission,
        prepare_request("typed.png", &pastes, &[], &root, ids.peek().unwrap()),
    ))
    .expect("a withheld image still prepares the turn");

    assert_eq!(prepared.text, "typed.png");
    assert!(prepared.images.is_empty());
    assert_eq!(ids.peek(), Some(3));
    assert_eq!(runtime.editor().composer().text(), "typed.png");
    assert!(admission.captured.lock().unwrap().is_empty());
    assert_eq!(admission.said.lock().unwrap().len(), 1);
}

#[test]
fn queue_rejection_discards_captured_inline_snapshots_without_committing_draft() {
    let reader = image_reader();
    let admission = Admission::default();
    let pastes = PastedBlocks::new();
    let root = WorkspaceRoot::new("/work").expect("workspace root");
    let PrepareSubmissionOutcome::Prepared(prepared) = futures_executor::block_on(prepare_submission(
        &reader,
        &admission,
        prepare_request("typed.png", &pastes, &[], &root, 6),
    ))
    .expect("preparation succeeds");
    let mut handler = PreparedHandler {
        credential: CredentialPreflight::Ready,
        admission: PromptAdmission::Rejected,
        transition: None,
    };
    let mut runtime = Runtime::new();
    let tracer = Tracer::disabled();
    runtime.editor_mut().insert(&tracer, "typed.png", PickerPolicy::Clear);
    let mut pending = Vec::new();
    let mut ids = ImageIdCounter::starting_at(6);

    let outcome = futures_executor::block_on(admit_prepared_submission(
        &mut handler,
        &admission,
        &mut runtime,
        &mut pending,
        &mut ids,
        &tracer,
        10,
        *prepared,
        false,
        false,
    ))
    .expect("queue rejection is an outcome");

    assert_eq!(outcome, SubmitOutcome::PromptRejected);
    assert_eq!(*admission.discarded.lock().unwrap(), [6]);
    assert_eq!(ids.peek(), Some(6));
    assert_eq!(runtime.editor().composer().text(), "typed.png");
    assert!(handler.transition.is_none());
}

#[test]
fn pending_submission_phase_methods_keep_hold_ownership_explicit() {
    let skill = SkillToken::new(
        Span::new(4, 11).expect("forward span"),
        "review",
        "/tmp/review/SKILL.md",
        None,
    );
    let draft = build_pending_prompt_draft(TurnId::new(41), "use $review", &[], &[skill]).expect("valid turn id");
    let mut pending = PendingSubmission::new(draft);

    assert_eq!(pending.phase(), PendingPhase::AwaitingFrame);
    assert!(pending.owns_turn_start_hold());
    assert_eq!(pending.mark_adopted(), Err(PendingPhaseError::InvalidPendingPhase));

    assert!(pending.mark_frame_committed());
    assert_eq!(pending.phase(), PendingPhase::AwaitingAdoption);
    assert!(pending.owns_turn_start_hold());
    assert!(!pending.mark_frame_committed());

    pending.mark_adopted().expect("adoption succeeds");
    assert_eq!(pending.phase(), PendingPhase::Adopted);
    assert!(pending.owns_turn_start_hold());
    assert_eq!(pending.mark_adopted(), Err(PendingPhaseError::InvalidPendingPhase));

    assert!(pending.mark_queued());
    assert_eq!(pending.phase(), PendingPhase::Queued);
    assert!(!pending.owns_turn_start_hold());
    assert!(!pending.mark_queued());
    assert_eq!(pending.draft.turn_id, TurnId::new(41));
    assert_eq!(pending.draft.prompt, "use $review");
    assert_eq!(pending.draft.skill_display_spans.len(), 1);
}

#[test]
fn pending_draft_construction_duplicates_prompt_images_and_skill_spans() {
    let images = [attachment(5)];
    let skill = SkillToken::new(
        Span::new(6, 13).expect("forward span"),
        "review",
        "/tmp/review/SKILL.md",
        None,
    );
    let draft = build_pending_prompt_draft(TurnId::new(77), "hello $review", &images, &[skill]).expect("valid turn id");

    assert_eq!(draft.turn_id, TurnId::new(77));
    assert_eq!(draft.prompt, "hello $review");
    assert_eq!(draft.images.len(), 1);
    assert_eq!(draft.images[0].id, 5);
    assert_eq!(draft.skill_display_spans.len(), 1);
    assert_eq!(draft.skill_display_spans[0].name, "review");
    assert_eq!(draft.skill_display_spans[0].path, PathBuf::from("/tmp/review/SKILL.md"));
}

#[test]
fn pending_draft_construction_rejects_a_zero_turn_id() {
    assert_eq!(
        build_pending_prompt_draft(TurnId::new(0), "hello", &[], &[]),
        Err(BuildPendingPromptDraftError)
    );
}

#[test]
fn render_transition_matches_idle_active_and_completed_tail_rules() {
    assert_eq!(
        submitted_prompt_transition(false, false),
        SubmittedPromptTransition {
            begin_deferred_frame: true,
            request_footer: false,
        }
    );
    assert_eq!(
        submitted_prompt_transition(true, false),
        SubmittedPromptTransition {
            begin_deferred_frame: false,
            request_footer: true,
        }
    );
    assert_eq!(
        submitted_prompt_transition(true, true),
        SubmittedPromptTransition {
            begin_deferred_frame: true,
            request_footer: true,
        }
    );
}
