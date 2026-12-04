use super::*;
use crate::private_state::memory::MemoryPrivateDir;

#[test]
fn a_path_nothing_was_registered_under_is_not_found() {
    let roots = MemoryPrivateRoots::new();

    let error = roots
        .open_dir(Path::new("/Users/fake"))
        .err()
        .expect("nothing was registered at this path");

    assert_eq!(error, PrivateStateError::Host(HostFailureError::NotFound));
}

#[test]
fn a_relative_path_is_refused_before_the_table_is_consulted() {
    let roots = MemoryPrivateRoots::new();

    let error = roots
        .open_dir(Path::new("relative"))
        .err()
        .expect("only an absolute path names a root");

    assert_eq!(error, PrivateStateError::NotAbsolute(PathBuf::from("relative")));
}

#[test]
fn a_registered_path_opens_the_root_it_was_given() {
    let home = MemoryPrivateDir::new();
    home.put_file("marker", &b"here"[..], crate::private_state::Mode::PRIVATE_FILE);
    let roots = MemoryPrivateRoots::new().with_root("/Users/fake", Arc::clone(&home) as Arc<dyn PrivateDirHandle>);

    let opened = roots
        .open_dir(Path::new("/Users/fake"))
        .expect("the root registered at this path");

    assert_eq!(
        futures_executor::block_on(opened.stat())
            .expect("the root's own stat")
            .kind,
        crate::private_state::FileKind::Directory,
    );
}
