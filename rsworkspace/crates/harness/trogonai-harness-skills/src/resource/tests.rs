use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, mpsc};

use futures_executor::block_on;
use trogonai_harness_config::context_limits::{Limit, LimitSource};
use trogonai_harness_host::memory::MemoryFileSystem;

use super::*;
use crate::hooked_directories::{HandleUse, HookedDirectories};

fn deploy() -> SkillDirectory {
    SkillDirectory::resolved(PathBuf::from("/work/.trogonai-agent/skills/deploy"))
}

fn bytes(max: usize) -> Resolved {
    Resolved {
        limit: Limit::Bytes(max),
        source: LimitSource::CommandLine,
    }
}

fn read(files: &MemoryFileSystem, resource: &str, limit: Resolved) -> SkillResourceRead {
    block_on(read_skill_resource(
        SkillHost::new(files, Some(files)),
        &deploy(),
        resource,
        limit,
        None,
    ))
    .expect("readable")
}

fn refusal(files: &MemoryFileSystem, resource: &str) -> SkillResourceError {
    block_on(read_skill_resource(
        SkillHost::new(files, Some(files)),
        &deploy(),
        resource,
        bytes(4096),
        None,
    ))
    .expect_err("refused")
}

#[test]
fn a_skill_reads_its_own_file_without_walking_to_it() {
    let files = MemoryFileSystem::new().with_file("/work/.trogonai-agent/skills/deploy/SKILL.md", "the whole skill\n");

    assert_eq!(read(&files, "SKILL.md", bytes(4096)).text, "the whole skill\n");
}

#[test]
fn a_resource_beneath_the_skill_is_reached_one_segment_at_a_time() {
    let files = MemoryFileSystem::new()
        .with_directory("/work/.trogonai-agent/skills/deploy/assets")
        .with_file("/work/.trogonai-agent/skills/deploy/assets/plan.md", "the plan\n");

    assert_eq!(read(&files, "assets/plan.md", bytes(4096)).text, "the plan\n");
}

#[test]
fn a_name_that_climbs_out_of_the_skill_is_refused_before_anything_is_opened() {
    let files = MemoryFileSystem::new().with_file("/work/.trogonai-agent/secrets.txt", "not yours\n");

    assert!(matches!(
        refusal(&files, "../secrets.txt"),
        SkillResourceError::InvalidPath
    ));
}

#[test]
fn a_name_that_starts_at_the_root_is_refused_rather_than_read() {
    let files = MemoryFileSystem::new().with_file("/etc/passwd", "not yours\n");

    assert!(matches!(
        refusal(&files, "/etc/passwd"),
        SkillResourceError::InvalidPath
    ));
}

#[test]
fn a_name_of_nothing_at_all_is_refused_rather_than_read_as_the_directory() {
    let files = MemoryFileSystem::new().with_directory("/work/.trogonai-agent/skills/deploy");

    assert!(matches!(refusal(&files, "   \n"), SkillResourceError::InvalidPath));
}

#[test]
fn a_link_along_the_way_is_refused_rather_than_followed_out_of_the_skill() {
    let files = MemoryFileSystem::new()
        .with_file("/elsewhere/secrets.txt", "not yours\n")
        .with_link("/work/.trogonai-agent/skills/deploy/assets", "/elsewhere");

    assert!(matches!(
        refusal(&files, "assets/secrets.txt"),
        SkillResourceError::InvalidPath
    ));
}

#[test]
fn a_name_that_reaches_a_directory_is_refused_rather_than_read_as_a_file() {
    let files = MemoryFileSystem::new().with_directory("/work/.trogonai-agent/skills/deploy/assets");

    assert!(matches!(refusal(&files, "assets"), SkillResourceError::NotAFile));
}

#[test]
fn a_resource_that_is_not_text_is_refused_rather_than_relayed() {
    let files =
        MemoryFileSystem::new().with_bytes("/work/.trogonai-agent/skills/deploy/logo.png", vec![0x89, 0xff, 0xfe]);

    assert!(matches!(refusal(&files, "logo.png"), SkillResourceError::Binary));
}

#[test]
fn a_resource_longer_than_the_ceiling_comes_back_cut_at_a_line() {
    let files =
        MemoryFileSystem::new().with_file("/work/.trogonai-agent/skills/deploy/SKILL.md", "first\nsecond\nthird\n");

    let read = read(&files, "SKILL.md", bytes(10));

    assert_eq!(read.text, "first\n");
    assert_eq!(read.observed_bytes, 19);
    assert!(read.is_partial());
}

