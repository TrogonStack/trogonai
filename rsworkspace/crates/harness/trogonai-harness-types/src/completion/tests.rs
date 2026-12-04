use super::*;
use crate::{ToolCallId, ToolName};

fn local(id: &str) -> ToolCall {
    ToolCall::local(
        ToolCallId::new(id).unwrap(),
        ToolName::new("read_file").unwrap(),
        "{\"path\":\"a\"}".to_string(),
    )
}

fn provider_executed(id: &str) -> ToolCall {
    ToolCall::provider_executed(
        ToolCallId::new(id).unwrap(),
        ToolName::new("web_search").unwrap(),
        "{}".to_string(),
        "{\"results\":[]}".to_string(),
    )
}

fn completion(finish_reason: Option<FinishReason>, tool_calls: Vec<ToolCall>) -> ProviderCompletion {
    ProviderCompletion {
        finish_reason,
        tool_calls,
        ..ProviderCompletion::default()
    }
}

#[test]
fn an_identity_no_record_could_hold_is_refused_before_its_arguments_are_read() {
    let oversized = "n".repeat(MAX_CONVERSATION_IDENTITY_BYTES + 1);
    let cases = [
        (
            ToolCall::local(
                ToolCallId::new(&oversized).expect("a non-empty id"),
                ToolName::new("read_file").expect("a non-empty name"),
                "{".to_owned(),
            ),
            IdentityField::Id,
        ),
        (
            ToolCall::local(
                ToolCallId::new("r-call").expect("a non-empty id"),
                ToolName::new(&oversized).expect("a non-empty name"),
                "{".to_owned(),
            ),
            IdentityField::Name,
        ),
        (
            ToolCall::local(
                ToolCallId::new("r-call").expect("a non-empty id"),
                ToolName::new("read_file").expect("a non-empty name"),
                "{".to_owned(),
            )
            .announced_as(ToolCallId::new(&oversized).expect("a non-empty id")),
            IdentityField::ProvisionalId,
        ),
    ];

    for (call, field) in cases {
        assert_eq!(
            completion(Some(FinishReason::ToolCalls), vec![call]).tool_admission(),
            ToolAdmission::RejectedUnstorableIdentity(field)
        );
    }

    let borderline = "n".repeat(MAX_CONVERSATION_IDENTITY_BYTES);
    assert_eq!(
        completion(
            Some(FinishReason::ToolCalls),
            vec![ToolCall::local(
                ToolCallId::new(&borderline).expect("a non-empty id"),
                ToolName::new("read_file").expect("a non-empty name"),
                "{}".to_owned(),
            )]
        )
        .tool_admission(),
        ToolAdmission::Admitted
    );
}

#[test]
fn a_duplicate_id_is_reported_before_a_length_no_record_could_hold() {
    let oversized = "n".repeat(MAX_CONVERSATION_IDENTITY_BYTES + 1);
    let repeated = ToolCall::local(
        ToolCallId::new(&oversized).expect("a non-empty id"),
        ToolName::new("read_file").expect("a non-empty name"),
        "{}".to_owned(),
    );

    assert_eq!(
        completion(Some(FinishReason::ToolCalls), vec![repeated.clone(), repeated]).tool_admission(),
        ToolAdmission::RejectedDuplicateIdentity
    );
}

#[test]
fn disposition_reads_finish_reason_against_the_payload() {
    let cases = [
        (None, false, Disposition::Interrupted),
        (None, true, Disposition::Interrupted),
        (Some(FinishReason::ProviderError), false, Disposition::ProviderFailure),
        (Some(FinishReason::ProviderError), true, Disposition::ProviderFailure),
        (Some(FinishReason::ContentFilter), false, Disposition::ProviderFailure),
        (Some(FinishReason::ContentFilter), true, Disposition::ProviderFailure),
        (Some(FinishReason::Length), false, Disposition::LengthLimited),
        (Some(FinishReason::Length), true, Disposition::LengthLimited),
        (Some(FinishReason::ToolCalls), true, Disposition::Completed),
        (Some(FinishReason::ToolCalls), false, Disposition::InvalidCompletion),
        (Some(FinishReason::Stop), true, Disposition::InvalidCompletion),
        (Some(FinishReason::Other), true, Disposition::InvalidCompletion),
        (Some(FinishReason::Stop), false, Disposition::Completed),
        (Some(FinishReason::Other), false, Disposition::Completed),
    ];

    for (finish_reason, has_calls, expected) in cases {
        let calls = if has_calls { vec![local("r-call")] } else { Vec::new() };
        assert_eq!(
            completion(finish_reason, calls).disposition(),
            expected,
            "{finish_reason:?} with calls={has_calls}"
        );
    }
}

