use super::*;
use crate::issue_form::{FormElement, FormQuestion, Input};
use std::collections::BTreeSet;
use trogon_decider::testing::TestCase;

fn channel(path: &str) -> ChannelPath {
    path.to_owned().try_into().unwrap()
}

fn form(revision: u64, name: &str) -> IssueForm {
    IssueForm {
        id: "bug".into(),
        revision,
        name: name.into(),
        description: String::new(),
        channel: channel("ops"),
        default_title: "Bug".into(),
        body: String::new(),
        labels: BTreeSet::from(["bug".to_owned()]),
        assignees: BTreeSet::new(),
        issue_type: None,
        milestone: None,
        elements: vec![FormElement::Question(FormQuestion {
            id: "steps".into(),
            label: "Steps".into(),
            description: String::new(),
            required: true,
            input: Input::Textarea,
            default: None,
        })],
    }
}

fn saved(revision: u64, name: &str) -> v1::IssueFormEvent {
    event(IssueFormEventCase::Saved(Box::new(v1::IssueFormSaved {
        form: MessageField::some(v1::IssueForm::from(&form(revision, name))),
    })))
}

fn deleted(revision: u64) -> v1::IssueFormEvent {
    event(IssueFormEventCase::Deleted(Box::new(v1::IssueFormDeleted { revision })))
}

fn imported(revision: u64, live: Option<IssueForm>, archived: Vec<IssueForm>) -> v1::IssueFormEvent {
    event(IssueFormEventCase::Imported(Box::new(v1::IssueFormImported {
        revision,
        channel: MessageField::some(channel_to_proto(&channel("ops"))),
        form: live.as_ref().map(v1::IssueForm::from).into(),
        archived: archived.iter().map(v1::IssueForm::from).collect(),
    })))
}

fn save(expected: u64, name: &str) -> SaveIssueForm {
    SaveIssueForm {
        expected,
        form: form(0, name),
    }
}

fn delete(expected: u64) -> DeleteIssueForm {
    DeleteIssueForm {
        id: "bug".into(),
        expected,
    }
}

fn import(revision: u64, live: Option<IssueForm>, archived: Vec<IssueForm>) -> ImportIssueForm {
    ImportIssueForm {
        id: "bug".into(),
        revision,
        channel: channel("ops"),
        form: live,
        archived,
    }
}

fn replay(events: &[v1::IssueFormEvent]) -> IssueFormState {
    events
        .iter()
        .try_fold(IssueFormState::default(), |state, event| state.evolve(event))
        .unwrap()
}

#[test]
fn save_creates_the_first_revision() {
    TestCase::<SaveIssueForm>::new()
        .given_no_history()
        .when(save(0, "Bug"))
        .then([saved(1, "Bug")]);
}

#[test]
fn save_edits_at_the_next_revision() {
    TestCase::<SaveIssueForm>::new()
        .given([saved(1, "Bug")])
        .when(save(1, "Bug report"))
        .then([saved(2, "Bug report")]);
}

#[test]
fn save_rejects_a_stale_revision() {
    TestCase::<SaveIssueForm>::new()
        .given([saved(1, "Bug")])
        .when(save(0, "Bug report"))
        .then_error(IssueError::RevisionConflict);
}

#[test]
fn save_keeps_the_channel_immutable() {
    let mut command = save(1, "Bug");
    command.form.channel = channel("eng");
    TestCase::<SaveIssueForm>::new()
        .given([saved(1, "Bug")])
        .when(command)
        .then_error(IssueError::Invalid("form channel is immutable"));
}

#[test]
fn save_keeps_the_channel_bound_after_delete() {
    let mut command = save(2, "Bug");
    command.form.channel = channel("eng");
    TestCase::<SaveIssueForm>::new()
        .given([saved(1, "Bug"), deleted(2)])
        .when(command)
        .then_error(IssueError::Invalid("form channel is immutable"));
}

#[test]
fn save_recreates_a_deleted_form_at_the_next_revision() {
    TestCase::<SaveIssueForm>::new()
        .given([saved(1, "Bug"), deleted(2)])
        .when(save(2, "Bug again"))
        .then([saved(3, "Bug again")]);
}

#[test]
fn save_rejects_an_invalid_form() {
    let mut command = save(0, "Bug");
    command.form.name = " ".into();
    TestCase::<SaveIssueForm>::new()
        .given_no_history()
        .when(command.clone())
        .then_error(command.form.validate().unwrap_err());
}

