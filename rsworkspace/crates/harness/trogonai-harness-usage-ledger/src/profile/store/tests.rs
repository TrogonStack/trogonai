use std::sync::Arc;

use super::*;
use futures_executor::block_on;
use std::time::Duration;
use trogonai_harness_host::memory::{FixedClock, FixedTimer};
use trogonai_harness_host::private_state::memory::MemoryPrivateDir;
use trogonai_harness_types::{GatewayTimestamp, GenerationCost, GenerationTokens, ModelId};

const DAY_MS: i64 = 24 * 60 * 60 * 1000;
const NOW_MS: i64 = 100 * DAY_MS;

fn home() -> (Arc<MemoryPrivateDir>, PrivateStore) {
    let dir = MemoryPrivateDir::with_mode(Mode::PRIVATE_DIR);
    (Arc::clone(&dir), PrivateStore::new(dir))
}

fn at(now_ms: i64) -> (FixedClock, FixedTimer) {
    let clock = FixedClock::new();
    clock.advance(Duration::from_millis(
        u64::try_from(now_ms).expect("a moment after the epoch"),
    ));
    let timer = FixedTimer::on(clock.clone());
    (clock, timer)
}

fn written_ledger(home: &PrivateStore) -> Option<String> {
    block_on(async {
        let profile = home.handle().open_child_dir(&profile_name()).await.ok()??;
        let file = profile.open_child_file(&usage_name()).await.ok()??;
        let bytes = file.read_all(MAX_FILE_BYTES).await.ok()?;
        Some(String::from_utf8(bytes).expect("a ledger trogonai wrote"))
    })
}

fn spend(store: &mut Store, event: &ProfileEvent, now_ms: i64) -> AppendOutcome {
    let (clock, timer) = at(now_ms);
    block_on(store.append_event(event, &clock, &timer, &CancelToken::new())).expect("a ledger trogonai can write")
}

fn index_from_loaded(loaded: &Loaded) -> RecordIndex {
    let mut index = RecordIndex {
        coverage_started_at: loaded.coverage_started_at,
        record_count: loaded.record_count,
        ..RecordIndex::default()
    };
    for fact in &loaded.facts {
        keep_variant(&mut index.facts, &mut index.fact_indexes, fact.id.clone(), fact.clone());
    }
    index
}

fn index_with_facts(facts: Vec<GenerationRecord>) -> RecordIndex {
    let mut index = RecordIndex {
        coverage_started_at: Some(UnixMillis::new(NOW_MS)),
        facts: Vec::new(),
        fact_indexes: HashMap::new(),
        record_count: facts.len() + 1,
        boundary: 0,
        tail_sample: [0; TAIL_SAMPLE_BYTES],
        tail_sample_len: 0,
        incremental_absorbs: 0,
    };
    for fact in facts {
        keep_variant(&mut index.facts, &mut index.fact_indexes, fact.id.clone(), fact);
    }
    index
}

#[test]
fn the_first_thing_a_profile_spends_brings_the_ledger_into_being() {
    let (_dir, store) = home();
    let mut ledger_store = block_on(Store::open(&store)).expect("a profile that is not there");
    let event = ProfileEvent::Generation(fact('A', NOW_MS, 0.25));

    let outcome = spend(&mut ledger_store, &event, NOW_MS);

    assert_eq!(outcome, AppendOutcome::Appended);
    let written = written_ledger(&store).expect("a ledger was written");
    let lines: Vec<&str> = written.lines().collect();
    assert_eq!(lines.len(), 2, "coverage is written before the first record");
    assert!(lines[0].contains("\"kind\":\"coverage\""));
    assert!(lines[1].contains("\"kind\":\"generation\""));
}

#[test]
fn a_second_record_lands_after_the_first_without_rewriting_it() {
    let (_dir, store) = home();
    let mut ledger_store = block_on(Store::open(&store)).expect("a profile that is not there");
    let first = ProfileEvent::Generation(fact('A', NOW_MS, 0.25));
    let second = ProfileEvent::Generation(fact('B', NOW_MS, 0.50));

    spend(&mut ledger_store, &first, NOW_MS);
    let opening = written_ledger(&store).expect("a ledger was written");
    spend(&mut ledger_store, &second, NOW_MS);

    let written = written_ledger(&store).expect("a ledger was written");
    assert!(written.starts_with(&opening), "what was there was left alone");
    assert_eq!(written.lines().count(), 3);
}

