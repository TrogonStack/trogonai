use super::*;

fn generation(value: u64) -> NonZeroU64 {
    NonZeroU64::new(value).expect("a generation is never zero")
}

fn key(kind: RuleKind, canonical: &str) -> RuleKey {
    RuleKey::new(
        kind,
        RuleIdentity::new(canonical.as_bytes()).expect("a canonical identity"),
    )
}

fn shown(text: &str) -> DisplayIdentity {
    DisplayIdentity::new(text.as_bytes()).expect("a display identity")
}

fn set(key: RuleKey, decision: ConfirmedDecision, expected: Option<NonZeroU64>) -> SetRule {
    SetRule {
        key,
        display_identity: shown("what a person saw"),
        decision,
        expected_generation: expected,
    }
}

fn applied(state: &SessionPermissions, event: SetRule) -> SessionPermissions {
    state
        .apply(&ConfirmedRuleEvent::Set(event))
        .applied()
        .expect("the change lands")
}

#[test]
fn inserting_a_rule_leaves_the_state_it_was_applied_to_alone() {
    let empty = SessionPermissions::new();
    let next = applied(
        &empty,
        set(
            key(RuleKind::Command, "command\0git status"),
            ConfirmedDecision::Deny,
            None,
        ),
    );

    assert!(empty.rules().is_empty());
    assert_eq!(next.rules().len(), 1);
    let stored = &next.rules()[0];
    assert_eq!(next.rule_for_id(stored.id()), Some(stored));
    assert!(next.next_generation() > stored.generation());
}

#[test]
fn replacing_a_rule_keeps_the_id_and_moves_the_generation() {
    let rule_key = key(RuleKind::Command, "command\0git status");
    let inserted = applied(
        &SessionPermissions::new(),
        set(rule_key.clone(), ConfirmedDecision::Allow, None),
    );
    let first = inserted.rules()[0].clone();

    let replaced = applied(
        &inserted,
        set(rule_key, ConfirmedDecision::Deny, Some(first.generation())),
    );

    assert_eq!(inserted.rules()[0].decision(), ConfirmedDecision::Allow);
    assert_eq!(replaced.rules()[0].decision(), ConfirmedDecision::Deny);
    assert_eq!(replaced.rules()[0].id(), first.id());
    assert!(replaced.rules()[0].generation() > first.generation());
    assert_eq!(replaced.rules().len(), 1);
}

#[test]
fn an_answer_that_expected_another_generation_changes_nothing() {
    let rule_key = key(RuleKind::Command, "command\0git status");
    let state = applied(
        &SessionPermissions::new(),
        set(rule_key.clone(), ConfirmedDecision::Deny, None),
    );
    let stored = state.rules()[0].clone();
    let ahead = stored.generation().checked_add(1).expect("room to count");

    let stale_set = state.apply(&ConfirmedRuleEvent::Set(set(
        rule_key,
        ConfirmedDecision::Allow,
        Some(ahead),
    )));
    let stale_revoke = state.apply(&ConfirmedRuleEvent::Revoke(RevokeRule {
        id: stored.id(),
        expected_generation: ahead,
    }));

    assert_eq!(stale_set, ApplyOutcome::Stale);
    assert_eq!(stale_revoke, ApplyOutcome::Stale);
    assert_eq!(state.rules()[0], stored);
}

#[test]
fn setting_a_rule_that_already_exists_without_saying_so_is_stale() {
    let rule_key = key(RuleKind::Command, "command\0git status");
    let state = applied(
        &SessionPermissions::new(),
        set(rule_key.clone(), ConfirmedDecision::Deny, None),
    );

    assert_eq!(
        state.apply(&ConfirmedRuleEvent::Set(set(rule_key, ConfirmedDecision::Allow, None))),
        ApplyOutcome::Stale,
        "a caller that thought it was inserting was looking at an older session"
    );
}

#[test]
fn revoking_a_rule_nobody_holds_is_stale_rather_than_a_success() {
    let state = SessionPermissions::new();

    assert_eq!(
        state.apply(&ConfirmedRuleEvent::Revoke(RevokeRule {
            id: RuleId::new(generation(1)),
            expected_generation: generation(1),
        })),
        ApplyOutcome::Stale
    );
}