#[test]
fn delete_removes_the_live_form() {
    TestCase::<DeleteIssueForm>::new()
        .given([saved(1, "Bug")])
        .when(delete(1))
        .then([deleted(2)]);
}

#[test]
fn delete_rejects_a_missing_form() {
    TestCase::<DeleteIssueForm>::new()
        .given_no_history()
        .when(delete(0))
        .then_error(IssueError::Missing);
    TestCase::<DeleteIssueForm>::new()
        .given([saved(1, "Bug"), deleted(2)])
        .when(delete(2))
        .then_error(IssueError::Missing);
}

#[test]
fn delete_rejects_a_stale_revision() {
    TestCase::<DeleteIssueForm>::new()
        .given([saved(1, "Bug"), saved(2, "Bug report")])
        .when(delete(1))
        .then_error(IssueError::RevisionConflict);
}

#[test]
fn import_seeds_an_empty_stream_from_the_legacy_record() {
    TestCase::<ImportIssueForm>::new()
        .given_no_history()
        .when(import(2, Some(form(2, "Bug report")), vec![form(1, "Bug")]))
        .then([imported(2, Some(form(2, "Bug report")), vec![form(1, "Bug")])]);
}

#[test]
fn import_carries_a_deleted_legacy_record() {
    TestCase::<ImportIssueForm>::new()
        .given_no_history()
        .when(import(2, None, vec![form(1, "Bug")]))
        .then([imported(2, None, vec![form(1, "Bug")])]);
}

#[test]
fn import_is_a_no_op_once_the_stream_has_history() {
    TestCase::<ImportIssueForm>::new()
        .given([saved(1, "Bug")])
        .when(import(1, Some(form(1, "Bug")), Vec::new()))
        .then_error(IssueError::Invalid(FORM_ALREADY_IMPORTED));
}

#[test]
fn import_rejects_inconsistent_legacy_records() {
    TestCase::<ImportIssueForm>::new()
        .given_no_history()
        .when(import(2, Some(form(1, "Bug")), Vec::new()))
        .then_error(IssueError::Invalid("imported form"));
    TestCase::<ImportIssueForm>::new()
        .given_no_history()
        .when(import(1, Some(form(1, "Bug")), vec![form(1, "Bug")]))
        .then_error(IssueError::Invalid("imported form"));
}

#[test]
fn state_keeps_earlier_revisions_for_retried_submissions() {
    let state = replay(&[saved(1, "Bug"), saved(2, "Bug report"), deleted(3)]);

    assert_eq!(state.revision(), 3);
    assert_eq!(state.form(), None);
    assert_eq!(state.channel(), Some(&channel("ops")));
    assert_eq!(state.form_at(1), Some(&form(1, "Bug")));
    assert_eq!(state.form_at(2), Some(&form(2, "Bug report")));
    assert_eq!(state.form_at(3), None);
}

#[test]
fn imported_state_continues_with_normal_writes() {
    let state = replay(&[
        imported(2, Some(form(2, "Bug report")), vec![form(1, "Bug")]),
        saved(3, "Bug v3"),
    ]);

    assert_eq!(state.form(), Some(&form(3, "Bug v3")));
    assert_eq!(state.form_at(1), Some(&form(1, "Bug")));
    assert_eq!(state.form_at(2), Some(&form(2, "Bug report")));
}

#[test]
fn evolve_rejects_out_of_order_revisions() {
    assert_eq!(
        IssueFormState::default().evolve(&saved(2, "Bug")),
        Err(IssueError::Invalid("saved form revision"))
    );
    assert_eq!(
        replay(&[saved(1, "Bug")]).evolve(&imported(1, Some(form(1, "Bug")), Vec::new())),
        Err(IssueError::Invalid("imported form over existing history"))
    );
}

#[test]
fn snapshot_round_trips_the_full_state() {
    let state = replay(&[saved(1, "Bug"), saved(2, "Bug report"), deleted(3)]);

    let encoded = SnapshotPayloadEncode::encode(&state).unwrap();
    let decoded = <IssueFormState as SnapshotPayloadDecode>::decode(SnapshotPayloadData::new(&encoded)).unwrap();

    assert_eq!(decoded, state);
}
