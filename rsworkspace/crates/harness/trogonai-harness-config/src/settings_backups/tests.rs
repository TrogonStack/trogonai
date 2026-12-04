use std::sync::Arc;

use std::time::Duration;

use futures_executor::block_on;
use trogonai_harness_host::memory::{FixedClock, FixedEntropy};
use trogonai_harness_host::private_state::{Mode, Opened, PrivateFileHandle, memory::MemoryPrivateDir};

use super::*;

/// A backups directory holding the named copies, each with these contents.
fn backups(copies: &[(&str, &[u8])]) -> Arc<MemoryPrivateDir> {
    let dir = MemoryPrivateDir::new();
    for (name, contents) in copies {
        let name = LeafName::new(*name).expect("a static copy name");
        let opened = block_on(dir.open_or_create_child_file(&name, Mode::PRIVATE_FILE)).expect("a copy can be created");
        let mut file: Box<dyn PrivateFileHandle> = match opened {
            Opened::Created(file) | Opened::Existing(file) => file,
        };
        block_on(file.write_all(contents)).expect("a copy can be written");
    }
    dir
}

const OLDER: &str = "settings.json.backup.100-0000000000000001-ffffffffffffffffffffffffffffffff";
const NEWER: &str = "settings.json.backup.100-0000000000000002-00000000000000000000000000000000";

fn sequenced(taken: i64, sequence: u64) -> String {
    copy_name(CopyKind::Backup, taken, sequence, [0; NONCE_BYTES])
}

#[test]
fn two_copies_saved_in_the_same_millisecond_are_still_in_the_order_they_were_saved() {
    assert!(newer_than(NEWER, OLDER));
    assert!(!newer_than(OLDER, NEWER));
}

#[test]
fn a_copy_from_before_sequences_existed_is_older_than_every_copy_that_has_one() {
    let sequenced = "settings.json.backup.1-0000000000000001-00000000000000000000000000000000";
    let legacy_newer = "settings.json.backup.200";
    let legacy_older = "settings.json.backup.100";

    assert!(
        newer_than(sequenced, legacy_newer),
        "a sequence says what a timestamp from a later clock cannot"
    );
    assert!(newer_than(legacy_newer, legacy_older));
}

#[test]
fn two_copies_that_agree_on_everything_their_names_say_still_have_an_order() {
    let one = "settings.json.backup.100-aaaa";
    let other = "settings.json.backup.100-bbbb";

    assert!(newer_than(other, one));
    assert!(!newer_than(one, other));
    assert!(!newer_than(one, one));
}

#[test]
fn a_copy_is_named_after_when_it_was_taken_and_what_order_it_was_taken_in() {
    let mut nonce = [0_u8; NONCE_BYTES];
    nonce[0] = 0xde;
    nonce[1] = 0x01;
    nonce[NONCE_BYTES - 1] = 0xff;

    assert_eq!(
        copy_name(CopyKind::Corrupt, 1_700_000_000_000, 42, nonce),
        "settings.json.corrupt.1700000000000-000000000000002a-de0100000000000000000000000000ff"
    );
}

#[test]
fn a_name_trogonai_wrote_reads_back_as_what_trogonai_wrote() {
    let name = sequenced(1_700_000_000_000, 42);

    assert_eq!(sequence_of(&name), Some(42));
    assert_eq!(taken_at(&name), Some(1_700_000_000_000));
    assert_eq!(CopyKind::of(&name), Some(CopyKind::Backup));
}

#[test]
fn a_name_that_is_not_one_of_trogonai_own_says_nothing() {
    for name in [
        "settings.json",
        "settings.json.backup",
        "settings.json.backup.",
        "notes.txt",
        "settings.json.backup.abc",
        "settings.json.backup.100-notahexnumber1-0",
        "settings.json.backup.100-0000000000000001",
    ] {
        assert_eq!(sequence_of(name), None, "{name} carries no sequence");
    }
    assert_eq!(taken_at("settings.json.backup.abc"), None);
    assert_eq!(taken_at("notes.txt"), None);
}