#[test]
fn a_session_that_has_issued_every_generation_cannot_answer_again() {
    let exhausted = SessionPermissions::from_rules(generation(u64::MAX), Vec::new())
        .expect("a session with no rules is a state whatever it has counted to");

    assert_eq!(
        exhausted.apply(&ConfirmedRuleEvent::Set(set(
            key(RuleKind::Command, "command\0git status"),
            ConfirmedDecision::Allow,
            None
        ))),
        ApplyOutcome::Invalid
    );
}

#[test]
fn revoking_uses_the_stored_id_even_after_the_identity_changed() {
    let original = key(RuleKind::FileMutation, "file\0old-preimage");
    let state = applied(
        &SessionPermissions::new(),
        set(original.clone(), ConfirmedDecision::Deny, None),
    );
    let stored = state.rules()[0].clone();

    let changed = key(RuleKind::FileMutation, "file\0new-preimage");
    assert_ne!(stored.key(), &changed);

    let revoked = state
        .apply(&ConfirmedRuleEvent::Revoke(RevokeRule {
            id: stored.id(),
            expected_generation: stored.generation(),
        }))
        .applied()
        .expect("the withdrawal lands");

    assert!(revoked.rules().is_empty());
    assert_eq!(revoked.rule_for_id(stored.id()), None);
    assert!(revoked.next_generation() > state.next_generation());
}

#[test]
fn only_the_exact_canonical_identity_is_answered_for() {
    let exact = key(RuleKind::Command, "command\0/workspace\0git status");
    let state = applied(
        &SessionPermissions::new(),
        set(exact.clone(), ConfirmedDecision::Allow, None),
    );

    let neighbor = key(RuleKind::Command, "command\0/workspace\0git status --short");
    assert_eq!(state.decide(&exact), Some(ConfirmedDecision::Allow));
    assert_eq!(
        state.decide(&neighbor),
        None,
        "a longer command line is a different command"
    );
}

#[test]
fn the_same_bytes_asked_of_a_command_and_of_a_path_are_different_questions() {
    let identity = "shared";
    let state = applied(
        &SessionPermissions::new(),
        set(key(RuleKind::Command, identity), ConfirmedDecision::Allow, None),
    );

    assert_eq!(
        state.decide(&key(RuleKind::Command, identity)),
        Some(ConfirmedDecision::Allow)
    );
    assert_eq!(state.decide(&key(RuleKind::FileMutation, identity)), None);
}

#[test]
fn a_child_keeps_every_denial_and_only_the_allowances_it_was_given() {
    let denied = key(RuleKind::Command, "command\0denied");
    let allowed = key(RuleKind::StructuredTool, "tool\0allowed");
    let parent = applied(
        &applied(
            &SessionPermissions::new(),
            set(denied.clone(), ConfirmedDecision::Deny, None),
        ),
        set(allowed.clone(), ConfirmedDecision::Allow, None),
    );

    let without = parent.project_for_child(&[]);
    assert_eq!(without.decide(&denied), Some(ConfirmedDecision::Deny));
    assert_eq!(without.decide(&allowed), None);

    let with = parent.project_for_child(std::slice::from_ref(&allowed));
    assert_eq!(with.decide(&denied), Some(ConfirmedDecision::Deny));
    assert_eq!(with.decide(&allowed), Some(ConfirmedDecision::Allow));

    assert_eq!(parent.rules().len(), 2, "the parent kept everything");
    assert_eq!(with.next_generation(), parent.next_generation());
}

#[test]
fn a_full_session_refuses_an_insert_and_still_replaces() {
    let rules = (1..=MAX_RULES)
        .map(|index| {
            let issued = generation(index as u64);
            SessionRule::new(
                RuleId::new(issued),
                key(RuleKind::Command, &format!("command-{index}")),
                shown(&format!("command {index}")),
                ConfirmedDecision::Deny,
                issued,
            )
        })
        .collect();
    let full = SessionPermissions::from_rules(generation(MAX_RULES as u64 + 1), rules)
        .expect("a session holding as many rules as it may is still a state");

    assert_eq!(
        full.apply(&ConfirmedRuleEvent::Set(set(
            key(RuleKind::Command, "new-command"),
            ConfirmedDecision::Allow,
            None
        ))),
        ApplyOutcome::Full
    );

    let existing = full.rules()[0].clone();
    let replaced = applied(
        &full,
        set(
            existing.key().clone(),
            ConfirmedDecision::Allow,
            Some(existing.generation()),
        ),
    );
    assert_eq!(replaced.rules().len(), MAX_RULES);
    assert_eq!(replaced.rules()[0].id(), existing.id());
    assert_eq!(replaced.rules()[0].decision(), ConfirmedDecision::Allow);
}

