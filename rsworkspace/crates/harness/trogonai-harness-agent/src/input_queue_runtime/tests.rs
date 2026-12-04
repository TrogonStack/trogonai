use trogonai_harness_contracts::permission::PermissionMode;
use trogonai_harness_images::{NoSnapshots, image_placeholder};
use trogonai_harness_input::{PasteId, PastedBlock};
use trogonai_harness_types::config::CredentialSource;
use trogonai_harness_types::gateway::Credential;
use trogonai_harness_types::{ModelId, Span};

use super::*;
use crate::prompt_queue::{PermissionSnapshot, PromptRoute, QueuedPrompt};

fn tracer() -> Tracer {
    Tracer::disabled()
}

fn route() -> PromptRoute {
    PromptRoute {
        model: ModelId::new("anthropic/claude-opus-5").expect("a well-formed model identifier"),
        authorization: Credential::new("secret").expect("a non-empty credential").into(),
        credential_source: None::<CredentialSource>,
    }
}

fn prompt(text: &str) -> QueuedPrompt {
    QueuedPrompt::new(
        text,
        route(),
        PermissionSnapshot {
            mode: PermissionMode::Auto,
        },
    )
}

fn enqueue(worker: &mut WorkerRuntime, text: &str, tracer: &Tracer) {
    worker
        .enqueue_prompt(prompt(text), tracer)
        .expect("an open worker accepts a prompt");
}

fn open_two() -> (
    InputQueueRuntime,
    WorkerRuntime,
    InputRuntime,
    Vec<ImageAttachment>,
    Tracer,
) {
    let tracer = tracer();
    let mut worker = WorkerRuntime::new();
    enqueue(&mut worker, "first queued", &tracer);
    enqueue(&mut worker, "second queued", &tracer);
    (
        InputQueueRuntime::new(),
        worker,
        InputRuntime::new(),
        Vec::new(),
        tracer,
    )
}

#[test]
fn review_navigates_newest_to_oldest_and_stays_paused_when_hidden() {
    let (mut review, mut worker, mut input, mut images, tracer) = open_two();

    assert!(
        review
            .route_vertical(
                QueueDirection::Older,
                &mut worker,
                &mut input,
                &mut images,
                &NoSnapshots,
                &tracer,
            )
            .expect("the queue opens")
    );
    assert_eq!(input.editor().composer().text(), "second queued");
    assert_eq!(worker.queue_review_reason(), Some(QueueReviewReason::Manual));

    assert!(
        review
            .route_vertical(
                QueueDirection::Older,
                &mut worker,
                &mut input,
                &mut images,
                &NoSnapshots,
                &tracer,
            )
            .expect("the older card loads")
    );
    assert_eq!(input.editor().composer().text(), "first queued");
    assert!(
        review
            .route_vertical(
                QueueDirection::Newer,
                &mut worker,
                &mut input,
                &mut images,
                &NoSnapshots,
                &tracer,
            )
            .expect("the newer card loads")
    );
    assert_eq!(input.editor().composer().text(), "second queued");
    assert!(
        review
            .route_vertical(
                QueueDirection::Newer,
                &mut worker,
                &mut input,
                &mut images,
                &NoSnapshots,
                &tracer,
            )
            .expect("moving past newest hides it")
    );
    assert!(input.editor().composer().text().is_empty());
    assert!(review.state().active());
    assert!(worker.queue_review_reason().is_some());
}

#[test]
fn one_confirmation_commits_edits_stashed_across_multiple_prompts() {
    let (mut review, mut worker, mut input, mut images, tracer) = open_two();
    review
        .route_vertical(
            QueueDirection::Older,
            &mut worker,
            &mut input,
            &mut images,
            &NoSnapshots,
            &tracer,
        )
        .expect("the review opens");
    input.editor_mut().composer_mut().set_text("second queued edited");
    review.mark_visible_selection_dirty();
    review
        .route_vertical(
            QueueDirection::Older,
            &mut worker,
            &mut input,
            &mut images,
            &NoSnapshots,
            &tracer,
        )
        .expect("the edit is stashed");

    let admission = review
        .prompt_admission(
            &mut worker,
            SubmittedReview {
                input: "first queued edited",
                pasted_blocks: &PastedBlocks::new(),
                image_tokens: &[],
                skill_tokens: &[],
            },
            &images,
            &NoSnapshots,
            &tracer,
        )
        .expect("both edits still name queued prompts");
    assert_eq!(admission, PromptAdmission::Replaced);
    let drafts = worker.queued_prompt_drafts();
    assert_eq!(drafts[0].prompt, "first queued edited");
    assert_eq!(drafts[1].prompt, "second queued edited");
    assert!(!review.state().active());
    assert!(worker.queue_review_reason().is_none());
}