#[test]
fn the_next_copy_counts_above_every_copy_already_saved() {
    let saved = [
        "settings.json.backup.100-0000000000000003-00",
        "settings.json.corrupt.100-0000000000000007-00",
        "settings.json.backup.200",
        "notes.txt",
    ];

    assert_eq!(
        next_sequence(saved),
        Ok(8),
        "one directory holds both kinds, so one count orders them"
    );
    assert_eq!(next_sequence(std::iter::empty()), Ok(1));
}

#[test]
fn a_count_that_has_nowhere_left_to_go_is_reported_rather_than_wrapped() {
    let saved = ["settings.json.backup.100-ffffffffffffffff-00"];

    assert_eq!(next_sequence(saved), Err(SequenceExhaustedError));
}

#[test]
fn what_falls_off_the_end_is_what_was_saved_longest_ago() {
    let names: Vec<String> = (1..=8).map(|index| sequenced(100, index)).collect();
    let saved: Vec<&str> = names.iter().map(String::as_str).collect();

    let pruned = copies_to_prune(saved, CopyKind::Backup);

    assert_eq!(
        pruned,
        [names[2].as_str(), names[1].as_str(), names[0].as_str()],
        "five are kept and the three oldest go, oldest last"
    );
}

#[test]
fn nothing_is_pruned_while_there_is_room() {
    let names: Vec<String> = (1..=5).map(|index| sequenced(100, index)).collect();
    let saved: Vec<&str> = names.iter().map(String::as_str).collect();

    assert!(copies_to_prune(saved, CopyKind::Backup).is_empty());
}

#[test]
fn the_other_kind_of_copy_is_not_counted_against_this_one() {
    let mut saved: Vec<String> = (1..=5)
        .map(|index| copy_name(CopyKind::Corrupt, 100, index, [0; NONCE_BYTES]))
        .collect();
    saved.extend((6..=8).map(|index| sequenced(100, index)));
    let names: Vec<&str> = saved.iter().map(String::as_str).collect();

    assert_eq!(copies_to_prune(names.clone(), CopyKind::Backup), Vec::<&str>::new());
    assert_eq!(
        copies_to_prune(names, CopyKind::Corrupt).len(),
        2,
        "three unreadable copies are kept, not five"
    );
}

#[test]
fn a_file_trogonai_did_not_name_is_left_where_it_is() {
    let mut saved: Vec<String> = (1..=8).map(|index| sequenced(100, index)).collect();
    saved.push("settings.json.backup.keep-me".to_owned());
    let names: Vec<&str> = saved.iter().map(String::as_str).collect();

    let pruned = copies_to_prune(names, CopyKind::Backup);

    assert!(
        !pruned.contains(&"settings.json.backup.keep-me"),
        "a name that says nothing about when it was taken is not trogonai to delete"
    );
    assert_eq!(pruned.len(), 3);
}

#[test]
fn a_settings_file_that_is_not_there_is_told_apart_from_one_that_is() {
    assert_ne!(fingerprint(None), fingerprint(Some(b"")));
    assert_eq!(fingerprint(None), fingerprint(None));
    assert_eq!(fingerprint(Some(b"{}\n")), fingerprint(Some(b"{}\n")));
    assert_ne!(fingerprint(Some(b"{}\n")), fingerprint(Some(b"{}")));
}

#[test]
fn the_next_sequence_is_one_past_the_highest_any_copy_has_taken() {
    let dir = backups(&[
        (&sequenced(100, 3), b"{}"),
        (&sequenced(200, 7), b"{}"),
        (&copy_name(CopyKind::Corrupt, 300, 9, [0; NONCE_BYTES]), b"{"),
    ]);

    assert_eq!(block_on(next_sequence_in(&*dir)).expect("a directory of copies"), 10);
}

#[test]
fn a_directory_holding_no_copies_starts_the_sequence_at_one() {
    let dir = backups(&[]);

    assert_eq!(block_on(next_sequence_in(&*dir)).expect("a directory of copies"), 1);
}