#[test]
fn an_identity_has_to_be_bytes_a_call_could_match() {
    assert_eq!(RuleIdentity::new(Vec::new()), Err(IdentityError::Empty));
    assert_eq!(
        RuleIdentity::new(vec![b'x'; MAX_IDENTITY_BYTES + 1]),
        Err(IdentityError::TooLong {
            bytes: MAX_IDENTITY_BYTES + 1,
            ceiling: MAX_IDENTITY_BYTES,
        })
    );
    assert!(RuleIdentity::new(vec![b'x'; MAX_IDENTITY_BYTES]).is_ok());
    assert_eq!(DisplayIdentity::new(Vec::new()), Err(IdentityError::Empty));
    assert!(DisplayIdentity::new(vec![b'x'; MAX_DISPLAY_IDENTITY_BYTES]).is_ok());
}

#[test]
fn an_identity_that_is_not_text_is_still_an_identity() {
    let identity = RuleIdentity::new(vec![0xff, 0xfe]).expect("bytes are bytes");

    assert_eq!(identity.as_bytes(), &[0xff, 0xfe]);
    assert_eq!(identity.text(), None);
    assert_eq!(format!("{identity:?}"), "RuleIdentity(2 bytes)");
}

#[test]
fn a_rule_written_at_a_generation_the_session_never_issued_is_not_a_state() {
    let rule = SessionRule::new(
        RuleId::new(generation(4)),
        key(RuleKind::Command, "command\0late"),
        shown("late"),
        ConfirmedDecision::Allow,
        generation(4),
    );

    assert_eq!(
        SessionPermissions::from_rules(generation(4), vec![rule]),
        Err(StateError::GenerationNotIssued {
            id: RuleId::new(generation(4)),
            generation: generation(4),
            next: generation(4),
        })
    );
}

#[test]
fn a_rule_written_before_it_existed_is_not_a_state() {
    let rule = SessionRule::new(
        RuleId::new(generation(3)),
        key(RuleKind::Command, "command\0backwards"),
        shown("backwards"),
        ConfirmedDecision::Allow,
        generation(2),
    );

    assert_eq!(
        SessionPermissions::from_rules(generation(9), vec![rule]),
        Err(StateError::WrittenBeforeCreated {
            id: RuleId::new(generation(3)),
            generation: generation(2),
        })
    );
}

#[test]
fn two_rules_cannot_share_one_id() {
    let first = SessionRule::new(
        RuleId::new(generation(1)),
        key(RuleKind::Command, "command\0first"),
        shown("first"),
        ConfirmedDecision::Deny,
        generation(1),
    );
    let second = SessionRule::new(
        RuleId::new(generation(1)),
        key(RuleKind::Command, "command\0second"),
        shown("second"),
        ConfirmedDecision::Allow,
        generation(2),
    );

    assert_eq!(
        SessionPermissions::from_rules(generation(3), vec![first, second]),
        Err(StateError::DuplicateId {
            id: RuleId::new(generation(1)),
        })
    );
}

#[test]
fn two_rules_cannot_answer_for_the_same_call() {
    let shared = key(RuleKind::StructuredTool, "tool\0shared");
    let first = SessionRule::new(
        RuleId::new(generation(1)),
        shared.clone(),
        shown("first"),
        ConfirmedDecision::Deny,
        generation(1),
    );
    let second = SessionRule::new(
        RuleId::new(generation(2)),
        shared,
        shown("second"),
        ConfirmedDecision::Allow,
        generation(2),
    );

    assert_eq!(
        SessionPermissions::from_rules(generation(3), vec![first, second]),
        Err(StateError::DuplicateKey {
            kind: RuleKind::StructuredTool,
        }),
        "which of two answers won would come down to the order a file listed them in"
    );
}

