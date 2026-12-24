use std::sync::Arc;

use futures_executor::block_on;
use serde_json::json;
use trogonai_harness_host::CancelToken;
use trogonai_harness_host::memory::MemoryFileSystem;
use trogonai_harness_permissions::mutation::FileTargetPreparer;
use trogonai_harness_tooling::mutation_call::prepare_file_mutation_call;
use trogonai_harness_types::id::ToolCallId;
use trogonai_harness_workspace::WorkspaceRoot;

use super::*;
use crate::tool_preparation::tests::{call, candidate, configured, registry, tool, workspace};
use crate::tool_preparation::{ApplicableTarget, NoClassification, TerminalKind};

/// What a turn says when it is asked about a call.
struct Says {
    validation: Result<ToolCallValidation, ToolInquiryFailedError>,
    availability: Result<Option<String>, ToolInquiryFailedError>,
}

impl Says {
    fn validating(validation: Result<ToolCallValidation, ToolInquiryFailedError>) -> Self {
        Self {
            validation,
            availability: Ok(None),
        }
    }

    fn about_availability(availability: Result<Option<String>, ToolInquiryFailedError>) -> Self {
        Self {
            validation: Ok(ToolCallValidation::Valid),
            availability,
        }
    }
}

#[async_trait(?Send)]
impl ToolCallValidator for Says {
    async fn validate(&self, _call: &ToolCall) -> Result<ToolCallValidation, ToolInquiryFailedError> {
        self.validation.clone()
    }
}

#[async_trait(?Send)]
impl ToolAvailability for Says {
    async fn unavailable(&self, _call: &ToolCall) -> Result<Option<String>, ToolInquiryFailedError> {
        self.availability.clone()
    }
}

fn asking(says: &Says) -> RuntimeClassifier<'_> {
    RuntimeClassifier::new(Some(says), Some(says))
}

fn reading() -> ToolCall {
    call("read_file", &json!({ "path": "/w/note.txt" }))
}

fn writing() -> ToolCall {
    call("write_file", &json!({ "path": "/w/note.txt", "content": "after" }))
}

fn prepared_write(files: &MemoryFileSystem) -> PreparedFileMutationCall {
    let registry = registry();
    let preparer = FileTargetPreparer::new(Arc::new(files.clone()));
    let root = WorkspaceRoot::new("/w").expect("an absolute root");
    block_on(prepare_file_mutation_call(&registry, &preparer, &root, &writing()))
        .expect("the call is a change to a file in the workspace")
}

#[test]
fn a_turn_with_nobody_to_ask_classifies_nothing() {
    let classifier = RuntimeClassifier::new(None, None);
    let call = reading();
    assert_eq!(block_on(classifier.validation(&call)).expect("nobody was asked"), None);
    assert_eq!(
        block_on(classifier.availability(&call)).expect("nobody was asked"),
        None
    );
    assert!(!block_on(classifier.deferred_dynamic(&call)).expect("nobody was asked"));
}

#[test]
fn a_call_whose_arguments_describe_nothing_is_over() {
    let says = Says::validating(Ok(ToolCallValidation::Failure("path is required".to_owned())));
    assert_eq!(
        block_on(asking(&says).validation(&reading())).expect("the turn answered"),
        Some(CallbackTerminal::failed("path is required"))
    );
}

#[test]
fn a_call_whose_arguments_describe_something_is_not_over() {
    let says = Says::validating(Ok(ToolCallValidation::Valid));
    assert_eq!(
        block_on(asking(&says).validation(&reading())).expect("the turn answered"),
        None
    );
}

#[test]
fn a_call_the_provider_already_ran_is_not_asked_about() {
    let says = Says::validating(Ok(ToolCallValidation::Failure("nothing".to_owned())));
    let call = ToolCall::provider_executed(
        ToolCallId::new("c1").expect("a static call id"),
        tool("web_search"),
        "{}".to_owned(),
        "found".to_owned(),
    );
    assert_eq!(
        block_on(asking(&says).validation(&call)).expect("nobody was asked"),
        None
    );
    assert_eq!(
        block_on(asking(&says).availability(&call)).expect("nobody was asked"),
        None
    );
}

#[test]
fn a_tool_that_cannot_run_here_is_over() {
    let says = Says::about_availability(Ok(Some("ripgrep is not installed".to_owned())));
    assert_eq!(
        block_on(asking(&says).availability(&reading())).expect("the turn answered"),
        Some(CallbackTerminal::failed("ripgrep is not installed"))
    );
}

#[test]
fn a_tool_that_can_run_here_is_not_over() {
    let says = Says::about_availability(Ok(None));
    assert_eq!(
        block_on(asking(&says).availability(&reading())).expect("the turn answered"),
        None
    );
}

#[test]
fn a_turn_that_cannot_answer_stops_the_classification() {
    let says = Says {
        validation: Err(ToolInquiryFailedError::new("the runtime is gone")),
        availability: Err(ToolInquiryFailedError::new("the runtime is gone")),
    };
    let call = reading();
    assert!(block_on(asking(&says).validation(&call)).is_err());
    assert!(block_on(asking(&says).availability(&call)).is_err());
    assert!(block_on(asking(&says).deferred_dynamic(&call)).is_err());
}