#[test]
fn the_same_spending_written_down_twice_is_written_down_once() {
    let (_dir, store) = home();
    let mut ledger_store = block_on(Store::open(&store)).expect("a profile that is not there");
    let event = ProfileEvent::Generation(fact('A', NOW_MS, 0.25));

    spend(&mut ledger_store, &event, NOW_MS);
    let outcome = spend(&mut ledger_store, &event, NOW_MS);

    assert_eq!(outcome, AppendOutcome::Duplicate);
    assert_eq!(written_ledger(&store).expect("a ledger").lines().count(), 2);
}

#[test]
fn what_was_written_is_what_is_read_back() {
    let (_dir, store) = home();
    let mut ledger_store = block_on(Store::open(&store)).expect("a profile that is not there");
    let spent = fact('A', NOW_MS, 0.25);
    spend(&mut ledger_store, &ProfileEvent::Generation(spent.clone()), NOW_MS);

    let (clock, timer) = at(NOW_MS);
    let loaded = block_on(ledger_store.load(&clock, &timer, &CancelToken::new())).expect("a ledger trogonai wrote");

    assert_eq!(loaded.facts, vec![spent]);
    assert_eq!(loaded.coverage_started_at, Some(UnixMillis::new(NOW_MS)));
    assert_eq!(loaded.record_count, 2);
}

#[test]
fn a_profile_that_is_not_there_reads_as_nothing_spent_and_stays_not_there() {
    let (dir, store) = home();
    let mut ledger_store = block_on(Store::open(&store)).expect("a profile that is not there");

    let (clock, timer) = at(NOW_MS);
    let loaded =
        block_on(ledger_store.load(&clock, &timer, &CancelToken::new())).expect("nothing to read is not a failure");

    assert_eq!(loaded, Loaded::default());
    assert!(dir.names().is_empty(), "reading created nothing");
}

#[test]
fn a_record_some_process_died_partway_through_is_dropped() {
    let (dir, store) = home();
    let profile = dir.put_dir(Profile::DIR_NAME, Mode::PRIVATE_DIR);
    let mut opening = String::new();
    write_coverage(&mut opening, UnixMillis::new(NOW_MS));
    opening.push_str("{\"schema_version\":1,\"kind\":\"gener");
    profile.put_file(Profile::USAGE_FILE, opening.into_bytes(), Mode::PRIVATE_FILE);
    let mut ledger_store = block_on(Store::open(&store)).expect("a profile that is there");

    spend(
        &mut ledger_store,
        &ProfileEvent::Generation(fact('A', NOW_MS, 0.25)),
        NOW_MS,
    );

    let written = written_ledger(&store).expect("a ledger was written");
    let lines: Vec<&str> = written.lines().collect();
    assert_eq!(lines.len(), 2);
    assert!(lines[0].contains("\"kind\":\"coverage\""));
    assert!(lines[1].contains("\"kind\":\"generation\""));
    assert!(
        !written.contains("\"gener\""),
        "the fragment is gone rather than left in the middle"
    );
}

#[test]
fn a_fragment_is_dropped_even_when_the_event_is_already_there() {
    let (dir, store) = home();
    let profile = dir.put_dir(Profile::DIR_NAME, Mode::PRIVATE_DIR);
    let spent = fact('A', NOW_MS, 0.25);
    let mut opening = [coverage_line(NOW_MS), generation_line(&spent)].concat();
    opening.push_str("{\"schema_version\":1,\"kind\":\"gener");
    profile.put_file(Profile::USAGE_FILE, opening.into_bytes(), Mode::PRIVATE_FILE);
    let mut ledger_store = block_on(Store::open(&store)).expect("a profile that is there");

    let outcome = spend(&mut ledger_store, &ProfileEvent::Generation(spent.clone()), NOW_MS);

    assert_eq!(outcome, AppendOutcome::Duplicate);
    assert_eq!(
        written_ledger(&store).expect("a ledger was written"),
        [coverage_line(NOW_MS), generation_line(&spent)].concat()
    );
    let (clock, timer) = at(NOW_MS);
    let loaded = block_on(ledger_store.load(&clock, &timer, &CancelToken::new())).expect("a whole ledger");
    assert_eq!(loaded.facts, vec![spent]);
}

#[test]
fn a_ledger_anybody_could_read_is_not_read() {
    let (dir, store) = home();
    let profile = dir.put_dir(Profile::DIR_NAME, Mode::PRIVATE_DIR);
    profile.put_file(Profile::USAGE_FILE, b"".to_vec(), Mode::new(0o644));
    let mut ledger_store = block_on(Store::open(&store)).expect("a profile that is there");

    let (clock, timer) = at(NOW_MS);
    let refused = block_on(ledger_store.load(&clock, &timer, &CancelToken::new()))
        .expect_err("a ledger anybody could have written");

    assert_eq!(refused, LedgerError::PermissionsUnsupported);
}