#[test]
fn the_digest_covers_the_whole_file_so_an_edit_past_the_size_limit_still_changes_it() {
    let path = "/work/.trogonai-agent/skills/deploy/SKILL.md";
    let original = "shown line\nhidden tail one\n";
    let edited = "shown line\nhidden tail two\n";

    let before = read(
        &MemoryFileSystem::new().with_file(path, original),
        "SKILL.md",
        bytes(12),
    );
    let after = read(&MemoryFileSystem::new().with_file(path, edited), "SKILL.md", bytes(12));

    assert_eq!(before.text, after.text, "the limit hides the edit from the text");
    assert_eq!(before.content_hash, Some(ContentHash::of(original.as_bytes())));
    assert_eq!(after.content_hash, Some(ContentHash::of(edited.as_bytes())));
}

#[test]
fn a_file_past_the_emergency_ceiling_has_no_digest() {
    let files = MemoryFileSystem::new().with_file(
        "/work/.trogonai-agent/skills/deploy/SKILL.md",
        "longer than the ceiling\n",
    );

    let read = block_on(read_skill_resource_with_ceiling(
        SkillHost::new(&files, Some(&files)),
        &deploy(),
        "SKILL.md",
        bytes(4096),
        6,
        None,
    ))
    .expect("a file past the ceiling is still read up to it");

    assert_eq!(read.content_hash, None);
}

#[test]
fn a_character_straddling_the_ceiling_is_not_mistaken_for_a_file_that_is_not_text() {
    let files = MemoryFileSystem::new().with_file("/work/.trogonai-agent/skills/deploy/SKILL.md", "aaaa\u{2603}bbbb\n");

    let read = block_on(read_skill_resource_with_ceiling(
        SkillHost::new(&files, Some(&files)),
        &deploy(),
        "SKILL.md",
        bytes(4096),
        6,
        None,
    ))
    .expect("a cut inside a character says nothing about the file");

    assert_eq!(read.observed_bytes, 12);
}

#[test]
fn a_file_that_ends_inside_a_character_is_not_text_however_it_was_cut() {
    let files =
        MemoryFileSystem::new().with_bytes("/work/.trogonai-agent/skills/deploy/SKILL.md", vec![b'a', 0xe2, 0x98]);

    assert!(matches!(refusal(&files, "SKILL.md"), SkillResourceError::Binary));
}

#[test]
fn a_resource_the_ceiling_allows_whole_reports_nothing_left_behind() {
    let files = MemoryFileSystem::new().with_file("/work/.trogonai-agent/skills/deploy/SKILL.md", "short\n");

    let read = read(&files, "SKILL.md", bytes(4096));

    assert!(!read.is_partial());
    assert_eq!(read.observed_bytes, 6);
}

#[test]
fn a_resource_that_is_not_there_is_refused_the_way_a_missing_file_is() {
    let files = MemoryFileSystem::new().with_directory("/work/.trogonai-agent/skills/deploy");

    assert!(matches!(
        refusal(&files, "absent.md"),
        SkillResourceError::Unreadable(FsError::NotFound(_))
    ));
}

#[test]
fn a_name_written_with_backslashes_reaches_the_same_place() {
    let files = MemoryFileSystem::new()
        .with_directory("/work/.trogonai-agent/skills/deploy/assets")
        .with_file("/work/.trogonai-agent/skills/deploy/assets/plan.md", "the plan\n");

    assert_eq!(
        skill_resource_path(Path::new("/work/.trogonai-agent/skills/deploy"), "assets\\plan.md")
            .expect("a name inside the skill"),
        Path::new("/work/.trogonai-agent/skills/deploy/assets/plan.md")
    );
    assert_eq!(read(&files, "assets\\plan.md", bytes(4096)).text, "the plan\n");
}