#[test]
fn a_name_the_turn_would_take_is_a_deferred_candidate() {
    for validation in [
        ToolCallValidation::Valid,
        ToolCallValidation::Failure("wrong arguments".to_owned()),
    ] {
        let says = Says::validating(Ok(validation));
        assert!(
            block_on(asking(&says).deferred_dynamic(&reading())).expect("the turn answered"),
            "a name the turn takes at all is a call it would try"
        );
    }
}

#[test]
fn a_name_the_turn_does_not_know_is_not_a_candidate() {
    let says = Says::validating(Ok(ToolCallValidation::NotRegistered));
    assert!(!block_on(asking(&says).deferred_dynamic(&reading())).expect("the turn answered"));
}

#[test]
fn a_terminal_that_worded_itself_is_read_as_it_worded_itself() {
    let terminal = Terminal {
        kind: TerminalKind::StopPolicy,
        model_output: Some("the turn was already over".to_owned()),
        status: ToolStatus::Failure,
    };
    assert_eq!(
        prepared_terminal_model_output(&reading(), &terminal),
        "the turn was already over"
    );
}

#[test]
fn a_name_nothing_answers_to_is_worded_here() {
    let terminal = Terminal {
        kind: TerminalKind::Unsupported,
        model_output: None,
        status: ToolStatus::Failure,
    };
    let call = call("no_such_tool", &json!({}));
    assert_eq!(
        prepared_terminal_model_output(&call, &terminal),
        "Unsupported tool: no_such_tool"
    );
}

#[test]
fn a_candidate_that_settled_its_own_entries_is_complete() {
    for kind in [
        CandidateKind::Registered,
        CandidateKind::AdvertisedDynamic,
        CandidateKind::DeferredDynamic,
    ] {
        assert!(candidate_classification_complete(&Candidate::of(kind)));
    }
}

#[test]
fn a_candidate_that_could_not_is_left_to_the_turn() {
    assert!(!candidate_classification_complete(&Candidate::of(
        CandidateKind::LegacyTargetResolution
    )));
}

#[test]
fn a_prepared_change_about_the_entry_the_call_names_matches() {
    let files = workspace();
    let preparation = Preparation::Candidate(candidate(&reading()));
    assert!(file_mutation_target_matches(
        Some(&preparation),
        &prepared_write(&files)
    ));
}

#[test]
fn a_prepared_change_about_another_entry_does_not_match() {
    let files = workspace();
    let elsewhere = call("read_file", &json!({ "path": "/w/src/lib.rs" }));
    let preparation = Preparation::Candidate(candidate(&elsewhere));
    assert!(!file_mutation_target_matches(
        Some(&preparation),
        &prepared_write(&files)
    ));
}

#[test]
fn a_candidate_naming_no_entry_matches_no_prepared_change() {
    let files = workspace();
    let preparation = Preparation::Candidate(Candidate::of(CandidateKind::Registered));
    assert!(!file_mutation_target_matches(
        Some(&preparation),
        &prepared_write(&files)
    ));
}

#[test]
fn a_candidate_naming_a_directory_matches_no_prepared_change() {
    let files = workspace();
    let preparation = Preparation::Candidate(Candidate {
        kind: CandidateKind::Registered,
        applicable_targets: vec![ApplicableTarget {
            path: "/w/note.txt".to_owned(),
            kind: TargetEntryKind::Directory,
        }],
    });
    assert!(!file_mutation_target_matches(
        Some(&preparation),
        &prepared_write(&files)
    ));
}

#[test]
fn a_call_that_is_already_over_matches_no_prepared_change() {
    let files = workspace();
    let preparation = Preparation::Terminal(Terminal {
        kind: TerminalKind::Unsupported,
        model_output: None,
        status: ToolStatus::Failure,
    });
    assert!(!file_mutation_target_matches(
        Some(&preparation),
        &prepared_write(&files)
    ));
    assert!(!file_mutation_target_matches(None, &prepared_write(&files)));
}

#[test]
fn a_call_nothing_classified_is_fresh() {
    let call = reading();
    let cancel = CancelToken::new();
    let fresh = configured(&workspace(), &[], &NoClassification, &cancel, |config| {
        block_on(preparation_targets_fresh(&call, None, config))
    });
    assert!(fresh);
}

#[test]
fn a_call_that_is_already_over_is_fresh() {
    let call = reading();
    let preparation = Preparation::Terminal(Terminal {
        kind: TerminalKind::StopPolicy,
        model_output: Some("stopped".to_owned()),
        status: ToolStatus::Failure,
    });
    let cancel = CancelToken::new();
    let fresh = configured(&workspace(), &[], &NoClassification, &cancel, |config| {
        block_on(preparation_targets_fresh(&call, Some(&preparation), config))
    });
    assert!(fresh);
}