#[test]
fn compact_paste_is_restored_and_expanded_only_for_execution() {
    let tracer = tracer();
    let mut worker = WorkerRuntime::new();
    let backing = "x".repeat(trogonai_harness_input::LARGE_PASTE_CHARACTER_THRESHOLD + 1);
    let placeholder = "[Pasted text #4, 1 line]";
    let compact = format!("before {placeholder} after");
    let span = Span::new("before ".len(), "before ".len() + placeholder.len()).expect("a forward span");
    let block = PastedBlock::new(PasteId::new(4), &backing, span);
    let mut queued = prompt(&format!("before {backing} after"));
    queued.review_draft = Some(QueueReviewDraft {
        input: compact.clone(),
        pasted_blocks: vec![block],
        ..QueueReviewDraft::default()
    });
    worker
        .enqueue_prompt(queued, &tracer)
        .expect("the worker accepts the prompt");
    let mut review = InputQueueRuntime::new();
    let mut input = InputRuntime::new();
    let mut images = Vec::new();

    review
        .route_vertical(
            QueueDirection::Older,
            &mut worker,
            &mut input,
            &mut images,
            &NoSnapshots,
            &tracer,
        )
        .expect("the review opens");
    assert_eq!(input.editor().composer().text(), compact);
    let edited = format!("{compact} edited");
    let pastes = input.editor().entities().pastes().clone();
    review
        .prompt_admission(
            &mut worker,
            SubmittedReview {
                input: &edited,
                pasted_blocks: &pastes,
                image_tokens: &[],
                skill_tokens: &[],
            },
            &[],
            &NoSnapshots,
            &tracer,
        )
        .expect("the edit commits");

    let draft = worker.queued_prompt_drafts().remove(0);
    assert_eq!(draft.prompt, format!("before {backing} after edited"));
    assert_eq!(draft.review_draft.expect("the compact form remains").input, edited);
}

#[test]
fn opening_reconstructs_only_unambiguous_image_tokens_in_appearance_order() {
    let tracer = tracer();
    let mut worker = WorkerRuntime::new();
    let mut queued = prompt("[Image #2] [Image #1] [Image #2]");
    queued.images = vec![
        ImageAttachment {
            id: 2,
            path: "/tmp/two.png".to_owned(),
            media_type: "image/png".to_owned(),
            snapshot_path: None,
            snapshot_sha256: None,
        },
        ImageAttachment {
            id: 1,
            path: "/tmp/one.png".to_owned(),
            media_type: "image/png".to_owned(),
            snapshot_path: None,
            snapshot_sha256: None,
        },
    ];
    worker
        .enqueue_prompt(queued, &tracer)
        .expect("the worker accepts the prompt");
    let mut review = InputQueueRuntime::new();
    let mut input = InputRuntime::new();
    let mut images = Vec::new();

    assert!(
        review
            .request_cancel_and_open(&mut worker, &mut input, &mut images, &NoSnapshots, &tracer,)
            .expect("the review opens")
    );
    assert_eq!(images.iter().map(|image| image.id).collect::<Vec<_>>(), [2, 1]);
    assert_eq!(input.editor().entities().images().len(), 1);
    assert_eq!(input.editor().entities().images()[0].id, ImageId::new(1));
}

#[test]
fn post_cancel_review_restores_the_newest_prompts_skill_provenance() {
    let tracer = tracer();
    let mut worker = WorkerRuntime::new();
    let mut queued = prompt("second $review");
    queued.skill_display_spans.push(SkillDisplaySpan::new(
        Span::new("second ".len(), "second $review".len()).expect("a forward span"),
        SkillBinding::new(
            trogonai_harness_skills::SkillName::new("review").expect("a valid skill name"),
            "/tmp/review-skill",
        ),
    ));
    worker
        .enqueue_prompt(queued, &tracer)
        .expect("the worker accepts the prompt");
    let mut review = InputQueueRuntime::new();
    let mut input = InputRuntime::new();
    let mut images = Vec::new();

    assert!(
        review
            .request_cancel_and_open(&mut worker, &mut input, &mut images, &NoSnapshots, &tracer,)
            .expect("the review opens")
    );
    let token = &input.editor().entities().skills()[0];
    assert_eq!(token.name(), "review");
    assert_eq!(token.path(), std::path::Path::new("/tmp/review-skill"));
    assert_eq!(token.span().start(), "second ".len());
    assert_eq!(token.span().end(), "second $review".len());
}

#[test]
fn a_new_prompt_after_a_hidden_review_keeps_fifo_order_and_resumes() {
    let (mut review, mut worker, mut input, mut images, tracer) = open_two();
    review
        .route_vertical(
            QueueDirection::Older,
            &mut worker,
            &mut input,
            &mut images,
            &NoSnapshots,
            &tracer,
        )
        .expect("the review opens");
    review
        .hide_visible_draft(&mut input, &mut images, &NoSnapshots, &tracer)
        .expect("the card hides");
    enqueue(&mut worker, "new queued", &tracer);
    review.resume_after_new_prompt(&mut worker, &tracer);

    let drafts = worker.queued_prompt_drafts();
    assert_eq!(
        drafts.iter().map(|draft| draft.prompt.as_str()).collect::<Vec<_>>(),
        ["first queued", "second queued", "new queued"]
    );
    assert!(!review.state().active());
    assert!(worker.queue_review_reason().is_none());
}

