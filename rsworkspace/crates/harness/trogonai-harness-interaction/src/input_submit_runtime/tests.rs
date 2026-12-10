use trogonai_harness_commands::SLASH_REGISTRY;
use trogonai_harness_input::PasteId;
use trogonai_harness_types::{ImageId, Span, TurnId};

use super::*;
use trogonai_harness_input::PastedBlock;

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
