use trogonai_harness_types::time::UnixMillis;
use trogonai_harness_types::{ConversationLanguage, SessionId};

use super::*;
use crate::layout::WorkspaceRoot;
use trogonai_harness_types::local_time::{Zone, pin_zone};

fn session_id(raw: &str) -> SessionId {
    SessionId::new(raw).expect("a well-formed session id")
}

fn workspace_root(raw: &str) -> WorkspaceRoot {
    WorkspaceRoot::new(raw).expect("an absolute root")
}

fn opened(history: Vec<trogonai_harness_types::history::HistoryTurn>) -> StoredSession {
    StoredSession {
        id: session_id("abc"),
        workspace_root: Some(workspace_root("/tmp/workspace")),
        created_at: UnixMillis::new(1),
        updated_at: UnixMillis::new(2),
        conversation_language: ConversationLanguage::new("es").expect("a language tag"),
        history,
        token_usage: crate::session_json::SessionTokenUsage::default(),
    }
}

fn answered(question: &str, answer: &str) -> trogonai_harness_types::history::HistoryTurn {
    trogonai_harness_types::history::HistoryTurn::Assistant(Box::new(
        trogonai_harness_types::history::AssistantHistoryTurn::new(
            trogonai_harness_types::execution::UserTurn::new(question),
            answer,
        ),
    ))
}

#[test]
fn a_session_with_nothing_in_it_says_so_instead_of_ending_after_the_heading() {
    let session = opened(Vec::new());

    assert_eq!(
        SessionDetailSnapshot::new(&session).render(OutputFormat::Text),
        "[session] abc\n\
             created_at_ms: 1\n\
             updated_at_ms: 2\n\
             language: es\n\
             history_len: 0\n\
             \n(no history yet)\n"
    );
    assert_eq!(
        SessionDetailSnapshot::new(&session).render(OutputFormat::Json),
        r#"{"kind":"session_detail","id":"abc","created_at_ms":1,"updated_at_ms":2,"history_len":0,"conversation_language":"es","history":[]}"#
    );
}

#[test]
fn every_turn_is_numbered_from_one_and_set_apart_from_the_turn_before_it() {
    let session = opened(vec![answered("first", "one"), answered("second", "two")]);

    assert_eq!(
        SessionDetailSnapshot::new(&session).render_text(),
        "[session] abc\n\
             created_at_ms: 1\n\
             updated_at_ms: 2\n\
             language: es\n\
             history_len: 2\n\
             \n[turn 1]\n\
             [user]\n\
             first\n\
             [assistant]\n\
             one\n\
             \n[turn 2]\n\
             [user]\n\
             second\n\
             [assistant]\n\
             two\n"
    );
}

