use futures_executor::block_on;
use trogonai_harness_host::Mode;
use trogonai_harness_host::private_state::memory::MemoryPrivateDir;

use super::*;

fn session_dir() -> (std::sync::Arc<MemoryPrivateDir>, PrivateStore) {
    let dir = MemoryPrivateDir::with_mode(Mode::PRIVATE_DIR);
    let store = PrivateStore::new(dir.clone());
    (dir, store)
}

fn session(id: &str) -> SessionId {
    SessionId::new(id).expect("a well-formed session id")
}

fn capture() -> Capture {
    Capture {
        terminal_rows: NonZeroU16::new(24).expect("a terminal has rows"),
        terminal_cols: NonZeroU16::new(80).expect("a terminal has columns"),
        complete: true,
    }
}

fn boundary(generation: u8, seq: u64, event_log_bytes: u64) -> Boundary {
    Boundary {
        log_generation: LogGeneration::from_bytes([generation; LogGeneration::BYTES]),
        seq,
        event_log_bytes,
    }
}

fn view(text: &str) -> View {
    View {
        session_id: session("r-session"),
        boundary: boundary(0x2a, 42, 4096),
        capture: capture(),
        text: text.to_owned(),
    }
}

#[test]
fn a_cached_screen_comes_back_saying_what_it_was_written_saying() {
    let source = view("restored tail\n● 2 tool calls\n");

    let encoded = source.encode().expect("the screen can be stored");
    let decoded = View::decode(&encoded).expect("it reads back");

    assert_eq!(decoded, source);
}

#[test]
fn a_screen_is_only_repainted_into_the_terminal_it_was_painted_for() {
    assert!(capture().can_paint_at(24, 80));
    assert!(!capture().can_paint_at(23, 80));
    assert!(!capture().can_paint_at(24, 79));
}

#[test]
fn a_screen_nobody_finished_painting_is_never_repainted() {
    let half_painted = Capture {
        complete: false,
        ..capture()
    };

    assert!(!half_painted.can_paint_at(24, 80));
}

#[test]
fn the_colours_a_screen_was_painted_in_survive_being_cached() {
    let styled = "\x1b[0m\x1b[1m\x1b[3m\x1b[31m\x1b[38;2;1;2;3m\x1b[48;5;245mgray\x1b[0m\n";
    let source = view(styled);

    let encoded = source.encode().expect("the screen can be stored");

    assert_eq!(View::decode(&encoded).expect("it reads back").text, styled);
}

#[test]
fn a_screen_that_could_clear_the_terminal_is_not_cached() {
    assert_eq!(view("unsafe\x1b[2J").encode(), Err(ResumeViewError::Invalid));
}

#[test]
fn a_screen_that_could_open_a_link_is_not_cached() {
    assert_eq!(
        view("unsafe\x1b]8;;https://example.com\x1b\\link").encode(),
        Err(ResumeViewError::Invalid)
    );
}

#[test]
fn a_colour_outside_the_range_a_colour_has_is_not_a_colour() {
    assert_eq!(view("unsafe\x1b[38;5;999m").encode(), Err(ResumeViewError::Invalid));
}

#[test]
fn a_sequence_saying_two_things_at_once_is_not_one_of_the_allowed_ones() {
    assert_eq!(view("unsafe\x1b[0;31m").encode(), Err(ResumeViewError::Invalid));
}

#[test]
fn a_screen_showing_nothing_but_blank_lines_is_not_worth_caching() {
    assert_eq!(view("\n\n").encode(), Err(ResumeViewError::Invalid));
}

#[test]
fn a_screen_larger_than_one_may_be_is_refused_as_too_large() {
    assert_eq!(
        view(&"x".repeat(MAX_TEXT_BYTES + 1)).encode(),
        Err(ResumeViewError::TooLarge)
    );
}

#[test]
fn a_screen_taken_where_the_reader_is_resuming_from_is_the_one_to_show() {
    let stored = view("cached session tail\n");
    let at = stored.boundary;

    assert!(matches!(
        stored.classify(&session("r-session"), &at),
        LoadOutcome::Exact(_)
    ));
}

#[test]
fn a_screen_taken_earlier_in_the_same_log_is_still_worth_showing_first() {
    let stored = view("cached session tail\n");
    let advanced = boundary(0x2a, 43, 4160);

    assert!(matches!(
        stored.classify(&session("r-session"), &advanced),
        LoadOutcome::Older(_)
    ));
}

