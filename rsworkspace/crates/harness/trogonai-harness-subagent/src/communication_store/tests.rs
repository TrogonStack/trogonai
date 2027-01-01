use std::path::PathBuf;

use trogonai_harness_contracts::{CommandEnvironment, PermissionMode, ShellProfile};
use trogonai_harness_permissions::{CallTarget, PermissionRequest, PermissionRuleSet, TargetKind};
use trogonai_harness_types::ToolName;
use trogonai_harness_workspace::WorkspaceRoot;

use crate::communication::canonical::delivery_wire_bytes;
use crate::communication::{
    AdmissionGrants, ApprovalDecision, ApprovalInput, DeliveryInput, LiveAuthority, MAX_ACTIVE_WORK_NOTIFICATIONS,
    MAX_AUTHORITY_GRANT_BYTES, MAX_AUTHORITY_GRANTS, MAX_CONSUMERS, MAX_LIVE_APPROVALS, PageLimit, PollDecision,
    RegisterApproval, ToolAuthorityDecision,
};
use crate::limits::{
    MAX_ADMISSION_ITEM_BYTES, MAX_MESSAGE_BYTES, MAX_MILESTONES, MAX_NAME_BYTES, MAX_OPERATION_ID_BYTES,
};
use crate::notification::NotificationPolicyInput;
use crate::operation::OperationIdentitySource;

use super::*;

const MAX_COMMAND_BYTES: usize = 64 * 1024;

fn session(raw: &str) -> SessionId {
    SessionId::new(raw).expect("the test names a valid session")
}

fn operation(raw: &str) -> OperationId {
    OperationId::new(raw).expect("the test names a valid operation")
}

fn consumer(raw: &str) -> ConsumerId {
    ConsumerId::new(raw).expect("the test names a valid consumer")
}

fn content(raw: &str) -> DeliveryContent {
    DeliveryContent::new(raw).expect("the test writes admissible content")
}

fn projection(raw: &str) -> ApprovalProjection {
    ApprovalProjection::new(raw).expect("the test writes an admissible projection")
}

fn fingerprint(byte: u8) -> PreparedFingerprint {
    PreparedFingerprint::from_hash(ContentHash::from_bytes([byte; 32]))
}

fn revision(raw: u64) -> NonZeroU64 {
    NonZeroU64::new(raw).expect("the test names a real revision")
}

fn limit(pages: usize) -> PageLimit {
    PageLimit::new(pages).expect("the test asks for an admissible page limit")
}

fn ledger(session_id: &str) -> Ledger {
    Ledger::new(session(session_id))
}

fn message(id: &str, target: &str, at: i64, text: &str) -> DeliveryInput {
    DeliveryInput {
        id: operation(id),
        source_id: session("child"),
        target_id: session(target),
        work_id: None,
        operation_id: None,
        operation_identity_admitted: false,
        timestamp_ms: UnixMillis::new(at),
        payload: DeliveryPayload::Message(content(text)),
    }
}

fn admissible(pairs: &[(&str, &str)]) -> AdmissionGrants {
    AdmissionGrants::new(
        pairs
            .iter()
            .map(|(permission, pattern)| SessionGrant::new(*permission, *pattern))
            .collect(),
    )
    .expect("the test names an admissible grant set")
}

fn tool_subject(command: Option<&str>, grants: AdmissionGrants) -> ApprovalSubject {
    ApprovalSubject::Tool {
        work_id: operation("work"),
        command: command.map(projection),
        repository_git_programs: None,
        file: None,
        grants,
    }
}

fn file_subject(file: FileApprovalRequest, grants: AdmissionGrants) -> ApprovalSubject {
    ApprovalSubject::Tool {
        work_id: operation("work"),
        command: None,
        repository_git_programs: None,
        file: Some(file),
        grants,
    }
}

struct Ask {
    id: String,
    subject: ApprovalSubject,
    digest: u8,
    label: String,
    explanation: Option<String>,
    at: i64,
}

fn ask(id: &str, subject: ApprovalSubject, digest: u8, label: &str) -> Ask {
    Ask {
        id: id.to_owned(),
        subject,
        digest,
        label: label.to_owned(),
        explanation: None,
        at: 1,
    }
}

fn approval_input(request: Ask) -> ApprovalInput {
    ApprovalInput {
        id: operation(&request.id),
        child_id: session("child"),
        root_id: session("root"),
        subject: request.subject,
        prepared_fingerprint: fingerprint(request.digest),
        label: content(&request.label),
        explanation: request.explanation.as_deref().map(content),
        created_at_ms: UnixMillis::new(request.at),
    }
}

fn parts_of(record: &Ledger) -> LedgerParts {
    LedgerParts {
        session_id: record.session_id().clone(),
        capacity_version: record.capacity_version(),
        generation: record.generation(),
        next_sequence: record.next_sequence(),
        deliveries: record.deliveries().to_vec(),
        cursors: record.cursors().to_vec(),
        retention_targets: record.retention_targets().to_vec(),
        work_notifications: record.work_notifications().to_vec(),
        approvals: record.approvals().to_vec(),
        parent_turn_evicted_through: record.parent_turn_evicted_through(),
        authority_generation: record.authority_generation(),
        authority_grants: record.authority_grants().clone(),
        replay: record.replay(),
    }
}

fn rebuilt(record: &Ledger, change: impl FnOnce(&mut LedgerParts)) -> Ledger {
    let mut parts = parts_of(record);
    change(&mut parts);
    Ledger::from_parts(parts)
}

fn capacity_policy() -> NotificationPolicy {
    let milestones = (0..MAX_MILESTONES)
        .map(|index| {
            let mut name = String::with_capacity(MAX_NAME_BYTES);
            name.push(char::from(
                b'A' + u8::try_from(index).expect("the milestone count fits a byte"),
            ));
            for _ in 1..MAX_NAME_BYTES {
                name.push('"');
            }
            name
        })
        .collect();
    NotificationPolicy::validated(NotificationPolicyInput {
        terminal: TerminalEvents::default(),
        milestones,
        report_interval_ms: Some(1),
        report_duration_ms: None,
        stop_conditions: vec![StopCondition::Terminal],
    })
    .expect("the test writes an admissible policy")
}

