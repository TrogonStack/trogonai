use futures_executor::block_on;
use trogonai_harness_host::private_state::memory::MemoryPrivateDir;

use super::*;

#[test]
fn private_recovery_bounds_files_and_preserves_other_entries() {
    let directory = MemoryPrivateDir::new();
    directory.put_file("notes.txt", b"keep me", Mode::PRIVATE_FILE);
    let link = next_name("link");
    directory.put_symlink(&link);
    let mut latest = String::new();
    for i in 0..RECOVERY_FILE_LIMIT + 2 {
        let output = format!("captured {i}");
        let Recovery::Path(path) = block_on(save_in(directory.as_ref(), Path::new("session"), "call", &output, None))
        else {
            panic!("private output should have been saved");
        };
        latest = path.strip_prefix("session/").unwrap().to_owned();
        assert_eq!(directory.mode_of(&latest), Some(Mode::PRIVATE_FILE));
        assert_eq!(directory.read(&latest).unwrap(), output.as_bytes());
    }
    let names = directory.names();
    assert_eq!(names.len(), RECOVERY_FILE_LIMIT + 2);
    assert!(names.contains(&latest));
    assert!(names.contains(&link));
    assert_eq!(directory.read("notes.txt").unwrap(), b"keep me");
}

#[test]
fn private_recovery_cleans_up_a_failed_write() {
    let directory = MemoryPrivateDir::new();
    directory.faults().fail_writes_on_payload(b"refuse");
    let result = block_on(save_in(
        directory.as_ref(),
        Path::new("session"),
        "call",
        "refuse",
        None,
    ));
    assert!(matches!(result, Recovery::Failed(_)));
    assert!(directory.names().is_empty());
}

#[test]
fn an_existing_private_recovery_file_is_never_overwritten() {
    let directory = MemoryPrivateDir::new();
    let name = LeafName::new(next_name("duplicate")).unwrap();
    directory.put_file(name.as_str(), b"previous output", Mode::PRIVATE_FILE);
    assert!(!block_on(write_new(directory.as_ref(), &name, "new output")).unwrap());
    assert_eq!(directory.read(name.as_str()).unwrap(), b"previous output");
}

#[test]
fn a_preferred_leaf_is_exclusive_and_never_replaces_a_previous_file() {
    let directory = MemoryPrivateDir::new();
    let leaf = LeafName::new("first.log").unwrap();
    for text in ["first", "second"] {
        let result = block_on(save_in(
            directory.as_ref(),
            Path::new("private"),
            "call",
            text,
            Some(&leaf),
        ));
        let Recovery::Path(path) = result else {
            panic!("save failed")
        };
        assert_eq!(path == "private/first.log", text == "first");
    }
    assert_eq!(directory.read("first.log").unwrap(), b"first");
    assert_eq!(directory.names().len(), 2);
}

#[test]
fn preferred_recovery_counts_toward_the_limit_without_deleting_a_collision() {
    for preexisting in [false, true] {
        let directory = MemoryPrivateDir::new();
        let leaf = LeafName::new("first.log").unwrap();
        if preexisting {
            directory.put_file(leaf.as_str(), b"original", Mode::PRIVATE_FILE);
        }
        for i in 0..RECOVERY_FILE_LIMIT + 2 {
            let output = format!("captured {i}");
            let Recovery::Path(path) = block_on(save_in(
                directory.as_ref(),
                Path::new("session"),
                "call",
                &output,
                Some(&leaf),
            )) else {
                panic!("private output should have been saved");
            };
            let latest = path.strip_prefix("session/").unwrap();
            assert_eq!(directory.read(latest).unwrap(), output.as_bytes());
        }
        let first = if preexisting { "original" } else { "captured 0" };
        assert_eq!(directory.read(leaf.as_str()).unwrap(), first.as_bytes());
        assert_eq!(directory.names().len(), RECOVERY_FILE_LIMIT);
    }
}