#[test]
fn a_profile_directory_anybody_could_read_is_not_used() {
    let (dir, store) = home();
    dir.put_dir(Profile::DIR_NAME, Mode::new(0o755));
    let mut ledger_store = block_on(Store::open(&store)).expect("a profile that is there");

    let (clock, timer) = at(NOW_MS);
    let refused = block_on(ledger_store.load(&clock, &timer, &CancelToken::new()))
        .expect_err("a profile directory anybody could read");

    assert_eq!(refused, LedgerError::PermissionsUnsupported);
}

#[test]
fn a_writer_that_will_not_let_go_is_waited_for_and_then_refused() {
    let (dir, store) = home();
    let profile = dir.put_dir(Profile::DIR_NAME, Mode::PRIVATE_DIR);
    profile.put_file(USAGE_LOCK_FILE, Vec::new(), Mode::PRIVATE_FILE);
    profile.hold_lock(USAGE_LOCK_FILE);
    let mut ledger_store = block_on(Store::open(&store)).expect("a profile that is there");

    let (clock, timer) = at(NOW_MS);
    let refused = block_on(ledger_store.append_event(
        &ProfileEvent::Generation(fact('A', NOW_MS, 0.25)),
        &clock,
        &timer,
        &CancelToken::new(),
    ))
    .expect_err("somebody else is writing");

    assert_eq!(refused, LedgerError::Busy);
}

fn id(suffix: char) -> GenerationId {
    let mut raw = String::from("gen_");
    raw.push_str(&"0".repeat(25));
    raw.push(suffix);
    GenerationId::parse(&raw).expect("a generation id")
}

fn fact(suffix: char, created_at_ms: i64, cost: f64) -> GenerationRecord {
    GenerationRecord {
        id: id(suffix),
        created_at: GatewayTimestamp::from_millis(created_at_ms),
        model: ModelId::new("anthropic/claude-opus-4").expect("a model id"),
        cost: GenerationCost::new(cost).expect("a cost"),
        tokens: GenerationTokens::new(120, 40, 8, 4, Some(16)).expect("token counts"),
        billable_web_search_calls: 2,
    }
}

fn ledger(records: &[String]) -> Vec<u8> {
    records.concat().into_bytes()
}

fn coverage_line(started_at_ms: i64) -> String {
    let mut out = String::new();
    write_coverage(&mut out, UnixMillis::new(started_at_ms));
    out
}

fn generation_line(fact: &GenerationRecord) -> String {
    let mut out = String::new();
    write_generation(&mut out, fact);
    out
}

#[test]
fn what_is_written_is_what_is_read_back() {
    let coverage = coverage_line(NOW_MS);
    assert_eq!(
        coverage,
        format!("{{\"schema_version\":1,\"kind\":\"coverage\",\"started_at_ms\":{NOW_MS}}}\n")
    );
    assert_eq!(
        parse_record(coverage.trim_end().as_bytes()).expect("a coverage record"),
        ParsedRecord::Coverage(UnixMillis::new(NOW_MS))
    );

    let spent = fact('A', NOW_MS, 0.25);
    assert_eq!(
        parse_record(generation_line(&spent).trim_end().as_bytes()).expect("a generation record"),
        ParsedRecord::Generation(spent.clone())
    );

    assert_eq!(
        serialize_event(&ProfileEvent::Generation(spent.clone())).expect("a line"),
        generation_line(&spent)
    );

    assert_eq!(
        event_timestamp(&ProfileEvent::Generation(spent)),
        UnixMillis::new(NOW_MS)
    );
}

#[test]
fn a_line_that_is_not_a_record_is_not_read_as_one() {
    for line in [
        "",
        "not json",
        "[]",
        "\"coverage\"",
        "{\"schema_version\":2,\"kind\":\"coverage\",\"started_at_ms\":1}",
        "{\"schema_version\":\"1\",\"kind\":\"coverage\",\"started_at_ms\":1}",
        "{\"schema_version\":1.0,\"kind\":\"coverage\",\"started_at_ms\":1}",
        "{\"schema_version\":1,\"started_at_ms\":1}",
        "{\"schema_version\":1,\"kind\":7,\"started_at_ms\":1}",
        "{\"schema_version\":1,\"kind\":\"weather\",\"started_at_ms\":1}",
        "{\"schema_version\":1,\"kind\":\"coverage\",\"started_at_ms\":-1}",
        "{\"schema_version\":1,\"kind\":\"coverage\",\"started_at_ms\":1,\"extra\":2}",
        "{\"schema_version\":1,\"kind\":\"coverage\"}",
        "{\"schema_version\":1,\"kind\":\"pending\",\"id\":\"gen_00000000000000000000000000\",\"observed_at_ms\":1}",
        "{\"schema_version\":1,\"kind\":\"incident\",\"occurred_at_ms\":1,\"completeness\":\"incomplete\"}",
        "{\"schema_version\":1,\"kind\":\"generation\",\"fact\":{}}",
        "{\"schema_version\":1,\"kind\":\"generation\"}",
    ] {
        assert_eq!(parse_record(line.as_bytes()), Err(StoreError::Invalid), "{line}");
    }
}