#[test]
fn empty_submit_resumes_a_hidden_review_without_changing_prompts() {
    let (mut review, mut worker, mut input, mut images, tracer) = open_two();
    review
        .route_vertical(
            QueueDirection::Older,
            &mut worker,
            &mut input,
            &mut images,
            &NoSnapshots,
            &tracer,
        )
        .expect("the review opens");
    review
        .hide_visible_draft(&mut input, &mut images, &NoSnapshots, &tracer)
        .expect("the card hides");
    assert!(
        review
            .submit_paused_queue_unchanged(&mut worker, &mut input, &mut images, &NoSnapshots, &tracer,)
            .expect("unchanged drafts still exist")
    );
    assert_eq!(worker.queued_prompt_count(), 2);
    assert!(worker.queue_review_reason().is_none());
}

#[test]
fn deleting_empty_visible_cards_keeps_review_paused_until_the_last_one() {
    let (mut review, mut worker, mut input, mut images, tracer) = open_two();
    review
        .route_vertical(
            QueueDirection::Older,
            &mut worker,
            &mut input,
            &mut images,
            &NoSnapshots,
            &tracer,
        )
        .expect("the review opens");
    input.resetting().clear_current(&tracer);
    assert!(
        review
            .delete_empty_visible_draft(&mut worker, &mut input, &mut images, &NoSnapshots, &tracer,)
            .expect("the selected prompt exists")
    );
    assert_eq!(input.editor().composer().text(), "first queued");
    assert_eq!(worker.queued_prompt_count(), 1);
    assert!(worker.queue_review_reason().is_some());

    input.resetting().clear_current(&tracer);
    assert!(
        review
            .delete_empty_visible_draft(&mut worker, &mut input, &mut images, &NoSnapshots, &tracer,)
            .expect("the last selected prompt exists")
    );
    assert_eq!(worker.queued_prompt_count(), 0);
    assert!(!review.state().active());
    assert!(worker.queue_review_reason().is_none());
}

#[test]
fn hidden_post_cancel_review_can_discard_every_prompt() {
    let (mut review, mut worker, mut input, mut images, tracer) = open_two();
    assert!(
        review
            .pause_and_open_after_modal_cancel(&mut worker, &mut input, &mut images, &NoSnapshots, &tracer,)
            .expect("the review opens")
    );
    review
        .hide_visible_draft(&mut input, &mut images, &NoSnapshots, &tracer)
        .expect("the card hides");
    assert!(review.post_cancel_all_available(&input, &images));
    assert!(review.cancel_all_hidden_post_cancel_queued(&mut worker, &mut input, &mut images, &NoSnapshots, &tracer,));
    assert_eq!(worker.queued_prompt_count(), 0);
    assert!(!review.state().active());
}

#[test]
fn image_token_provenance_survives_a_direct_commit() {
    let tracer = tracer();
    let mut worker = WorkerRuntime::new();
    let placeholder = image_placeholder(7);
    let mut queued = prompt(&format!("inspect {placeholder}"));
    queued.images.push(ImageAttachment {
        id: 7,
        path: "/tmp/seven.png".to_owned(),
        media_type: "image/png".to_owned(),
        snapshot_path: None,
        snapshot_sha256: None,
    });
    queued.authorized_image_catalog =
        trogonai_harness_images::ImageCatalog::collect(&[], &queued.images).expect("one valid image");
    worker
        .enqueue_prompt(queued, &tracer)
        .expect("the worker accepts the prompt");
    let mut review = InputQueueRuntime::new();
    let mut input = InputRuntime::new();
    let mut images = Vec::new();
    review
        .route_vertical(
            QueueDirection::Older,
            &mut worker,
            &mut input,
            &mut images,
            &NoSnapshots,
            &tracer,
        )
        .expect("the review opens");
    let tokens = input.editor().entities().images().to_vec();
    review
        .prompt_admission(
            &mut worker,
            SubmittedReview {
                input: input.editor().composer().text(),
                pasted_blocks: input.editor().entities().pastes(),
                image_tokens: &tokens,
                skill_tokens: input.editor().entities().skills(),
            },
            &images,
            &NoSnapshots,
            &tracer,
        )
        .expect("the draft commits");

    let token = worker.queued_prompt_drafts()[0]
        .review_draft
        .as_ref()
        .expect("the visual draft remains")
        .image_tokens[0];
    assert_eq!(token.id, ImageId::new(7));
    assert_eq!(token.span.start(), "inspect ".len());
    assert_eq!(token.span.end(), format!("inspect {placeholder}").len());
}