#[test]
fn a_screen_from_further_on_than_the_log_has_got_is_stale() {
    let stored = view("cached session tail\n");

    assert_eq!(
        stored
            .clone()
            .classify(&session("r-session"), &boundary(0x2a, 41, 4096)),
        LoadOutcome::Stale
    );
    assert_eq!(
        stored.classify(&session("r-session"), &boundary(0x2a, 42, 4095)),
        LoadOutcome::Stale
    );
}

#[test]
fn a_screen_from_another_run_of_the_log_is_stale() {
    let stored = view("cached session tail\n");
    let other_run = boundary(0x2b, 42, 4096);

    assert_eq!(stored.classify(&session("r-session"), &other_run), LoadOutcome::Stale);
}

#[test]
fn a_screen_from_another_session_is_stale() {
    let stored = view("cached session tail\n");
    let at = stored.boundary;

    assert_eq!(stored.classify(&session("s-session"), &at), LoadOutcome::Stale);
}

#[test]
fn bytes_that_are_not_a_cached_screen_at_all_are_refused() {
    assert_eq!(View::decode(b"broken"), Err(ResumeViewError::Invalid));
}

#[test]
fn a_screen_cached_by_an_earlier_trogonai_is_refused_rather_than_read() {
    let mut encoded = view("cached session tail\n")
        .encode()
        .expect("the screen can be stored");
    encoded[MAGIC.len()] = SCHEMA_VERSION - 1;

    assert_eq!(View::decode(&encoded), Err(ResumeViewError::Invalid));
}

#[test]
fn a_screen_that_is_neither_finished_nor_unfinished_is_refused() {
    let mut encoded = view("cached session tail\n")
        .encode()
        .expect("the screen can be stored");
    encoded[MAGIC.len() + 1 + 2 + 2 + 2] = 2;

    assert_eq!(View::decode(&encoded), Err(ResumeViewError::Invalid));
}

#[test]
fn a_screen_with_bytes_left_over_after_it_is_refused() {
    let mut encoded = view("cached session tail\n")
        .encode()
        .expect("the screen can be stored");
    encoded.push(b'x');

    assert_eq!(View::decode(&encoded), Err(ResumeViewError::Invalid));
}

#[test]
fn a_screen_cached_at_the_place_being_resumed_from_is_the_one_to_repaint() {
    let (_dir, store) = session_dir();
    let source = view("restored tail\n");
    block_on(source.write(&store)).expect("a session directory takes its sidecar");

    let outcome = block_on(load_matching(&store, &session("r-session"), &boundary(0x2a, 42, 4096)));

    assert_eq!(outcome, LoadOutcome::Exact(source));
}

#[test]
fn a_cached_screen_from_earlier_in_the_log_reads_back_as_older() {
    let (_dir, store) = session_dir();
    let source = view("restored tail\n");
    block_on(source.write(&store)).expect("a session directory takes its sidecar");

    let outcome = block_on(load_matching(&store, &session("r-session"), &boundary(0x2a, 90, 8192)));

    assert_eq!(outcome, LoadOutcome::Older(source));
}

#[test]
fn a_screen_from_another_session_is_not_painted_over_this_one() {
    let (_dir, store) = session_dir();
    block_on(view("restored tail\n").write(&store)).expect("a directory that takes it");

    let outcome = block_on(load_matching(&store, &session("s-session"), &boundary(0x2a, 42, 4096)));

    assert_eq!(outcome, LoadOutcome::Stale);
}

#[test]
fn a_session_nobody_has_resumed_yet_has_no_cached_screen() {
    let (_dir, store) = session_dir();

    let outcome = block_on(load_matching(&store, &session("r-session"), &boundary(0x2a, 42, 4096)));

    assert_eq!(outcome, LoadOutcome::Missing);
}

#[test]
fn a_sidecar_anybody_else_can_read_is_not_trusted() {
    let (dir, store) = session_dir();
    let encoded = view("restored tail\n").encode().expect("a storable screen");
    dir.put_file(SIDECAR_FILE, encoded, Mode::new(0o644));

    let outcome = block_on(load_matching(&store, &session("r-session"), &boundary(0x2a, 42, 4096)));

    assert_eq!(outcome, LoadOutcome::Invalid);
}

#[test]
fn a_screen_trogonai_would_not_repaint_is_not_cached_either() {
    let (_dir, store) = session_dir();
    let escaping = View {
        text: "\u{1b}[2Jcleared".to_owned(),
        ..view("")
    };

    assert!(matches!(
        block_on(escaping.write(&store)),
        Err(WriteViewError::Unstorable(_))
    ));
    assert!(dir_is_empty(&store));
}

fn dir_is_empty(store: &PrivateStore) -> bool {
    block_on(store.handle().children())
        .expect("a directory that answers")
        .is_empty()
}