#[test]
fn damage_already_kept_once_is_not_kept_again() {
    let dir = backups(&[(
        &copy_name(CopyKind::Corrupt, 100, 1, [0; NONCE_BYTES]),
        b"{ this is not settings",
    )]);

    assert!(
        block_on(holds_copy_with_fingerprint(
            &*dir,
            CopyKind::Corrupt,
            b"{ this is not settings"
        ))
        .expect("a directory of copies")
    );
}

#[test]
fn damage_nobody_has_kept_yet_is_not_mistaken_for_damage_that_was() {
    let dir = backups(&[(
        &copy_name(CopyKind::Corrupt, 100, 1, [0; NONCE_BYTES]),
        b"{ this is not settings",
    )]);

    assert!(
        !block_on(holds_copy_with_fingerprint(
            &*dir,
            CopyKind::Corrupt,
            b"{ this is different damage"
        ))
        .expect("a directory of copies")
    );
}

#[test]
fn a_copy_of_the_other_kind_holding_the_same_bytes_is_not_this_kinds_copy() {
    let dir = backups(&[(&sequenced(100, 1), b"{}")]);

    assert!(!block_on(holds_copy_with_fingerprint(&*dir, CopyKind::Corrupt, b"{}")).expect("a directory of copies"));
}

#[test]
fn a_copy_something_else_also_holds_a_name_for_is_not_one_trogonai_reads_an_answer_out_of() {
    let dir = MemoryPrivateDir::new();
    dir.put_linked_file(
        &copy_name(CopyKind::Corrupt, 100, 1, [0; NONCE_BYTES]),
        b"{ this is not settings".to_vec(),
        Mode::PRIVATE_FILE,
        2,
    );

    assert!(
        !block_on(holds_copy_with_fingerprint(
            &*dir,
            CopyKind::Corrupt,
            b"{ this is not settings"
        ))
        .expect("a directory of copies"),
        "a name a second link reaches is a name trogonai will not treat as its own copy"
    );
}

#[test]
fn the_copies_that_fall_off_the_end_are_the_ones_deleted() {
    let copies: Vec<(String, &[u8])> = (1..=7)
        .map(|sequence| (sequenced(100 * sequence, sequence as u64), b"{}".as_slice()))
        .collect();
    let dir = backups(
        &copies
            .iter()
            .map(|(name, bytes)| (name.as_str(), *bytes))
            .collect::<Vec<_>>(),
    );

    assert!(block_on(prune_copies(&*dir, CopyKind::Backup)).expect("a directory of copies"));

    let left = block_on(dir.children()).expect("a directory of copies");
    assert_eq!(left.len(), CopyKind::Backup.keep_count());
    assert!(left.iter().all(|name| taken_at(name.as_str()) >= Some(300)), "{left:?}");
}

#[test]
fn a_directory_holding_no_more_copies_than_are_kept_loses_none_of_them() {
    let dir = backups(&[(&sequenced(100, 1), b"{}"), (&sequenced(200, 2), b"{}")]);

    assert!(!block_on(prune_copies(&*dir, CopyKind::Backup)).expect("a directory of copies"));
    assert_eq!(block_on(dir.children()).expect("a directory of copies").len(), 2);
}

#[test]
fn a_file_trogonai_did_not_write_is_not_a_file_trogonai_deletes() {
    let copies: Vec<(String, &[u8])> = (1..=6)
        .map(|sequence| (sequenced(100 * sequence, sequence as u64), b"{}".as_slice()))
        .collect();
    let mut named: Vec<(&str, &[u8])> = copies.iter().map(|(name, bytes)| (name.as_str(), *bytes)).collect();
    named.push(("settings.json.backup.notes-from-someone-else", b"hello"));
    let dir = backups(&named);

    block_on(prune_copies(&*dir, CopyKind::Backup)).expect("a directory of copies");

    let left = block_on(dir.children()).expect("a directory of copies");
    assert!(
        left.iter()
            .any(|name| name.as_str() == "settings.json.backup.notes-from-someone-else"),
        "{left:?}"
    );
}

/// A profile home, and the entropy and clock a copy is named from.
fn home() -> (PrivateStore, FixedClock, FixedEntropy) {
    (
        PrivateStore::new(MemoryPrivateDir::new()),
        FixedClock::new(),
        FixedEntropy::repeating([0xab]),
    )
}