#[test]
fn nothing_is_watched_before_the_ledger_says_it_started_watching() {
    let spent = fact('A', NOW_MS, 0.25);
    assert_eq!(
        load_from_bytes(&ledger(&[generation_line(&spent)])),
        Err(StoreError::Invalid)
    );

    let with_coverage = load_from_bytes(&ledger(&[coverage_line(NOW_MS), generation_line(&spent)])).expect("a ledger");
    assert_eq!(with_coverage.facts, vec![spent]);
    assert_eq!(with_coverage.record_count, 2);
}

#[test]
fn a_ledger_cut_off_partway_through_a_record_is_not_read() {
    assert_eq!(load_from_bytes(&[]), Ok(Loaded::default()));

    let mut truncated = ledger(&[coverage_line(NOW_MS)]);
    truncated.pop();
    assert_eq!(load_from_bytes(&truncated), Err(StoreError::Incomplete));

    assert_eq!(
        load_from_bytes(&vec![b'\n'; MAX_FILE_BYTES + 1]),
        Err(StoreError::CapacityExceeded)
    );

    let overlong = format!("{}{}\n", "x".repeat(MAX_RECORD_BYTES), "y");
    assert_eq!(load_from_bytes(overlong.as_bytes()), Err(StoreError::CapacityExceeded));
}

#[test]
fn a_record_repeated_byte_for_byte_is_one_record() {
    let spent = fact('A', NOW_MS, 0.25);
    let loaded = load_from_bytes(&ledger(&[
        coverage_line(NOW_MS),
        coverage_line(NOW_MS),
        generation_line(&spent),
        generation_line(&spent),
    ]))
    .expect("a ledger");

    assert_eq!(loaded.coverage_started_at, Some(UnixMillis::new(NOW_MS)));
    assert_eq!(loaded.facts, vec![spent.clone()]);
    assert_eq!(loaded.record_count, 4);

    assert_eq!(
        classify_event(&index_from_loaded(&loaded), &ProfileEvent::Generation(spent)),
        AppendDecision {
            outcome: AppendOutcome::Duplicate,
            write: false,
        }
    );
}

#[test]
fn a_ledger_that_disagrees_with_itself_about_coverage_is_not_a_ledger() {
    assert_eq!(
        load_from_bytes(&ledger(&[coverage_line(NOW_MS), coverage_line(NOW_MS + 1)])),
        Err(StoreError::Invalid)
    );
}

#[test]
fn two_accounts_of_one_generation_are_both_kept_and_a_third_is_not() {
    let first = fact('A', NOW_MS, 0.25);
    let second = fact('A', NOW_MS, 0.50);
    let third = fact('A', NOW_MS, 0.75);
    let loaded = load_from_bytes(&ledger(&[
        coverage_line(NOW_MS),
        generation_line(&first),
        generation_line(&second),
        generation_line(&third),
        generation_line(&first),
    ]))
    .expect("a ledger");

    assert_eq!(loaded.facts, vec![first.clone(), second.clone()]);

    assert_eq!(
        classify_event(&index_from_loaded(&loaded), &ProfileEvent::Generation(first.clone())),
        AppendDecision {
            outcome: AppendOutcome::Duplicate,
            write: false,
        }
    );
    assert_eq!(
        classify_event(&index_from_loaded(&loaded), &ProfileEvent::Generation(third.clone())),
        AppendDecision {
            outcome: AppendOutcome::Conflict,
            write: false,
        }
    );
    assert_eq!(
        classify_event(
            &index_with_facts(vec![first.clone()]),
            &ProfileEvent::Generation(second.clone())
        ),
        AppendDecision {
            outcome: AppendOutcome::Conflict,
            write: true,
        }
    );
    assert_eq!(
        classify_event(
            &index_with_facts(Vec::new()),
            &ProfileEvent::Generation(fact('C', NOW_MS, 0.0))
        ),
        AppendDecision {
            outcome: AppendOutcome::Appended,
            write: true,
        }
    );
}