#[test]
fn the_count_a_reader_branches_on_is_the_count_of_the_turns_beside_it() {
    let session = opened(vec![answered("first", "one"), answered("second", "two")]);
    let rendered = SessionDetailSnapshot::new(&session).render_json();

    assert!(rendered.contains(r#""history_len":2"#));
    assert_eq!(rendered.matches(r#""kind":"assistant""#).count(), 2);
}

fn described() -> SessionSummary {
    SessionSummary {
        id: session_id("abc"),
        workspace_root: Some(workspace_root("/tmp/workspace")),
        origin_workspace_root: Some(workspace_root("/tmp/origin")),
        title: Some("Session title".to_owned()),
        preview: Some("Session title\npreview line".to_owned()),
        display_metadata_present: true,
        created_at_ms: UnixMillis::new(1),
        updated_at_ms: UnixMillis::new(2),
        conversation_language: ConversationLanguage::new("es").expect("a language tag"),
        history_len: 3,
        has_checkpoint: false,
        has_managed_children: false,
    }
}

fn undescribed() -> SessionSummary {
    SessionSummary {
        id: session_id("old-session"),
        workspace_root: None,
        origin_workspace_root: None,
        title: None,
        preview: None,
        display_metadata_present: false,
        created_at_ms: UnixMillis::new(1),
        updated_at_ms: UnixMillis::new(2),
        conversation_language: ConversationLanguage::new("en").expect("a language tag"),
        history_len: 1,
        has_checkpoint: false,
        has_managed_children: false,
    }
}

#[test]
fn a_listing_renders_the_way_the_contract_renders_it() {
    let _zone = pin_zone(Zone::utc());
    let sessions = [described()];
    let snapshot = SessionListSnapshot::new(&sessions);

    assert_eq!(
        snapshot.render_text(),
        "[sessions] 1 saved\n - Session title\n   id=abc | 3 turns | Spanish | updated 1970-01-01 00:00:00.002 UTC\n"
    );
    assert_eq!(
        snapshot.render_json(),
        r#"{"kind":"sessions","count":1,"sessions":[{"id":"abc","title":"Session title","preview":"Session title\npreview line","workspace_root":"/tmp/workspace","origin_workspace_root":"/tmp/origin","created_at_ms":1,"updated_at_ms":2,"history_len":3,"conversation_language":"es"}]}"#
    );
}

#[test]
fn a_page_with_more_after_it_hands_back_the_command_that_gets_the_rest() {
    let _zone = pin_zone(Zone::utc());
    let sessions = [described()];
    let snapshot = SessionListSnapshot::new(&sessions).with_more(Continuation::From("v1:2:abc"));

    assert_eq!(
        snapshot.render_text(),
        "[sessions] 1 saved\n - Session title\n   id=abc | 3 turns | Spanish | updated 1970-01-01 00:00:00.002 UTC\n\
             [sessions] more saved sessions; continue with `trogonai-agent sessions --cursor v1:2:abc`\n"
    );
    assert_eq!(
        snapshot.render_json(),
        r#"{"kind":"sessions","count":1,"has_more":true,"next_cursor":"v1:2:abc","sessions":[{"id":"abc","title":"Session title","preview":"Session title\npreview line","workspace_root":"/tmp/workspace","origin_workspace_root":"/tmp/origin","created_at_ms":1,"updated_at_ms":2,"history_len":3,"conversation_language":"es"}]}"#
    );
}

#[test]
fn a_listing_of_every_project_offers_a_next_page_of_every_project() {
    let sessions = [described()];
    let snapshot = SessionListSnapshot::new(&sessions)
        .with_more(Continuation::From("v1:2:abc"))
        .for_scope(SessionListScope::AllWorkspaces);

    assert!(
        snapshot
            .render_text()
            .contains("continue with `trogonai-agent sessions --all --cursor v1:2:abc`")
    );
}

#[test]
fn a_page_with_more_and_nowhere_to_continue_from_offers_no_command_at_all() {
    let snapshot = SessionListSnapshot::new(&[])
        .with_more(Continuation::Unavailable)
        .with_skipped_invalid(3);

    let text = snapshot.render_text();
    assert!(text.contains("[sessions] more saved sessions\n"));
    assert!(
        !text.contains("--cursor"),
        "an empty cursor must not offer a continuation command"
    );
    assert_eq!(
        snapshot.render_json(),
        r#"{"kind":"sessions","count":0,"skipped_invalid":3,"has_more":true,"next_cursor":null,"sessions":[]}"#
    );
}

#[test]
fn a_store_with_nothing_in_it_says_that_rather_than_printing_a_heading() {
    let snapshot = SessionListSnapshot::new(&[]);

    assert_eq!(snapshot.render_text(), "[sessions] no saved sessions\n");
    assert_eq!(snapshot.render_json(), r#"{"kind":"sessions","count":0,"sessions":[]}"#);
}

#[test]
fn a_page_whose_every_session_was_unreadable_says_that_instead_of_nothing() {
    let snapshot = SessionListSnapshot::new(&[]).with_skipped_invalid(2);

    assert_eq!(
        snapshot.render_text(),
        "[sessions] no readable saved sessions\n\
             [sessions] warning: skipped 2 unreadable saved sessions; run `trogonai-agent doctor` for recovery guidance\n"
    );
    assert_eq!(
        snapshot.render_json(),
        r#"{"kind":"sessions","count":0,"skipped_invalid":2,"sessions":[]}"#
    );
}

#[test]
fn one_unreadable_session_is_counted_in_the_singular() {
    let sessions = [described()];
    let snapshot = SessionListSnapshot::new(&sessions).with_skipped_invalid(1);

    assert!(
        snapshot
            .render_text()
            .contains("skipped 1 unreadable saved session; run")
    );
}

#[test]
fn a_session_on_its_own_renders_the_way_the_contract_renders_it() {
    let summary = described();
    let mut summary = summary;
    summary.preview = Some("Session preview".to_owned());
    let snapshot = SessionSummarySnapshot::new(&summary);

    assert_eq!(
        snapshot.render_text(),
        "[session] abc\ncreated_at_ms: 1\nupdated_at_ms: 2\nlanguage: es\nhistory_len: 3\n"
    );
    assert_eq!(
        snapshot.render_json(),
        r#"{"kind":"session_summary","id":"abc","title":"Session title","preview":"Session preview","workspace_root":"/tmp/workspace","origin_workspace_root":"/tmp/origin","created_at_ms":1,"updated_at_ms":2,"history_len":3,"conversation_language":"es"}"#
    );
}

#[test]
fn a_session_from_before_titles_existed_is_still_shown_with_one() {
    let summary = undescribed();

    assert_eq!(
        SessionSummarySnapshot::new(&summary).render_json(),
        r#"{"kind":"session_summary","id":"old-session","title":"Untitled session","preview":null,"workspace_root":null,"origin_workspace_root":null,"created_at_ms":1,"updated_at_ms":2,"history_len":1,"conversation_language":"en"}"#
    );
}

#[test]
fn a_migration_renders_the_way_the_contract_renders_it() {
    let result = SessionMigrationResult {
        session_id: session_id("session.v3"),
        source_schema_version: 2,
        source_bytes: 4096,
        status: SessionMigrationStatus::Migrated,
    };
    let snapshot = SessionMigrationSnapshot::new(&result);

    assert_eq!(
        snapshot.render_text(),
        "[session migration] session.v3\nstatus: migrated\nsource_schema_version: 2\nsource_bytes: 4096\n"
    );
    assert_eq!(
        snapshot.render_json(),
        r#"{"kind":"session_migration","id":"session.v3","status":"migrated","source_schema_version":2,"source_bytes":4096}"#
    );
}

#[test]
fn a_session_that_needed_no_migration_says_so() {
    let result = SessionMigrationResult {
        session_id: session_id("session.v3"),
        source_schema_version: 3,
        source_bytes: 0,
        status: SessionMigrationStatus::AlreadyCurrent,
    };

    assert!(
        SessionMigrationSnapshot::new(&result)
            .render_text()
            .contains("status: already_current")
    );
}

fn recovery(recovered: &str, status: SessionRecoveryStatus) -> SessionRecoveryResult {
    SessionRecoveryResult {
        source_session_id: session_id("source-session"),
        recovered_session_id: session_id(recovered),
        history_len: 4,
        status,
    }
}

#[test]
fn a_recovery_renders_the_way_the_contract_renders_it() {
    let result = recovery("recovered-session", SessionRecoveryStatus::Recovered);
    let snapshot = SessionRecoverySnapshot::new(&result);

    assert_eq!(
        snapshot.render_text(),
        "[session recovery] copied source-session to recovered-session\n\
             history_turns: 4\nresume: trogonai-agent --resume recovered-session\n"
    );
    assert_eq!(
        snapshot.render_json(),
        r#"{"kind":"session_recovery","source_id":"source-session","recovered_id":"recovered-session","status":"recovered","history_turns":4}"#
    );
}

#[test]
fn a_recovery_that_could_not_vouch_for_its_artifacts_says_so_before_offering_to_resume() {
    let result = recovery(
        "partial-session",
        SessionRecoveryStatus::RecoveredWithUnverifiedArtifacts,
    );
    let snapshot = SessionRecoverySnapshot::new(&result);

    assert_eq!(
        snapshot.render_text(),
        "[session recovery] copied source-session to partial-session\n\
             history_turns: 4\n\
             warning: legacy command artifacts could not be authenticated\n\
             resume: trogonai-agent --resume partial-session\n"
    );
    assert_eq!(
        snapshot.render_json(),
        r#"{"kind":"session_recovery","source_id":"source-session","recovered_id":"partial-session","status":"recovered_with_unverified_artifacts","history_turns":4}"#
    );
}

#[test]
fn a_recovery_trogonai_cannot_confirm_says_the_damaged_session_is_untouched() {
    let result = recovery("target-session", SessionRecoveryStatus::Indeterminate);
    let snapshot = SessionRecoverySnapshot::new(&result);

    assert_eq!(
        snapshot.render_text(),
        "[session recovery] could not confirm target target-session\n\
             source: source-session (unchanged)\n\
             resolve: trogonai-agent --resume target-session\n\
             inspect: trogonai-agent doctor\n"
    );
    assert_eq!(
        snapshot.render_json(),
        r#"{"kind":"session_recovery","source_id":"source-session","recovered_id":"target-session","status":"indeterminate","history_turns":4}"#
    );
}

#[test]
fn the_same_snapshot_answers_to_both_formats() {
    let sessions = [described()];
    let snapshot = SessionListSnapshot::new(&sessions);

    assert_eq!(snapshot.render(OutputFormat::Text), snapshot.render_text());
    assert_eq!(snapshot.render(OutputFormat::Json), snapshot.render_json());
}

#[test]
fn a_session_without_a_title_is_still_listed_with_one() {
    let _zone = pin_zone(Zone::utc());
    let sessions = [undescribed()];
    let snapshot = SessionListSnapshot::new(&sessions);

    assert_eq!(
        snapshot.render_text(),
        "[sessions] 1 saved\n - Untitled session\n   id=old-session | 1 turn | English | updated 1970-01-01 00:00:00.002 UTC\n"
    );
}

#[test]
fn an_undetermined_script_is_named_the_way_a_person_reads_it() {
    let _zone = pin_zone(Zone::utc());
    let mut summary = undescribed();
    summary.id = session_id("legacy");
    summary.history_len = 1;
    summary.conversation_language = ConversationLanguage::new("und-Latn").expect("a script tag");
    let sessions = [summary];
    let snapshot = SessionListSnapshot::new(&sessions);

    assert_eq!(
        snapshot.render_text(),
        "[sessions] 1 saved\n - Untitled session\n   id=legacy | 1 turn | Latin script | updated 1970-01-01 00:00:00.002 UTC\n"
    );
}

#[test]
fn terminal_controls_in_a_title_are_visibly_escaped() {
    let _zone = pin_zone(Zone::utc());
    let mut summary = undescribed();
    summary.id = session_id("hostile-title");
    summary.title = Some("\u{1b}[2Jbreak\nnext".to_owned());
    summary.history_len = 0;
    summary.conversation_language = ConversationLanguage::default();
    let sessions = [summary];
    let snapshot = SessionListSnapshot::new(&sessions);

    assert_eq!(
        snapshot.render_text(),
        "[sessions] 1 saved\n - \\x1b[2Jbreak\\x0anext\n   id=hostile-title | 0 turns | updated 1970-01-01 00:00:00.002 UTC\n"
    );
}

#[test]
fn terminal_controls_in_an_unknown_language_tag_are_visibly_escaped() {
    let _zone = pin_zone(Zone::utc());
    let mut summary = undescribed();
    summary.id = session_id("hostile-language");
    summary.history_len = 0;
    summary.conversation_language = ConversationLanguage::new("\u{1b}[2J").expect("a hostile tag");
    let sessions = [summary];
    let snapshot = SessionListSnapshot::new(&sessions);

    assert_eq!(
        snapshot.render_text(),
        "[sessions] 1 saved\n - Untitled session\n   id=hostile-language | 0 turns | \\x1b[2J | updated 1970-01-01 00:00:00.002 UTC\n"
    );
}
