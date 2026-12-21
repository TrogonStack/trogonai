use super::*;

#[test]
fn a_host_with_nowhere_to_open_says_so_rather_than_failing_obscurely() {
    let opened = NoPrivateRoots.open_dir(Path::new("/tmp/trogonai-terminal-host"));
    assert_eq!(opened.err(), Some(PrivateStateError::Unsupported));
}
