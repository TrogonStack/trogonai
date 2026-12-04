use std::os::unix::fs::PermissionsExt as _;

use futures_executor::block_on;

use super::*;
use crate::scratch::TempTree;

#[test]
fn a_written_file_holds_the_bytes_it_was_given_and_nothing_more_than_owner_access() {
    let tree = TempTree::new("private-file-write");
    let path = tree.path("config.json");

    block_on(NativePrivateFiles.write(&path, b"{\"answer\":42}")).expect("this host can write an owner-only file");

    assert_eq!(std::fs::read(&path).expect("readable"), b"{\"answer\":42}");
    let mode = std::fs::metadata(&path).expect("readable").permissions().mode();
    assert_eq!(mode & 0o777, PRIVATE_FILE_MODE);
}

#[test]
fn writing_again_replaces_what_was_there_rather_than_appending_to_it() {
    let tree = TempTree::new("private-file-rewrite");
    let path = tree.path("lifecycle.bin");

    block_on(NativePrivateFiles.write(&path, b"first")).expect("first write succeeds");
    block_on(NativePrivateFiles.write(&path, b"second")).expect("second write succeeds");

    assert_eq!(std::fs::read(&path).expect("readable"), b"second");
}

#[test]
fn a_directory_that_does_not_exist_is_reported_rather_than_created() {
    let tree = TempTree::new("private-file-missing-parent");
    let path = tree.path("missing/config.json");

    let written = block_on(NativePrivateFiles.write(&path, b"{}"));

    assert!(written.is_err(), "there is no directory to hold the file");
}

#[test]
fn an_exclusive_create_writes_an_owner_only_file_that_was_not_there_yet() {
    let tree = TempTree::new("private-file-create-exclusive");
    let path = tree.path("bootstrap");

    block_on(NativePrivateFiles.create_exclusive(&path, b"#!/bin/sh\n")).expect("nothing was there yet");

    assert_eq!(std::fs::read(&path).expect("readable"), b"#!/bin/sh\n");
    let mode = std::fs::metadata(&path).expect("readable").permissions().mode();
    assert_eq!(mode & 0o777, PRIVATE_FILE_MODE);
}

#[test]
fn an_exclusive_create_refuses_to_clobber_a_file_already_there() {
    let tree = TempTree::new("private-file-create-exclusive-collision");
    let path = tree.path("bootstrap");

    block_on(NativePrivateFiles.create_exclusive(&path, b"first")).expect("nothing was there yet");
    let second = block_on(NativePrivateFiles.create_exclusive(&path, b"second"));

    assert!(second.is_err(), "a file already at that path is not clobbered");
    assert_eq!(std::fs::read(&path).expect("readable"), b"first");
}
