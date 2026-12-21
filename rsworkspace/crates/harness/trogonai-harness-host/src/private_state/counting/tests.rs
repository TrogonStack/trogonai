use futures_executor::block_on;

use super::super::memory::MemoryPrivateDir;
use super::*;

fn leaf(name: &str) -> LeafName {
    LeafName::new(name).expect("a leaf name")
}

#[test]
fn every_byte_read_at_any_depth_is_counted() {
    let root = MemoryPrivateDir::with_mode(Mode::PRIVATE_DIR);
    root.put_dir("a", Mode::PRIVATE_DIR)
        .put_file("b.json", b"0123456789".to_vec(), Mode::PRIVATE_FILE);
    let counting = CountingPrivateDir::wrap(root);

    let dir = block_on(counting.open_child_dir(&leaf("a")))
        .expect("opens")
        .expect("is there");
    let file = block_on(dir.open_child_file(&leaf("b.json")))
        .expect("opens")
        .expect("is there");
    block_on(file.read_range(2, 3)).expect("reads");
    block_on(file.read_all(64)).expect("reads");

    assert_eq!(
        counting.tally(),
        ReadTally {
            opened: FilesOpened(1),
            read: BytesRead(13),
        }
    );
}

#[test]
fn the_hook_sees_where_each_file_is_opened() {
    let root = MemoryPrivateDir::with_mode(Mode::PRIVATE_DIR);
    root.put_dir("a", Mode::PRIVATE_DIR)
        .put_file("b.json", Vec::new(), Mode::PRIVATE_FILE);
    let counting = CountingPrivateDir::wrap(root);
    let seen = Arc::new(Mutex::new(Vec::new()));
    let sink = Arc::clone(&seen);
    counting.on_open(move |path| sink.lock().expect("a lock").push(path.clone()));

    let dir = block_on(counting.open_child_dir(&leaf("a")))
        .expect("opens")
        .expect("is there");
    block_on(dir.open_child_file(&leaf("b.json"))).expect("opens");

    assert_eq!(*seen.lock().expect("a lock"), vec![OpenedPath("a/b.json".to_owned())]);
}

#[test]
fn every_child_described_by_name_is_listed_at_any_depth_until_reset() {
    let root = MemoryPrivateDir::with_mode(Mode::PRIVATE_DIR);
    root.put_dir("a", Mode::PRIVATE_DIR)
        .put_file("b.json", Vec::new(), Mode::PRIVATE_FILE);
    let counting = CountingPrivateDir::wrap(root);

    let dir = block_on(counting.open_child_dir(&leaf("a")))
        .expect("opens")
        .expect("is there");
    block_on(dir.stat_child(&leaf("b.json"))).expect("stats");
    block_on(dir.stat_child(&leaf("b.json"))).expect("stats");
    block_on(counting.stat_child(&leaf("a"))).expect("stats");

    assert_eq!(
        counting.named_stats(),
        vec![
            OpenedPath("a/b.json".to_owned()),
            OpenedPath("a/b.json".to_owned()),
            OpenedPath("a".to_owned()),
        ]
    );
    assert_eq!(counting.tally(), ReadTally::default(), "a stat opens nothing");

    counting.reset();

    assert_eq!(counting.named_stats(), Vec::new());
}

#[test]
fn a_hidden_device_reads_as_zero_everywhere() {
    let root = MemoryPrivateDir::with_mode(Mode::PRIVATE_DIR);
    root.put_file("b.json", Vec::new(), Mode::PRIVATE_FILE);
    let counting = CountingPrivateDir::wrap_without_device(root);

    let child = block_on(counting.stat_child(&leaf("b.json")))
        .expect("stats")
        .expect("is there");

    assert_eq!(child.device, 0);
    assert_eq!(block_on(counting.stat()).expect("stats").device, 0);
}

#[test]
fn a_move_between_two_wrapped_directories_reaches_the_host() {
    let root = MemoryPrivateDir::with_mode(Mode::PRIVATE_DIR);
    root.put_dir("from", Mode::PRIVATE_DIR)
        .put_file("x", b"x".to_vec(), Mode::PRIVATE_FILE);
    root.put_dir("to", Mode::PRIVATE_DIR);
    let counting = CountingPrivateDir::wrap(root.clone());
    let from = block_on(counting.open_child_dir(&leaf("from")))
        .expect("opens")
        .expect("is there");
    let to = block_on(counting.open_child_dir(&leaf("to")))
        .expect("opens")
        .expect("is there");

    block_on(from.rename_child_into(&leaf("x"), to.as_ref(), &leaf("y"))).expect("moves");

    assert_eq!(root.dir("to").expect("is there").read("y"), Some(b"x".to_vec()));
}

#[test]
fn a_move_from_an_unwrapped_directory_into_a_wrapped_one_reaches_the_host() {
    let root = MemoryPrivateDir::with_mode(Mode::PRIVATE_DIR);
    let from = root.put_dir("from", Mode::PRIVATE_DIR);
    from.put_file("x", b"x".to_vec(), Mode::PRIVATE_FILE);
    from.put_file("y", b"y".to_vec(), Mode::PRIVATE_FILE);
    let once = CountingPrivateDir::wrap(root.clone());
    let twice = CountingPrivateDir::wrap(once.clone());

    block_on(from.rename_child_into(&leaf("x"), once.as_ref(), &leaf("x"))).expect("moves through one wrapper");
    block_on(from.rename_child_into(&leaf("y"), twice.as_ref(), &leaf("y"))).expect("moves through two wrappers");

    assert_eq!(root.read("x"), Some(b"x".to_vec()));
    assert_eq!(root.read("y"), Some(b"y".to_vec()));
}