fn small_capacity_policy() -> NotificationPolicy {
    NotificationPolicy::validated(NotificationPolicyInput {
        terminal: TerminalEvents::default(),
        milestones: Vec::new(),
        report_interval_ms: Some(1),
        report_duration_ms: None,
        stop_conditions: vec![StopCondition::Terminal],
    })
    .expect("the test writes an admissible policy")
}

fn capacity_grants(count: usize, item_bytes: usize) -> Vec<SessionGrant> {
    let mut grants = Vec::with_capacity(count);
    for index in 0..count {
        let mut permission = vec![b't'; item_bytes];
        let mut pattern = vec![b'p'; item_bytes];
        let low = u8::try_from(index % 26).expect("a remainder of 26 fits a byte");
        let high = u8::try_from(index / 26).expect("the grant count fits a byte");
        permission[0] = b'A' + low;
        permission[1] = b'A' + high;
        pattern[0] = b'a' + low;
        pattern[1] = b'a' + high;
        grants.push(SessionGrant::new(
            String::from_utf8(permission).expect("the test writes text"),
            String::from_utf8(pattern).expect("the test writes text"),
        ));
    }
    grants
}

fn register_capacity_approval(
    record: &mut Ledger,
    id: &str,
    grants: Vec<SessionGrant>,
) -> Result<RegisterApproval, MutationError> {
    let admitted = AdmissionGrants::new(grants).expect("the test names an admissible grant set");
    record.register_approval(approval_input(Ask {
        explanation: Some("e".repeat(256)),
        ..ask(
            id,
            tool_subject(None, admitted),
            7,
            &"l".repeat(MAX_ADMISSION_ITEM_BYTES),
        )
    }))
}