#[test]
fn a_candidate_whose_entry_is_still_there_is_fresh() {
    let call = reading();
    let preparation = Preparation::Candidate(candidate(&call));
    let cancel = CancelToken::new();
    let fresh = configured(&workspace(), &[], &NoClassification, &cancel, |config| {
        block_on(preparation_targets_fresh(&call, Some(&preparation), config))
    });
    assert!(fresh);
}

#[test]
fn a_candidate_whose_entry_moved_under_the_turn_is_not_fresh() {
    let call = call("open_file", &json!({ "path": "/w/note.txt" }));
    let preparation = Preparation::Candidate(candidate(&call));
    let moved = MemoryFileSystem::new().with_directory("/w/note.txt");
    let cancel = CancelToken::new();
    let fresh = configured(&moved, &[], &NoClassification, &cancel, |config| {
        block_on(preparation_targets_fresh(&call, Some(&preparation), config))
    });
    assert!(!fresh, "the entry the context was gathered for is gone");
}

#[test]
fn a_batch_is_fresh_when_every_call_in_it_is() {
    let calls = vec![reading(), call("read_file", &json!({ "path": "/w/src/lib.rs" }))];
    let cancel = CancelToken::new();
    let fresh = configured(&workspace(), &[], &NoClassification, &cancel, |config| {
        let mut prepared = PreparedCalls::of(calls.len());
        for (index, one) in calls.iter().enumerate() {
            block_on(prepared.prepare(index, one, config)).expect("the call is classified");
        }
        block_on(batch_targets_fresh(&calls, &prepared, 0, config))
    });
    assert!(fresh);
}

#[test]
fn a_batch_is_not_fresh_when_one_call_in_it_is_not() {
    let calls = vec![reading(), call("open_file", &json!({ "path": "/w/src/lib.rs" }))];
    let cancel = CancelToken::new();
    let prepared = configured(&workspace(), &[], &NoClassification, &cancel, |config| {
        let mut prepared = PreparedCalls::of(calls.len());
        for (index, one) in calls.iter().enumerate() {
            block_on(prepared.prepare(index, one, config)).expect("the call is classified");
        }
        prepared
    });
    let moved = MemoryFileSystem::new()
        .with_file("/w/note.txt", "before")
        .with_directory("/w/src/lib.rs")
        .with_file("/w/src/lib.rs/inner", "");
    let fresh = configured(&moved, &[], &NoClassification, &cancel, |config| {
        block_on(batch_targets_fresh(&calls, &prepared, 0, config))
    });
    assert!(!fresh);
}

fn over(kind: TerminalKind, status: ToolStatus, output: Option<&str>) -> Preparation {
    Preparation::Terminal(Terminal {
        kind,
        model_output: output.map(str::to_owned),
        status,
    })
}

#[test]
fn a_call_nothing_classified_is_still_owed_every_question() {
    let outcome = ClassifiedOutcome::of(&call("read_file", &json!({})), None);

    assert!(matches!(outcome, ClassifiedOutcome::RunsAfterAsking));
}

#[test]
fn a_candidate_that_settled_its_own_entries_is_not_asked_twice() {
    let prepared = Preparation::Candidate(Candidate::of(CandidateKind::Registered));

    let outcome = ClassifiedOutcome::of(&call("read_file", &json!({})), Some(&prepared));

    assert!(matches!(outcome, ClassifiedOutcome::RunsUnasked));
}

#[test]
fn a_candidate_that_could_not_settle_its_entries_is_asked_the_old_way() {
    let prepared = Preparation::Candidate(Candidate::of(CandidateKind::LegacyTargetResolution));

    let outcome = ClassifiedOutcome::of(&call("read_file", &json!({})), Some(&prepared));

    assert!(matches!(outcome, ClassifiedOutcome::RunsAfterAsking));
}

#[test]
fn a_call_its_classification_already_ended_carries_that_ending() {
    let prepared = over(
        TerminalKind::ValidationFailure,
        ToolStatus::Failure,
        Some("path is required"),
    );

    let ClassifiedOutcome::Over(result) = ClassifiedOutcome::of(&call("read_file", &json!({})), Some(&prepared)) else {
        panic!("a call that is already over");
    };
    assert_eq!(result.model_output, "path is required");
    assert_eq!(result.status, ToolExecutionStatus::Failure);
}

#[test]
fn a_call_that_was_skipped_ended_by_succeeding() {
    let prepared = over(TerminalKind::IdempotentSkip, ToolStatus::Success, Some("already done"));

    let ClassifiedOutcome::Over(result) = ClassifiedOutcome::of(&call("read_file", &json!({})), Some(&prepared)) else {
        panic!("a call that is already over");
    };
    assert_eq!(result.status, ToolExecutionStatus::Success);
}

#[test]
fn a_call_nothing_answers_to_is_named_in_what_the_model_is_told() {
    let prepared = over(TerminalKind::Unsupported, ToolStatus::Failure, None);

    let ClassifiedOutcome::Over(result) = ClassifiedOutcome::of(&call("nonesuch", &json!({})), Some(&prepared)) else {
        panic!("a call that is already over");
    };
    assert_eq!(result.model_output, "Unsupported tool: nonesuch");
}