#[test]
fn an_event_a_report_could_not_account_for_is_refused() {
    assert_eq!(
        validate_event(&ProfileEvent::Generation(fact('A', NOW_MS, 0.25))),
        Ok(())
    );
    assert_eq!(
        validate_event(&ProfileEvent::Generation(fact('A', -1, 0.25))),
        Err(StoreError::Invalid)
    );
}

#[test]
fn what_has_expired_is_what_a_compaction_drops() {
    let old = NOW_MS - RETENTION_MS - 1;
    let kept_fact = fact('A', NOW_MS, 0.25);
    let expired_fact = fact('B', old, 0.25);

    let loaded = load_from_bytes(&ledger(&[
        coverage_line(1),
        generation_line(&kept_fact),
        generation_line(&expired_fact),
    ]))
    .expect("a ledger");

    let index = index_from_loaded(&loaded);
    assert!(has_expired_records(&index, NOW_MS));
    assert_eq!(retained_record_count(&index, NOW_MS), 2);

    let mut retained = String::new();
    write_retained_records(&mut retained, &index, NOW_MS);
    assert_eq!(retained, [coverage_line(1), generation_line(&kept_fact)].concat());

    let compacted = load_from_bytes(retained.as_bytes()).expect("a ledger");
    assert_eq!(compacted.record_count, 2);
    assert!(!has_expired_records(&index_from_loaded(&compacted), NOW_MS));
}

#[test]
fn the_moment_before_which_a_record_may_be_dropped_never_precedes_the_epoch() {
    assert_eq!(retention_cutoff(NOW_MS), NOW_MS - RETENTION_MS);
    assert_eq!(retention_cutoff(i64::MIN), 0);
    assert_eq!(retention_cutoff(0), -RETENTION_MS);
}

#[test]
fn an_ordinary_append_does_not_rewrite_the_file() {
    let fresh = load_from_bytes(&ledger(&[
        coverage_line(NOW_MS),
        generation_line(&fact('A', NOW_MS, 0.25)),
    ]))
    .expect("a ledger");

    let fresh_index = index_from_loaded(&fresh);
    assert!(!should_compact_before_append(1024, 2, 1, &fresh_index, NOW_MS));
    assert!(!should_compact_after_append(1024, &fresh_index, NOW_MS, NOW_MS, false));

    assert!(!should_compact_before_append(
        MAX_FILE_BYTES as u64 + 1,
        2,
        1,
        &fresh_index,
        NOW_MS
    ));
    assert!(!should_compact_after_append(
        COMPACTION_THRESHOLD_BYTES + 1,
        &fresh_index,
        NOW_MS,
        NOW_MS,
        false
    ));

    let stale = load_from_bytes(&ledger(&[coverage_line(1), generation_line(&fact('A', 1, 0.25))])).expect("a ledger");
    let stale_index = index_from_loaded(&stale);

    assert!(should_compact_before_append(
        MAX_FILE_BYTES as u64 + 1,
        2,
        1,
        &stale_index,
        NOW_MS
    ));
    assert!(should_compact_before_append(1024, MAX_RECORDS, 1, &stale_index, NOW_MS));
    assert!(should_compact_after_append(
        COMPACTION_THRESHOLD_BYTES + 1,
        &stale_index,
        NOW_MS,
        NOW_MS,
        false
    ));
    assert!(!should_compact_after_append(
        COMPACTION_THRESHOLD_BYTES + 1,
        &stale_index,
        NOW_MS,
        NOW_MS,
        true
    ));
    assert!(should_compact_after_append(
        COMPACTION_THRESHOLD_BYTES + 1,
        &fresh_index,
        1,
        NOW_MS,
        false
    ));
}

#[test]
fn a_ledger_holds_only_so_many_records() {
    assert_eq!(checked_record_count(1, 2), Ok(3));
    assert_eq!(checked_record_count(MAX_RECORDS, 0), Ok(MAX_RECORDS));
    assert_eq!(checked_record_count(MAX_RECORDS, 1), Err(StoreError::CapacityExceeded));
    assert_eq!(checked_record_count(usize::MAX, 1), Err(StoreError::CapacityExceeded));
    assert!(checked_record_count(MAX_RECORDS, 0).is_ok());
    assert!(checked_record_count(MAX_RECORDS, 1).is_err());
}

/// The profile directory's name, which the runtime chose, and which is therefore a name.
fn profile_name() -> LeafName {
    LeafName::new(Profile::DIR_NAME).expect("a name trogonai chose itself is a leaf name")
}