#[test]
fn a_terminal_stop_is_coherent_only_when_every_call_ran_upstream() {
    assert_eq!(
        completion(Some(FinishReason::Stop), vec![provider_executed("r-provider")]).disposition(),
        Disposition::Completed
    );
    assert_eq!(
        completion(Some(FinishReason::Stop), vec![local("r-local")]).disposition(),
        Disposition::InvalidCompletion
    );
    assert_eq!(
        completion(
            Some(FinishReason::Stop),
            vec![provider_executed("r-provider"), local("r-local")]
        )
        .disposition(),
        Disposition::InvalidCompletion,
        "one local call left to run contradicts a stop"
    );
    assert_eq!(
        completion(Some(FinishReason::Other), vec![provider_executed("r-provider")]).disposition(),
        Disposition::InvalidCompletion,
        "only stop tolerates provider-executed calls"
    );
}

#[test]
fn a_repeated_call_id_rejects_the_completion_whatever_its_provenance() {
    let cases = [
        vec![local("r-duplicate"), local("r-duplicate")],
        vec![provider_executed("r-duplicate"), provider_executed("r-duplicate")],
        vec![provider_executed("r-duplicate"), local("r-duplicate")],
    ];
    for calls in cases {
        assert_eq!(
            completion(None, calls).tool_admission(),
            ToolAdmission::RejectedDuplicateIdentity
        );
    }
    assert_eq!(
        completion(None, vec![local("r-call"), local("t-call")]).tool_admission(),
        ToolAdmission::Admitted
    );
}

#[test]
fn malformed_arguments_are_fatal_only_when_the_provider_already_ran_the_call() {
    let mut local_call = local("r-local");
    local_call.arguments_json = "{".to_string();
    assert_eq!(
        completion(None, vec![local_call]).tool_admission(),
        ToolAdmission::Admitted,
        "dispatch turns this into an error the model can correct"
    );

    let mut provider_call = provider_executed("r-provider");
    provider_call.arguments_json = "{".to_string();
    assert_eq!(
        completion(None, vec![provider_call]).tool_admission(),
        ToolAdmission::RejectedProviderArguments
    );
}

#[test]
fn a_decoder_fault_outranks_every_other_check() {
    let mut with_duplicates = completion(None, vec![local("r-duplicate"), local("r-duplicate")]);
    with_duplicates.provider_result_fault = Some(ProviderResultFault::Ambiguous);
    assert_eq!(
        with_duplicates.tool_admission(),
        ToolAdmission::RejectedProviderResult(ProviderResultFault::Ambiguous),
        "the payload could not be decoded, so nothing later is worth reporting"
    );
}

#[test]
fn dispatch_needs_a_coherent_turn_admissible_calls_and_local_work() {
    assert!(completion(Some(FinishReason::ToolCalls), vec![local("r-call")]).wants_tool_dispatch());
    assert!(
        !completion(Some(FinishReason::ToolCalls), Vec::new()).wants_tool_dispatch(),
        "a promise of calls without any is incoherent"
    );
    assert!(
        !completion(None, vec![local("r-call")]).wants_tool_dispatch(),
        "an interrupted turn is not a turn to continue"
    );
    assert!(
        !completion(Some(FinishReason::ToolCalls), vec![provider_executed("r-provider")]).wants_tool_dispatch(),
        "there is nothing left for trogonai to run"
    );
    assert!(
        !completion(
            Some(FinishReason::ToolCalls),
            vec![local("r-duplicate"), local("r-duplicate")]
        )
        .wants_tool_dispatch(),
        "inadmissible calls are not dispatched"
    );
}

#[test]
fn an_empty_completion_is_admitted_and_interrupted() {
    let empty = ProviderCompletion::default();
    assert_eq!(empty.tool_admission(), ToolAdmission::Admitted);
    assert_eq!(empty.disposition(), Disposition::Interrupted);
    assert!(!empty.all_tool_calls_provider_executed());
}

#[test]
fn a_provider_that_spoke_and_ran_everything_itself_has_ended_the_turn() {
    let mut completion = completion(Some(FinishReason::Stop), vec![provider_executed("a")]);
    completion.content = Some("here is what I found".to_owned());

    assert!(completion.is_terminal_provider_executed());
}

#[test]
fn a_provider_that_ran_everything_but_said_nothing_has_not_ended_the_turn() {
    let mut completion = completion(Some(FinishReason::Stop), vec![provider_executed("a")]);
    completion.content = Some(String::new());

    assert!(!completion.is_terminal_provider_executed());

    completion.content = None;
    assert!(!completion.is_terminal_provider_executed());
}

#[test]
fn a_provider_that_left_a_call_for_trogonai_has_not_ended_the_turn() {
    let mut completion = completion(Some(FinishReason::Stop), vec![local("a")]);
    completion.content = Some("here is what I found".to_owned());

    assert!(!completion.is_terminal_provider_executed());
}

#[test]
fn a_turn_the_provider_did_not_stop_on_has_not_ended_that_way() {
    let mut completion = completion(Some(FinishReason::ToolCalls), vec![provider_executed("a")]);
    completion.content = Some("here is what I found".to_owned());

    assert!(!completion.is_terminal_provider_executed());
}