#[test]
fn more_rules_than_a_session_may_hold_is_not_a_state() {
    let rules: Vec<_> = (1..=MAX_RULES + 1)
        .map(|index| {
            let issued = generation(index as u64);
            SessionRule::new(
                RuleId::new(issued),
                key(RuleKind::Command, &format!("command-{index}")),
                shown("stored"),
                ConfirmedDecision::Deny,
                issued,
            )
        })
        .collect();

    assert_eq!(
        SessionPermissions::from_rules(generation(MAX_RULES as u64 + 2), rules),
        Err(StateError::TooManyRules { count: MAX_RULES + 1 })
    );
}

#[test]
fn a_kind_and_a_decision_survive_the_names_a_file_holds_them_under() {
    for kind in RuleKind::ALL {
        assert_eq!(RuleKind::parse(kind.label()), Some(kind));
    }
    assert_eq!(RuleKind::parse("Command"), None);
    for decision in [ConfirmedDecision::Allow, ConfirmedDecision::Deny] {
        assert_eq!(ConfirmedDecision::parse(decision.label()), Some(decision));
    }
    assert_eq!(ConfirmedDecision::parse("ask"), None);
    assert_eq!(SCHEMA_VERSION, 2);
    assert_eq!(LEGACY_SCHEMA_VERSION, 1);
}

#[test]
fn an_outcome_reports_what_happened_without_carrying_the_state() {
    let state = SessionPermissions::new();
    let landed = ApplyOutcome::Applied(state);

    assert_eq!(landed.status(), ApplyStatus::Applied);
    assert_eq!(ApplyOutcome::Stale.status(), ApplyStatus::Stale);
    assert_eq!(ApplyOutcome::Full.status(), ApplyStatus::Full);
    assert_eq!(ApplyOutcome::Invalid.status(), ApplyStatus::Invalid);
    assert_eq!(ApplyStatus::Applied.to_string(), "applied");
    assert!(landed.applied().is_some());
    assert!(ApplyOutcome::Stale.applied().is_none());
}

fn fixture_identity(fields: &[&str]) -> Vec<u8> {
    let mut out = Vec::new();
    for field in fields {
        write_identity_field(&mut out, field.as_bytes()).expect("a fixture field fits");
    }
    out
}

fn fixture_rule(
    id: u64,
    rule_generation: u64,
    kind: RuleKind,
    canonical: Vec<u8>,
    display: &str,
    decision: ConfirmedDecision,
) -> SessionRule {
    SessionRule::new(
        RuleId::new(generation(id)),
        RuleKey::new(kind, RuleIdentity::new(canonical).expect("a fixture identity")),
        shown(display),
        decision,
        generation(rule_generation),
    )
}