/// What the backups directory under a home holds, by name.
fn saved(home: &PrivateStore) -> Vec<String> {
    let directory = LeafName::new(Profile::BACKUPS_DIR).expect("a static directory name");
    let backups = block_on(home.child(&directory)).expect("a backups directory");
    let mut names: Vec<String> = block_on(backups.handle().children())
        .expect("a directory of copies")
        .iter()
        .map(|name| name.as_str().to_owned())
        .collect();
    names.sort();
    names
}

#[test]
fn what_the_file_held_is_saved_under_a_name_carrying_when_and_in_what_order() {
    let (home, clock, entropy) = home();
    clock.advance(Duration::from_millis(1_700_000_000_000));

    block_on(save_copy(&home, CopyKind::Backup, b"{}", &clock, &entropy)).expect("a home trogonai can write to");

    assert_eq!(
        saved(&home),
        vec![format!(
            "settings.json.backup.1700000000000-0000000000000001-{}",
            "ab".repeat(NONCE_BYTES)
        )]
    );
}

#[test]
fn a_second_copy_taken_in_the_same_millisecond_takes_the_next_number() {
    let (home, clock, entropy) = home();

    block_on(save_copy(&home, CopyKind::Backup, b"{}", &clock, &entropy)).expect("a home trogonai can write to");
    block_on(save_copy(&home, CopyKind::Backup, b"{\"a\":1}", &clock, &entropy)).expect("a home trogonai can write to");

    let names = saved(&home);
    assert_eq!(names.len(), 2, "{names:?}");
    assert_eq!(sequence_of(&names[0]), Some(1));
    assert_eq!(sequence_of(&names[1]), Some(2));
}

#[test]
fn the_same_damage_found_again_is_not_kept_a_second_time() {
    let (home, clock, entropy) = home();

    block_on(save_copy(&home, CopyKind::Corrupt, b"{ broken", &clock, &entropy)).expect("a home trogonai can write to");
    block_on(save_copy(&home, CopyKind::Corrupt, b"{ broken", &clock, &entropy)).expect("a home trogonai can write to");

    assert_eq!(saved(&home).len(), 1);
}

#[test]
fn the_same_settings_edited_twice_are_two_things_to_go_back_to() {
    let (home, clock, entropy) = home();

    block_on(save_copy(&home, CopyKind::Backup, b"{}", &clock, &entropy)).expect("a home trogonai can write to");
    block_on(save_copy(&home, CopyKind::Backup, b"{}", &clock, &entropy)).expect("a home trogonai can write to");

    assert_eq!(saved(&home).len(), 2);
}

#[test]
fn saving_past_what_is_kept_drops_the_oldest_copy() {
    let (home, clock, entropy) = home();

    for _ in 0..CopyKind::Backup.keep_count() + 2 {
        clock.advance(Duration::from_millis(1_000));
        block_on(save_copy(&home, CopyKind::Backup, b"{}", &clock, &entropy)).expect("a home trogonai can write to");
    }

    let names = saved(&home);
    assert_eq!(names.len(), CopyKind::Backup.keep_count());
    assert!(
        names.iter().all(|name| taken_at(name) > Some(2_000)),
        "the two oldest are the ones gone: {names:?}"
    );
}

#[test]
fn a_copy_of_one_kind_does_not_count_against_what_is_kept_of_the_other() {
    let (home, clock, entropy) = home();

    for _ in 0..CopyKind::Corrupt.keep_count() + 2 {
        clock.advance(Duration::from_millis(1_000));
        block_on(save_copy(&home, CopyKind::Backup, b"{}", &clock, &entropy)).expect("a home trogonai can write to");
    }
    clock.advance(Duration::from_millis(1_000));
    block_on(save_copy(&home, CopyKind::Corrupt, b"{ broken", &clock, &entropy)).expect("a home trogonai can write to");

    let names = saved(&home);
    assert_eq!(
        names
            .iter()
            .filter(|name| CopyKind::of(name) == Some(CopyKind::Corrupt))
            .count(),
        1,
        "{names:?}"
    );
}