/// Handles that block the *second* read wide enough to be a
/// [`READ_CHUNK_BYTES`] pass (as opposed to a [`VALIDATION_CHUNK_BYTES`]
/// one), so a test can cancel while a chunked read is genuinely underway
/// rather than before it starts.
///
/// Also holds the same [`CancelToken`] the caller cancels, so it can
/// panic rather than merely fail an assertion if a third wide pass is
/// ever requested after cancellation was observed: an implementation
/// that only checks the token once, before the loop starts, would sail
/// through to a third call here, and the counterfactual should be caught
/// loudly at the seam rather than quietly discovered from the outcome.
fn chunk_gated(
    files: &MemoryFileSystem,
    cancel: CancelToken,
    wide_calls: Arc<AtomicUsize>,
    started: mpsc::Sender<()>,
    proceed: mpsc::Receiver<()>,
) -> HookedDirectories {
    let proceed = Mutex::new(proceed);
    HookedDirectories::new(files, move |event| {
        let HandleUse::Reading(_, len) = event else { return };
        if len < VALIDATION_CHUNK_BYTES * 2 {
            return;
        }
        let call_number = wide_calls.fetch_add(1, Ordering::SeqCst) + 1;
        if call_number == 2 {
            started.send(()).expect("test still listening");
            proceed
                .lock()
                .expect("not poisoned")
                .recv()
                .expect("test still holding the sender");
        }
        assert!(
            !(call_number >= 3 && cancel.is_cancelled()),
            "a chunked read requested a third wide pass after cancellation had \
                 already been observed -- this is the single-check-at-the-top shape \
                 this test exists to rule out: the loop must recheck the cancel token \
                 at every chunk boundary, not only once before it starts"
        );
    })
}

/// Rules out the implementation that checks `cancel` once before the
/// chunk loop starts rather than at every chunk boundary. That shape
/// would look identical to a correct one on a cancelled-before-start
/// test, and identical on an uncancelled read of any size, so this test
/// cancels strictly *between* two chunk passes instead: a file needing
/// three [`READ_CHUNK_BYTES`] passes, cancellation raised only after the
/// second pass has genuinely started (via the `started`/`proceed`
/// rendezvous below, with an anti-vacuity check that it has not already
/// been cancelled), and an assertion that the read stopped after that
/// second pass rather than continuing to a third. [`chunk_gated`] also
/// panics outright if a third pass is ever requested post-cancellation,
/// so the single-check-at-the-top shape fails loudly at the call site
/// rather than only being inferred from the final counts.
#[test]
fn a_cancellation_that_lands_mid_read_stops_the_chunk_loop_rather_than_finishing_it() {
    // Four `read_range` calls result: three full READ_CHUNK_BYTES passes
    // (each `>= VALIDATION_CHUNK_BYTES * 2`, so each counts as "wide" in
    // `chunk_gated`) plus a short remainder that does not. Two full
    // passes alone would leave the short remainder as the only call a
    // broken single-check-at-the-top implementation could reach after
    // cancellation, and that call is never "wide," so `chunk_gated`'s
    // `call_number >= 3` guard would never see it fire -- it takes a
    // third genuinely wide pass to give the guard something to catch.
    let content = "a".repeat(READ_CHUNK_BYTES * 3 + 1024);
    let files = MemoryFileSystem::new().with_file("/work/.trogonai-agent/skills/deploy/SKILL.md", &content);

    let cancel = CancelToken::new();
    let (started_tx, started_rx) = mpsc::channel();
    let (proceed_tx, proceed_rx) = mpsc::channel();
    let wide_calls = Arc::new(AtomicUsize::new(0));
    let directories = chunk_gated(&files, cancel.clone(), Arc::clone(&wide_calls), started_tx, proceed_rx);

    let canceller_cancel = cancel.clone();
    let canceller = std::thread::spawn(move || {
        started_rx
            .recv_timeout(std::time::Duration::from_secs(5))
            .expect("the second chunk pass to start");
        assert!(
            !canceller_cancel.is_cancelled(),
            "cancelling before the read reached its second chunk would prove nothing"
        );
        canceller_cancel.cancel();
        proceed_tx.send(()).expect("the read still waiting on it");
    });

    let outcome = block_on(read_skill_resource(
        SkillHost::new(&files, Some(&directories)),
        &deploy(),
        "SKILL.md",
        bytes(content.len() + 3),
        Some(&cancel),
    ));
    canceller.join().expect("the canceller thread to finish");

    assert!(matches!(outcome, Err(SkillResourceError::Cancelled)));
    assert_eq!(
        wide_calls.load(Ordering::SeqCst),
        2,
        "the loop should stop after its second chunk rather than requesting a third"
    );
}