#[test]
fn v1_command_migration_is_deny_dominant_stable_and_idempotent() {
    const COMMAND: &str = "git status";
    const CWD: &str = "/workspace";
    const FOREGROUND: &str = "foreground";
    const MACOS: &str = "macos";
    const NONE: &str = "none";
    const TARGET_OS: &str = "macos";
    const RESTRICTED: &str = "restricted";

    let v1 = SessionPermissions::from_rules_with_version(
        LEGACY_SCHEMA_VERSION,
        generation(9),
        vec![
            fixture_rule(
                1,
                1,
                RuleKind::Command,
                fixture_identity(&[
                    "trogonai-permission-state-v1",
                    COMMAND,
                    CWD,
                    FOREGROUND,
                    NONE,
                    TARGET_OS,
                    RESTRICTED,
                ]),
                "none allow",
                ConfirmedDecision::Allow,
            ),
            fixture_rule(
                2,
                2,
                RuleKind::Command,
                fixture_identity(&[
                    "trogonai-permission-state-v1",
                    COMMAND,
                    CWD,
                    FOREGROUND,
                    MACOS,
                    TARGET_OS,
                    RESTRICTED,
                ]),
                "macos deny",
                ConfirmedDecision::Deny,
            ),
            fixture_rule(
                4,
                4,
                RuleKind::Command,
                fixture_identity(&[
                    "trogonai-permission-state-v1",
                    "git diff",
                    CWD,
                    FOREGROUND,
                    MACOS,
                    TARGET_OS,
                    RESTRICTED,
                ]),
                "older deny",
                ConfirmedDecision::Deny,
            ),
            fixture_rule(
                3,
                5,
                RuleKind::Command,
                fixture_identity(&[
                    "trogonai-permission-state-v1",
                    "git diff",
                    CWD,
                    FOREGROUND,
                    NONE,
                    TARGET_OS,
                    RESTRICTED,
                ]),
                "newer deny",
                ConfirmedDecision::Deny,
            ),
            fixture_rule(
                6,
                6,
                RuleKind::Command,
                fixture_identity(&[
                    "trogonai-permission-state-v1",
                    "pwd",
                    CWD,
                    FOREGROUND,
                    NONE,
                    TARGET_OS,
                    RESTRICTED,
                ]),
                "eligible allow",
                ConfirmedDecision::Allow,
            ),
            fixture_rule(
                7,
                7,
                RuleKind::Command,
                fixture_identity(&[
                    "trogonai-permission-state-v1",
                    "ps",
                    CWD,
                    FOREGROUND,
                    MACOS,
                    TARGET_OS,
                    RESTRICTED,
                ]),
                "ineligible allow",
                ConfirmedDecision::Allow,
            ),
            fixture_rule(
                8,
                8,
                RuleKind::StructuredTool,
                b"structured-tool-v1".to_vec(),
                "unchanged tool",
                ConfirmedDecision::Deny,
            ),
        ],
    )
    .expect("the fixture is a v1 state");

    let migrated = migrate_v1_to_v2(v1).expect("migration succeeds");
    validate_schema(&migrated, SCHEMA_VERSION).expect("migrated state validates");
    assert_eq!(migrated.schema_version(), SCHEMA_VERSION);
    assert_eq!(migrated.next_generation(), generation(9));
    assert_eq!(migrated.rules().len(), 4);
    assert_eq!(
        migrated
            .rules()
            .iter()
            .map(|rule| rule.id().get().get())
            .collect::<Vec<_>>(),
        vec![2, 3, 6, 8]
    );

    let status_key = command_key_v2(COMMAND, CWD, FOREGROUND, TARGET_OS).expect("status key");
    let status_rule = migrated
        .rule_for_key(&status_key)
        .expect("git status survives as one rule");
    assert_eq!(status_rule.decision(), ConfirmedDecision::Deny);
    assert_eq!(status_rule.display_identity().text(), Some("macos deny"));

    let diff_key = command_key_v2("git diff", CWD, FOREGROUND, TARGET_OS).expect("diff key");
    let diff_rule = migrated.rule_for_key(&diff_key).expect("git diff survives as one rule");
    assert_eq!(diff_rule.decision(), ConfirmedDecision::Deny);
    assert_eq!(diff_rule.id(), RuleId::new(generation(3)));
    assert_eq!(diff_rule.generation(), generation(5));
    assert_eq!(diff_rule.display_identity().text(), Some("newer deny"));

    let pwd_key = command_key_v2("pwd", CWD, FOREGROUND, TARGET_OS).expect("pwd key");
    assert_eq!(migrated.decide(&pwd_key), Some(ConfirmedDecision::Allow));
    assert_eq!(migrated.rules()[3].key().kind(), RuleKind::StructuredTool);
    assert_eq!(migrated.rules()[3].key().canonical().as_bytes(), b"structured-tool-v1");

    let expected_rules: Vec<_> = migrated.rules().to_vec();
    let second = migrate_v1_to_v2(migrated).expect("second migration is idempotent");
    validate_schema(&second, SCHEMA_VERSION).expect("second pass validates");
    assert_eq!(second.rules().len(), 4);
    for (expected, actual) in expected_rules.iter().zip(second.rules()) {
        assert_eq!(expected.id(), actual.id());
        assert_eq!(expected.generation(), actual.generation());
        assert_eq!(expected.decision(), actual.decision());
        assert_eq!(expected.key(), actual.key());
        assert_eq!(expected.display_identity(), actual.display_identity());
    }
}