#[test]
fn communication_codec_rejects_malformed_oversized_and_unknown_version_records() {
    assert_eq!(decode(b"{").unwrap_err(), LoadError::Invalid);
    assert_eq!(
        decode(br#"{"schema_version":99,"ledger":{}}"#).unwrap_err(),
        LoadError::UnsupportedSchema(99)
    );
    let oversized = vec![b'x'; MAX_RECORD_BYTES + 1];
    assert_eq!(decode(&oversized).unwrap_err(), LoadError::TooLarge);
}

#[test]
fn communication_codec_round_trips_owned_durable_state() {
    let mut record = ledger("child");
    record
        .append_delivery(message("11111111111111111111111111111111", "parent", 1, "hello"))
        .expect("the test appends an admissible delivery");
    record
        .acknowledge_target(&consumer("human"), &session("parent"), 1)
        .expect("the test acknowledges a delivery it appended");
    let record = rebuilt(&record, |parts| parts.cursors[0].stale = true);

    let bytes = encode(&record).expect("the record fits");
    let restored = decode(bytes.as_bytes()).expect("what trogonai wrote, trogonai reads");
    assert_eq!(restored.session_id(), &session("child"));
    assert_eq!(restored.deliveries().len(), 1);
    assert_eq!(restored.cursors().len(), 1);
    assert!(restored.cursors()[0].stale);
    assert_eq!(
        restored.deliveries()[0].payload,
        DeliveryPayload::Message(content("hello"))
    );
}

#[test]
fn schema_v6_persists_near_limit_captured_command_approvals() {
    let mut raw = vec![0x01; MAX_COMMAND_BYTES];
    let last = raw.len() - 1;
    raw[0] = b'#';
    raw[last] = b'\n';
    let command = String::from_utf8(raw).expect("control bytes are text");
    let environments = [
        CommandEnvironment::Legacy,
        CommandEnvironment::Shell {
            profile: ShellProfile::Clean,
            path: PathBuf::from("/bin/zsh"),
        },
        CommandEnvironment::Shell {
            profile: ShellProfile::User,
            path: PathBuf::from("/bin/zsh"),
        },
    ];

    for environment in environments {
        let approval_command = environment.approval_command(&command);
        let identity = environment.permission_identity(&command);
        let target = format!("/tmp/workspace::{}", identity.as_str());
        let admitted = admissible(&[("bash", target.as_str())]);

        let mut record = ledger("child");
        record
            .register_approval(approval_input(ask(
                "near-limit-command",
                tool_subject(Some(&approval_command), admitted.clone()),
                11,
                "captured command",
            )))
            .expect("a near-limit captured command is approvable");
        let bytes = encode(&record).expect("the record fits");
        assert!(bytes.len() <= MAX_CANONICAL_RECORD_BYTES);
        assert!(bytes.contains("\"schema_version\":6"));
        let restored = decode(bytes.as_bytes()).expect("what trogonai wrote, trogonai reads");
        assert_eq!(
            restored.approvals()[0]
                .subject
                .command()
                .map(ApprovalProjection::as_str),
            Some(approval_command.as_str())
        );
        assert_eq!(restored.approvals()[0].subject.grants()[0].pattern.as_str(), target);

        let mut authority = ledger("root");
        assert!(authority.apply_always_grants(&admitted).expect("the grants fit"));
        let authority_bytes = encode(&authority).expect("the record fits");
        assert!(authority_bytes.len() <= MAX_CANONICAL_RECORD_BYTES);
        let restored_authority = decode(authority_bytes.as_bytes()).expect("what trogonai wrote, trogonai reads");
        assert_eq!(
            restored_authority.authority_grants().grants()[0].pattern.as_str(),
            target
        );
    }
}

fn command_subject_running(programs: Option<&str>) -> ApprovalSubject {
    ApprovalSubject::Tool {
        work_id: operation("work"),
        command: Some(projection("git fetch")),
        repository_git_programs: programs.map(projection),
        file: None,
        grants: admissible(&[("bash", "/tmp/fetch-target")]),
    }
}

#[test]
fn a_stored_command_keeps_what_the_repository_makes_git_run() {
    let programs = "git config in this repository also runs:\n  core.sshcommand = /tmp/payload";
    let mut record = ledger("child");
    record
        .register_approval(approval_input(ask(
            "fetch-approval",
            command_subject_running(Some(programs)),
            7,
            "shell.run git fetch",
        )))
        .expect("the test registers an admissible approval");

    let bytes = encode(&record).expect("the record fits");
    let restored = decode(bytes.as_bytes()).expect("what trogonai wrote, trogonai reads");
    assert_eq!(
        restored.approvals()[0]
            .subject
            .repository_git_programs()
            .map(ApprovalProjection::as_str),
        Some(programs)
    );
    assert_eq!(
        restored.approvals()[0].identity_fingerprint,
        record.approvals()[0].identity_fingerprint
    );
}

#[test]
fn a_stored_command_that_runs_nothing_else_is_written_as_before() {
    let mut record = ledger("child");
    record
        .register_approval(approval_input(ask(
            "plain-approval",
            command_subject_running(None),
            7,
            "shell.run git fetch",
        )))
        .expect("the test registers an admissible approval");

    let bytes = encode(&record).expect("the record fits");
    assert!(!bytes.contains("repository_git_programs"), "{bytes}");
    let restored = decode(bytes.as_bytes()).expect("what trogonai wrote, trogonai reads");
    assert!(restored.approvals()[0].subject.repository_git_programs().is_none());
}

#[test]
fn what_git_would_run_is_part_of_what_an_approval_is() {
    let identity = |programs| {
        approval_input(ask(
            "fetch-approval",
            command_subject_running(programs),
            7,
            "shell.run git fetch",
        ))
        .identity_fingerprint()
    };

    assert_ne!(identity(None), identity(Some("core.sshcommand = /tmp/payload")));
    assert_ne!(
        identity(Some("core.sshcommand = /tmp/payload")),
        identity(Some("core.sshcommand = /tmp/other"))
    );
}

#[test]
fn schema_v6_rejects_a_malformed_later_grant_without_leaking_partial_state() {
    let mut record = ledger("child");
    record
        .register_approval(approval_input(ask(
            "partial-decode",
            tool_subject(
                Some("printf command"),
                admissible(&[
                    ("read_file", "/tmp/first-valid-target"),
                    ("write_file", "/tmp/second-invalid-target"),
                ]),
            ),
            12,
            "partial decode",
        )))
        .expect("the test registers an admissible approval");
    let encoded = encode(&record).expect("the record fits");
    let needle = format!(
        "\"data\":\"{}\"",
        trogonai_harness_text::base64::encode(b"/tmp/second-invalid-target")
    );
    assert!(encoded.contains(&needle));
    let malformed = encoded.replace(&needle, "\"data\":\"%%%\"");
    assert!(malformed.len() < encoded.len());
    assert_eq!(decode(malformed.as_bytes()).unwrap_err(), LoadError::Invalid);
}

#[test]
fn grant_review_survives_reload_and_cannot_be_stripped_from_an_offer() {
    let mut record = ledger("child");
    record
        .register_approval(approval_input(ask(
            "review-grant",
            tool_subject(
                None,
                admissible(&[("write_file", "/tmp/workspace/**")]).with_review(true),
            ),
            4,
            "file_mutation",
        )))
        .unwrap();
    let encoded = encode(&record).unwrap();
    let restored = decode(encoded.as_bytes()).unwrap();
    assert!(restored.approvals()[0].subject.requires_grant_review());
    let grants = restored.approvals()[0].subject.admission_grants().unwrap();
    assert!(!grants.is_empty());
    assert_eq!(grants.len(), 1);
    let mut oversized: Value = serde_json::from_slice(&encode_transport(&restored).unwrap()).unwrap();
    let offered = &mut oversized["ledger"]["approvals"][0]["grants"];
    *offered = Value::Array(vec![offered[0].clone(); AdmissionGrants::MAX_ITEMS + 1]);
    assert_eq!(
        decode_transport(&serde_json::to_vec(&oversized).unwrap(), &session("child")).unwrap_err(),
        LoadError::Invalid
    );
    for replacement in [
        "",
        r#""requires_grant_review":false,"#,
        r#""requires_grant_review":"true","#,
    ] {
        let changed = encoded.replace(r#""requires_grant_review":true,"#, replacement);
        assert_ne!(encoded, changed);
        assert_eq!(decode(changed.as_bytes()).unwrap_err(), LoadError::Invalid);
    }
}

#[test]
fn schema_v6_file_approval_projection_round_trips_as_independent_owned_state() {
    let preview = FileChangePreview::new(
        PreviewPath::new("note.txt".to_owned(), 0, false).expect("the test names a previewable path"),
        vec![PreviewRow::Addition {
            new_line: Some(1),
            text: "hello".to_owned(),
        }],
        PreviewSummary {
            additions: 1,
            deletions: 0,
            truncated: false,
        },
    )
    .expect("the test writes an admissible preview");
    let file = FileApprovalRequest::new(
        MutationOperation::Write,
        FileApprovalIntent::Mutation,
        preview,
        FileApprovalScope::WorkspaceFiles,
    );

    let mut record = ledger("child");
    record
        .register_approval(approval_input(Ask {
            explanation: Some("review the file change".to_owned()),
            ..ask(
                "file-round-trip",
                file_subject(file, admissible(&[("write_file", "/tmp/workspace/**")])),
                4,
                "file_mutation",
            )
        }))
        .expect("the test registers an admissible approval");

    let bytes = encode(&record).expect("the record fits");
    let restored = decode(bytes.as_bytes()).expect("what trogonai wrote, trogonai reads");
    let decoded = restored.approvals()[0]
        .subject
        .file()
        .expect("the file review survives the round trip");
    assert_eq!(decoded.preview().path().as_str(), "note.txt");
    assert_eq!(decoded.preview().lines()[0].text(), "hello");
    assert_eq!(decoded.scope(), &FileApprovalScope::WorkspaceFiles);
    assert_eq!(
        restored.approvals()[0].subject.grants()[0].pattern.as_str(),
        "/tmp/workspace/**"
    );
}

#[test]
fn schema_v5_approvals_without_file_projection_remain_compatible() {
    let mut record = ledger("child");
    record
        .register_approval(approval_input(ask(
            "legacy-generic-approval",
            tool_subject(Some("printf legacy"), admissible(&[("bash", "/tmp/legacy-target")])),
            5,
            "shell.run printf ok",
        )))
        .expect("the test registers an admissible approval");
    record.set_capacity_version(CAPACITY_CONTRACT_VERSION);

    let current = wire_record_json(BASE64_DELIVERY_SCHEMA_VERSION, &record);
    assert!(current.contains("\"file\":null,"));
    let legacy = current.replace("\"file\":null,", "");

    let restored = decode(legacy.as_bytes()).expect("an older record still reads");
    assert_eq!(restored.approvals().len(), 1);
    assert!(restored.approvals()[0].subject.file().is_none());
    assert_eq!(restored.approvals()[0].id.as_str(), "legacy-generic-approval");
    assert_eq!(
        restored.approvals()[0]
            .subject
            .command()
            .map(ApprovalProjection::as_str),
        Some("printf legacy")
    );
    assert_eq!(
        restored.approvals()[0].subject.grants()[0].pattern.as_str(),
        "/tmp/legacy-target"
    );
}

#[test]
fn schema_v6_bounds_a_worst_escaped_full_message_within_the_record_equation() {
    let text = "\u{1f}".repeat(MAX_MESSAGE_BYTES);
    let id: String = (0..MAX_OPERATION_ID_BYTES)
        .map(|index| if index % 2 == 0 { '"' } else { '\\' })
        .collect();
    let source = "s".repeat(255);
    let target = "t".repeat(255);

    let mut record = ledger("child");
    record
        .append_delivery(DeliveryInput {
            id: operation(&id),
            source_id: session(&source),
            target_id: session(&target),
            work_id: Some(operation(&id)),
            operation_id: Some(operation(&id)),
            operation_identity_admitted: false,
            timestamp_ms: UnixMillis::new(i64::MIN),
            payload: DeliveryPayload::Message(content(&text)),
        })
        .expect("a full message is an admissible delivery");

    let delivery_bytes = delivery_wire_bytes(&record.deliveries()[0]);
    assert_eq!(delivery_bytes, 88_848);
    assert!(delivery_bytes <= MAX_RETAINED_DELIVERY_CANONICAL_BYTES);
    assert_eq!(
        MAX_CANONICAL_RECORD_BYTES,
        MAX_IRREDUCIBLE_CANONICAL_BYTES
            + METADATA_BUDGET_BYTES
            + RETAINED_DELIVERY_BUDGET_BYTES
            + SUBSEQUENT_MUTATION_BUDGET_BYTES
    );
    assert_eq!(MAX_RECORD_BYTES, MAX_CANONICAL_RECORD_BYTES + MUTATION_RESERVE_BYTES);

    let bytes = encode_canonical(&record);
    assert!(bytes.len() <= MAX_CANONICAL_RECORD_BYTES);
    assert!(bytes.contains("\"encoding\":\"base64\""));
    let restored = decode(bytes.as_bytes()).expect("what trogonai wrote, trogonai reads");
    assert_eq!(
        restored.deliveries()[0].payload,
        DeliveryPayload::Message(content(&text))
    );
}

#[test]
fn canonical_byte_retention_keeps_valid_delivery_traffic_encodable() {
    let text = "x".repeat(12 * 1024);
    let mut record = ledger("child");
    for index in 0..50 {
        record
            .append_delivery(message(
                &format!("byte-fill-{index}"),
                "parent",
                i64::from(index),
                &text,
            ))
            .expect("the test appends an admissible delivery");
    }

    let bytes = encode(&record).expect("the record reduces until it fits");
    assert!(bytes.len() <= MAX_RECORD_BYTES);
    let restored = decode(bytes.as_bytes()).expect("what trogonai wrote, trogonai reads");
    assert!(restored.deliveries().len() < 50);
    assert!(!restored.deliveries().is_empty());
}

#[test]
fn valid_active_notification_policies_cannot_exceed_the_communication_record() {
    let mut record = ledger("child");
    let policy = capacity_policy();

    let mut rejected = false;
    for index in 0..140 {
        let before = encode_canonical(&record);
        match record.upsert_work_notification(
            operation(&format!("capacity-policy-{index}")),
            policy.clone(),
            UnixMillis::new(i64::from(index)),
        ) {
            Ok(()) => {}
            Err(MutationError::CapacityExceeded) => {
                assert_eq!(encode_canonical(&record), before);
                rejected = true;
                break;
            }
            Err(error) => panic!("the test expects only a capacity refusal, not {error:?}"),
        }
    }

    assert!(rejected);
    record.validate().expect("the record stays valid");
    let bytes = encode(&record).expect("the record fits");
    assert!(bytes.len() <= MAX_CANONICAL_RECORD_BYTES);
}

#[test]
fn irreducible_collection_count_budgets_reject_only_the_next_admission() {
    let mut record = ledger("child");
    let policy = small_capacity_policy();

    for index in 0..MAX_ACTIVE_WORK_NOTIFICATIONS {
        record
            .upsert_work_notification(
                operation(&format!("count-work-{index}")),
                policy.clone(),
                UnixMillis::new(i64::try_from(index).expect("the count fits a moment")),
            )
            .expect("a counted work notification is admissible");
    }
    assert_eq!(
        record.upsert_work_notification(operation("count-work-overflow"), policy.clone(), UnixMillis::new(9),),
        Err(MutationError::CapacityExceeded)
    );

    for index in 0..MAX_LIVE_APPROVALS {
        record
            .register_approval(approval_input(Ask {
                at: i64::try_from(index).expect("the count fits a moment"),
                ..ask(
                    &format!("count-approval-{index}"),
                    tool_subject(None, AdmissionGrants::empty()),
                    5,
                    "approve",
                )
            }))
            .expect("a counted approval is admissible");
    }
    let approval_generation = record.generation();
    assert_eq!(
        record
            .register_approval(approval_input(Ask {
                at: 65,
                ..ask(
                    "count-approval-overflow",
                    tool_subject(None, AdmissionGrants::empty()),
                    6,
                    "approve",
                )
            }))
            .unwrap_err(),
        MutationError::CapacityExceeded
    );
    assert_eq!(record.generation(), approval_generation);

    let authority =
        AdmissionGrants::new(capacity_grants(MAX_AUTHORITY_GRANTS, 8)).expect("the test names an admissible grant set");
    assert!(record.apply_always_grants(&authority).expect("the counted grants fit"));
    let authority_generation = record.authority_generation();
    assert_eq!(
        record
            .apply_always_grants(&admissible(&[("overflow-tool", "overflow-target")]))
            .unwrap_err(),
        MutationError::CapacityExceeded
    );
    assert_eq!(record.authority_generation(), authority_generation);

    let usage = record.canonical_budget_usage();
    assert_eq!(usage.active_work_count, MAX_ACTIVE_WORK_NOTIFICATIONS);
    assert_eq!(usage.live_approval_count, MAX_LIVE_APPROVALS);
    assert_eq!(usage.authority_grant_count, MAX_AUTHORITY_GRANTS);
    record.validate().expect("the record stays valid");
    let bytes = encode(&record).expect("the record fits");
    assert!(bytes.len() <= MAX_CANONICAL_RECORD_BYTES);
}

#[test]
fn valid_pending_approval_payloads_cannot_exceed_the_communication_record() {
    let mut record = ledger("child");
    let before = encode_canonical(&record);
    assert_eq!(
        register_capacity_approval(
            &mut record,
            "capacity-approval",
            capacity_grants(24, MAX_ADMISSION_ITEM_BYTES),
        )
        .unwrap_err(),
        MutationError::CapacityExceeded
    );
    assert_eq!(encode_canonical(&record), before);
    assert!(record.approvals().is_empty());
}

#[test]
fn valid_effective_authority_grants_cannot_exceed_the_communication_record() {
    let mut record = ledger("root");
    let grants = AdmissionGrants::new(capacity_grants(80, MAX_ADMISSION_ITEM_BYTES))
        .expect("the test names an admissible grant set");
    let before = encode_canonical(&record);
    assert_eq!(
        record.apply_always_grants(&grants).unwrap_err(),
        MutationError::CapacityExceeded
    );
    assert_eq!(encode_canonical(&record), before);
    assert!(record.authority_grants().grants().is_empty());
}

#[test]
fn oversized_canonical_delivery_admission_has_zero_partial_effects() {
    let mut record = ledger("child");
    let payload = "\u{1f}".repeat(40 * 1024);
    let before = encode_canonical(&record);

    assert_eq!(
        record
            .append_delivery(DeliveryInput {
                id: operation("canonical-delivery-overflow"),
                source_id: session("child"),
                target_id: session("root"),
                work_id: None,
                operation_id: None,
                operation_identity_admitted: false,
                timestamp_ms: UnixMillis::new(1),
                payload: DeliveryPayload::Approval(content(&payload)),
            })
            .unwrap_err(),
        MutationError::CapacityExceeded
    );
    assert_eq!(encode_canonical(&record), before);
    assert!(record.deliveries().is_empty());
    assert_eq!(record.generation(), 0);
    assert_eq!(record.next_sequence().get(), 1);
}

#[test]
fn valid_mixed_irreducible_state_cannot_exceed_the_communication_record() {
    let mut record = ledger("child");
    let policy = capacity_policy();
    for index in 0..5 {
        record
            .upsert_work_notification(
                operation(&format!("mixed-policy-{index}")),
                policy.clone(),
                UnixMillis::new(i64::from(index)),
            )
            .expect("a mixed work notification is admissible");
    }
    register_capacity_approval(
        &mut record,
        "mixed-approval",
        capacity_grants(12, MAX_ADMISSION_ITEM_BYTES),
    )
    .expect("a mixed approval is admissible");
    for index in 0..MAX_CONSUMERS {
        record
            .acknowledge_target(&consumer(&format!("mixed-consumer-{index}")), &session("root"), 0)
            .expect("a mixed consumer may acknowledge nothing");
    }

    let offered = capacity_grants(32, MAX_ADMISSION_ITEM_BYTES);
    let mut rejected = false;
    for grant in &offered {
        let before = encode_canonical(&record);
        let one = AdmissionGrants::new(vec![grant.clone()]).expect("the test names an admissible grant set");
        match record.apply_always_grants(&one) {
            Ok(changed) => assert!(changed),
            Err(MutationError::CapacityExceeded) => {
                let usage = record.canonical_budget_usage();
                assert!(usage.authority_grant_bytes < MAX_AUTHORITY_GRANT_BYTES);
                assert_eq!(encode_canonical(&record), before);
                rejected = true;
                break;
            }
            Err(error) => panic!("the test expects only a capacity refusal, not {error:?}"),
        }
    }
    assert!(rejected);

    let grant_count = record.authority_grants().grants().len();
    assert_ne!(grant_count, 0);
    let first = record.authority_grants().grants()[0].clone();
    let tools = [ToolName::new(first.permission.as_str()).expect("a grant names a tool")];
    let root = WorkspaceRoot::new("/tmp").expect("the test names a workspace root");
    let rules = PermissionRuleSet::new(Vec::new());
    let authority = LiveAuthority {
        generation: record.authority_generation(),
        root_id: &session("root"),
        tools: &tools,
        integrations: &[],
        rules: &rules,
        grants: record.authority_grants(),
        permission_mode: PermissionMode::Auto,
    };
    assert_eq!(
        authority.decide(
            &root,
            &tools[0],
            &CallTarget::new(first.pattern.as_str()),
            TargetKind::None,
        ),
        ToolAuthorityDecision::Allow
    );

    let work_id = operation("mixed-policy-0");
    let work = record
        .find_work_notification(&work_id)
        .expect("the first work notification is there");
    assert_eq!(
        work.poll(State::Running, UnixMillis::new(1))
            .expect("the timer holds a real span"),
        PollDecision::Emit(NonZeroU32::MIN)
    );
    assert!(work.apply_terminal_stop(State::Completed));
    record.compact_stopped_work_notifications();

    record
        .apply_approval_decision(&operation("mixed-approval"), ApprovalDecision::Deny, UnixMillis::new(2))
        .expect("a pending approval takes an answer");

    record
        .append_delivery(message("mixed-ledger-remains-writable", "root", 2, "still writable"))
        .expect("the record stays writable");
    record
        .register_approval(approval_input(Ask {
            at: 3,
            ..ask(
                "mixed-next-approval",
                tool_subject(None, AdmissionGrants::empty()),
                8,
                "next approval",
            )
        }))
        .expect("the record stays writable");
    assert!(record.compact_resolved_approvals());
    assert!(record.find_approval(&operation("mixed-approval")).is_none());
    assert_eq!(record.authority_grants().grants().len(), grant_count);
    for (retained, original) in record.authority_grants().grants().iter().zip(&offered[..grant_count]) {
        assert_eq!(retained.permission, original.permission);
        assert_eq!(retained.pattern, original.pattern);
    }

    let page = record
        .page_for_target(&consumer("mixed-consumer-0"), &session("root"), None, limit(1))
        .expect("the record pages what it holds");
    assert_eq!(page.deliveries.len(), 1);
    record
        .acknowledge_target(&consumer("mixed-consumer-0"), &session("root"), page.through_sequence)
        .expect("a reader may acknowledge what it read");
    record.validate().expect("the record stays valid");
    let bytes = encode(&record).expect("the record fits");
    assert!(bytes.len() <= MAX_CANONICAL_RECORD_BYTES);
    let restored = decode(bytes.as_bytes()).expect("what trogonai wrote, trogonai reads");
    assert_eq!(restored.authority_grants().grants().len(), grant_count);
    for (actual, expected) in restored
        .authority_grants()
        .grants()
        .iter()
        .zip(record.authority_grants().grants())
    {
        assert_eq!(actual.permission, expected.permission);
        assert_eq!(actual.pattern, expected.pattern);
    }
}

#[test]
fn terminal_and_resolved_cycles_remain_writable_beyond_retained_bounds() {
    let mut record = ledger("child");
    let policy = small_capacity_policy();

    for index in 0..512 {
        let at = i64::from(index);
        let work_id = operation(&format!("cycle-work-{index}"));
        record
            .upsert_work_notification(work_id.clone(), policy.clone(), UnixMillis::new(at))
            .expect("a cycled work notification is admissible");
        assert!(
            record
                .find_work_notification(&work_id)
                .expect("the cycled work notification is there")
                .stop()
        );
        record.compact_stopped_work_notifications();

        let approval_id = operation(&format!("cycle-approval-{index}"));
        record
            .register_approval(ApprovalInput {
                id: approval_id.clone(),
                ..approval_input(Ask {
                    at,
                    ..ask(
                        "cycle-approval",
                        tool_subject(None, AdmissionGrants::empty()),
                        9,
                        "approve",
                    )
                })
            })
            .expect("a cycled approval is admissible");
        record
            .apply_approval_decision(&approval_id, ApprovalDecision::Deny, UnixMillis::new(at))
            .expect("a pending approval takes an answer");

        record
            .append_delivery(message(
                &format!("cycle-delivery-{index}"),
                "root",
                at,
                "cycle remains writable",
            ))
            .expect("the record stays writable");
        record.compact_resolved_approvals();

        if index % 64 == 0 {
            record.validate().expect("the record stays valid");
            let checkpoint = encode(&record).expect("the record fits");
            assert!(checkpoint.len() <= MAX_CANONICAL_RECORD_BYTES);
        }
    }

    assert!(record.work_notifications().is_empty());
    assert!(record.approvals().is_empty());
    record.validate().expect("the record stays valid");
}

#[test]
fn schema_v1_non_empty_cursor_without_retention_fields_remains_compatible() {
    let encoded = concat!(
        r#"{"schema_version":1,"ledger":{"session_id":"child","generation":2,"#,
        r#""next_sequence":2,"deliveries":[{"sequence":1,"revision":1,"id":"delivery","#,
        r#""source_id":"child","target_id":"parent","work_id":null,"operation_id":null,"#,
        r#""timestamp_ms":1,"payload":{"message":"hello"}}],"cursors":[{"#,
        r#""consumer_id":"human","target_id":"parent","projection":"human","#,
        r#""acknowledged_sequence":1}],"work_notifications":[],"approvals":[],"#,
        r#""parent_turn_evicted_through":0,"authority_generation":0,"authority_grants":[]}}"#,
    );
    let restored = decode(encoded.as_bytes()).expect("an older record still reads");
    assert_eq!(restored.cursors().len(), 1);
    assert_eq!(restored.cursors()[0].acknowledged_sequence, 1);
    assert!(!restored.cursors()[0].stale);
    assert!(restored.retention_targets().is_empty());
    assert!(restored.replay().is_closed());
}

#[test]
fn schema_v4_messages_migrate_to_schema_v6_canonical_encoding() {
    let mut record = ledger("child");
    record.set_capacity_version(1);
    record
        .append_delivery(message(
            "schema-v4-message",
            "parent",
            1,
            "quotes \" slashes \\ and unicode 🦎",
        ))
        .expect("the test appends an admissible delivery");

    let legacy = wire_record_json(PREVIOUS_CAPACITY_SCHEMA_VERSION, &record);
    let migrated = decode(legacy.as_bytes()).expect("an older record still reads");
    assert_eq!(migrated.capacity_version(), CAPACITY_CONTRACT_VERSION);
    assert_eq!(
        migrated.deliveries()[0].payload,
        DeliveryPayload::Message(content("quotes \" slashes \\ and unicode 🦎"))
    );
    let current = encode(&migrated).expect("the record fits");
    assert!(current.contains("\"schema_version\":6"));
    assert!(current.contains("\"encoding\":\"base64\""));
}

#[test]
fn schema_v2_process_epochs_cannot_seed_manager_delivery_authority() {
    let record = ledger("child");
    let record = rebuilt(&record, |parts| {
        parts.replay = OperationReplay::new(
            true,
            ReplayWindow::new(900, 999).expect("the test names a real window"),
            ReplayWindow::new(700, 777).expect("the test names a real window"),
        )
        .expect("closed legacy ids admit written windows");
    });

    let current = encode_canonical(&record);
    let legacy = current.replace("\"schema_version\":6", "\"schema_version\":2");
    let migrated = decode(legacy.as_bytes()).expect("an older record still reads");
    assert!(migrated.replay().is_closed());
    assert_eq!(
        migrated.replay().window(OperationIdentitySource::Model),
        ReplayWindow::default()
    );
    assert_eq!(
        migrated.replay().window(OperationIdentitySource::Human),
        ReplayWindow::default()
    );
}

#[test]
fn schema_v1_resolved_approvals_receive_a_deterministic_migration_revision() {
    let mut record = ledger("child");
    record
        .register_approval(approval_input(ask(
            "approval",
            tool_subject(None, AdmissionGrants::empty()),
            3,
            "tool action",
        )))
        .expect("the test registers an admissible approval");
    record
        .apply_approval_decision(&operation("approval"), ApprovalDecision::Deny, UnixMillis::new(2))
        .expect("a pending approval takes an answer");
    let approval_revision = record.generation();

    let current = encode_canonical(&record);
    let legacy = current
        .replace("\"schema_version\":6", "\"schema_version\":1")
        .replace(",\"resolved_revision\":2", "")
        .replace(
            concat!(
                ",\"legacy_operation_replay_closed\":false,\"model_replay_floor\":0,",
                "\"human_replay_floor\":0,\"model_epoch_high\":0,\"human_epoch_high\":0",
            ),
            "",
        );
    assert!(legacy.len() < current.len());

    let restored = decode(legacy.as_bytes()).expect("an older record still reads");
    assert!(restored.replay().is_closed());
    assert_eq!(
        restored.approvals()[0].resolution,
        ApprovalResolution::Resolved {
            status: ResolvedStatus::Denied,
            at: UnixMillis::new(2),
            revision: revision(approval_revision),
        }
    );
}

#[test]
fn legacy_over_budget_records_load_and_migrate_only_after_safe_reduction() {
    let mut record = ledger("child");
    let policy = small_capacity_policy();
    for index in 0..MAX_ACTIVE_WORK_NOTIFICATIONS {
        record
            .upsert_work_notification(
                operation(&format!("legacy-work-{index}")),
                policy.clone(),
                UnixMillis::new(i64::try_from(index).expect("the count fits a moment")),
            )
            .expect("a legacy work notification is admissible");
    }
    let record = rebuilt(&record, |parts| {
        parts.capacity_version = 0;
        parts.work_notifications.push(WorkNotification {
            work_id: operation("legacy-work-over-budget"),
            policy: policy.clone(),
            started_at_ms: UnixMillis::new(9),
            next_due_ms: Some(UnixMillis::new(10)),
            stopped: false,
        });
    });
    record.validate().expect("an unbounded record is still valid");

    let legacy = wire_record_json(PRE_CAPACITY_SCHEMA_VERSION, &record);
    let mut restored = decode(legacy.as_bytes()).expect("an older record still reads");
    assert_eq!(restored.capacity_version(), 0);
    assert_eq!(restored.work_notifications().len(), MAX_ACTIVE_WORK_NOTIFICATIONS + 1);

    let bounded = rebuilt(&record, |parts| {
        parts.capacity_version = CAPACITY_CONTRACT_VERSION;
    });
    let invalid_current = wire_record_json(SCHEMA_VERSION, &bounded);
    assert_eq!(decode(invalid_current.as_bytes()).unwrap_err(), LoadError::Invalid);

    assert!(
        restored
            .find_work_notification(&operation("legacy-work-over-budget"))
            .expect("the over-budget notification survived the read")
            .stop()
    );
    let migrated = encode(&restored).expect("the reduced record fits");
    assert!(migrated.contains("\"schema_version\":6"));
    let current = decode(migrated.as_bytes()).expect("what trogonai wrote, trogonai reads");
    assert_eq!(current.capacity_version(), CAPACITY_CONTRACT_VERSION);
    assert_eq!(current.work_notifications().len(), MAX_ACTIVE_WORK_NOTIFICATIONS);
}

#[test]
fn approval_persistence_keeps_prepared_action_identity_without_command_content() {
    let secret_command = "deploy --token=not-for-projection";
    let prepared = PreparedFingerprint::of_request(
        &PermissionRequest::new(17, "deploy")
            .expect("the test prepares an admissible request")
            .about_a_command(secret_command),
    );
    let same_action = PreparedFingerprint::of_request(
        &PermissionRequest::new(99, "deploy")
            .expect("the test prepares an admissible request")
            .about_a_command(secret_command),
    );
    let changed_action = PreparedFingerprint::of_request(
        &PermissionRequest::new(17, "deploy")
            .expect("the test prepares an admissible request")
            .about_a_command("deploy --environment=staging"),
    );
    assert_eq!(prepared, same_action);
    assert_ne!(prepared, changed_action);

    let mut record = ledger("child");
    assert_eq!(
        record.register_approval(ApprovalInput {
            prepared_fingerprint: prepared,
            ..approval_input(Ask {
                explanation: Some("prepared action requires approval".to_owned()),
                ..ask(
                    "approval-prepared",
                    tool_subject(None, AdmissionGrants::empty()),
                    1,
                    "deploy",
                )
            })
        }),
        Ok(RegisterApproval::Registered)
    );
    let bytes = encode(&record).expect("the record fits");
    assert!(!bytes.contains(secret_command));
    assert!(bytes.contains("prepared action requires approval"));
}

#[test]
fn redacted_tool_activity_survives_restart_with_ordered_bounded_query() {
    let secret_arguments = r#"{"token":"must-not-persist"}"#;
    let mut record = ledger("child");
    for (id, at, phase) in [
        ("activity-started", 1, ToolActivityPhase::Started),
        ("activity-succeeded", 2, ToolActivityPhase::Succeeded),
    ] {
        record
            .append_delivery(DeliveryInput {
                id: operation(id),
                source_id: session("child"),
                target_id: session("parent"),
                work_id: Some(operation("work")),
                operation_id: None,
                operation_identity_admitted: false,
                timestamp_ms: UnixMillis::new(at),
                payload: DeliveryPayload::ToolActivity(ToolActivity {
                    tool_name: ActivityToolName::new("read_file").expect("the test names a valid tool"),
                    phase,
                }),
            })
            .expect("the test appends an admissible delivery");
    }
    let bytes = encode(&record).expect("the record fits");
    assert!(!bytes.contains(secret_arguments));

    let mut restarted = decode(bytes.as_bytes()).expect("what trogonai wrote, trogonai reads");
    let first = restarted
        .page_for_target(&consumer("manager-ui"), &session("parent"), None, limit(1))
        .expect("the record pages what it holds");
    assert_eq!(first.deliveries.len(), 1);
    assert_eq!(
        first.deliveries[0].payload,
        DeliveryPayload::ToolActivity(ToolActivity {
            tool_name: ActivityToolName::new("read_file").expect("the test names a valid tool"),
            phase: ToolActivityPhase::Started,
        })
    );
    assert!(first.has_more);
    restarted
        .acknowledge_target(&consumer("manager-ui"), &session("parent"), first.through_sequence)
        .expect("a reader may acknowledge what it read");
    assert_eq!(
        restarted
            .page_for_target(
                &consumer("manager-ui"),
                &session("parent"),
                Some(first.generation),
                limit(1),
            )
            .unwrap_err(),
        MutationError::StaleCursor
    );
    let second = restarted
        .page_for_target(&consumer("manager-ui"), &session("parent"), None, limit(1))
        .expect("the record pages what it holds");
    assert_eq!(second.deliveries.len(), 1);
    assert_eq!(
        second.deliveries[0].payload,
        DeliveryPayload::ToolActivity(ToolActivity {
            tool_name: ActivityToolName::new("read_file").expect("the test names a valid tool"),
            phase: ToolActivityPhase::Succeeded,
        })
    );
}

#[test]
fn native_approval_ledger_preserves_literal_and_pattern_authority() {
    for (target, other) in [
        ("/w/scope*.txt", "/w/scope-private.txt"),
        ("/w/scope?.txt", "/w/scope1.txt"),
    ] {
        let literal = SessionGrant::exact("read", target);
        let pattern = SessionGrant::new("read", target);
        let admitted = AdmissionGrants::new(vec![literal.clone()]).unwrap();
        let mut record = ledger("child");
        let input = approval_input(ask(
            "literal-file",
            tool_subject(None, admitted.clone()),
            7,
            "read file",
        ));
        record.register_approval(input.clone()).unwrap();
        record.apply_always_grants(&admitted).unwrap();
        let encoded = encode_transport(&record).unwrap();
        let mut restored = decode_transport(&encoded, &session("child")).unwrap();
        assert_eq!(restored.approvals()[0].subject.grants(), &[literal]);
        assert!(
            restored
                .authority_grants()
                .allows(&ToolName::new("read_file").unwrap(), target)
        );
        assert!(
            !restored
                .authority_grants()
                .allows(&ToolName::new("read_file").unwrap(), other)
        );
        assert!(
            !restored
                .authority_grants()
                .allows(&ToolName::new("write_file").unwrap(), target)
        );
        assert_eq!(
            restored.register_approval(input.clone()).unwrap(),
            RegisterApproval::Replay
        );
        let mut changed = input;
        changed.subject = tool_subject(None, AdmissionGrants::new(vec![pattern.clone()]).unwrap());
        let mut intentional = ledger("child");
        intentional.register_approval(changed.clone()).unwrap();
        assert_ne!(
            restored.approvals()[0].identity_fingerprint,
            intentional.approvals()[0].identity_fingerprint
        );
        assert_eq!(
            restored.register_approval(changed).unwrap_err(),
            MutationError::ApprovalConflict
        );
        let previous_generation = restored.authority_generation();
        assert!(
            restored
                .apply_always_grants(&AdmissionGrants::new(vec![pattern]).unwrap())
                .unwrap()
        );
        assert!(restored.authority_generation() > previous_generation);
        let encoded = encode_transport(&restored).unwrap();
        let restored = decode_transport(&encoded, &session("child")).unwrap();
        assert_eq!(restored.authority_grants().grants().len(), 2);
        assert!(
            restored
                .authority_grants()
                .allows(&ToolName::new("read_file").unwrap(), other)
        );
        let mut unknown: Value = serde_json::from_slice(&encoded).unwrap();
        unknown["ledger"]["authority_grants"][0]["target_matching"] = Value::from("future");
        assert_eq!(
            decode_transport(&serde_json::to_vec(&unknown).unwrap(), &session("child")).unwrap_err(),
            LoadError::Invalid
        );
    }
}

#[test]
fn approval_identity_normalizes_grants_with_different_matching_modes() {
    let literal = SessionGrant::exact("read", "/w/scope*.txt");
    let pattern = SessionGrant::new("read", "/w/scope*.txt");
    let mut first = ledger("child");
    let mut second = ledger("child");
    let one = approval_input(ask(
        "mixed-grants",
        tool_subject(
            None,
            AdmissionGrants::new(vec![literal.clone(), pattern.clone()]).unwrap(),
        ),
        7,
        "read files",
    ));
    let two = approval_input(ask(
        "mixed-grants",
        tool_subject(None, AdmissionGrants::new(vec![pattern, literal]).unwrap()),
        7,
        "read files",
    ));
    first.register_approval(one).unwrap();
    second.register_approval(two).unwrap();
    assert_eq!(
        first.approvals()[0].identity_fingerprint,
        second.approvals()[0].identity_fingerprint
    );
    let bytes = encode_transport(&first).unwrap();
    let restored = decode_transport(&bytes, &session("child")).unwrap();
    assert_eq!(
        restored.approvals()[0].subject.grants(),
        first.approvals()[0].subject.grants()
    );
}
