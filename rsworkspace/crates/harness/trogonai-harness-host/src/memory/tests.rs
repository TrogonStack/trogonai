use super::*;
use futures_executor::block_on;
use futures_util::{FutureExt, StreamExt};

#[test]
fn a_gated_request_waits_for_the_gate_and_others_pass_straight_through() {
    let gate = RequestGate::holding("slow");
    let transport = GatedTransport::new(
        Arc::new(
            ScriptedTransport::new()
                .answering(ScriptedReply::new(200))
                .answering(ScriptedReply::new(201)),
        ),
        Arc::clone(&gate),
    );
    let mut slow = Box::pin(transport.send(HttpRequest::post_json("https://x.test", "slow")));
    assert!((&mut slow).now_or_never().is_none());
    assert_eq!(gate.held(), 1);

    let fast = block_on(transport.send(HttpRequest::post_json("https://x.test", "fast")))
        .expect("an ungated request is answered");
    assert_eq!(fast.status, 200);
    assert_eq!(gate.held(), 1, "the gated request is still parked");

    gate.open();
    let slow = block_on(slow).expect("an opened gate lets the request through");
    assert_eq!(slow.status, 201);
    assert_eq!(gate.held(), 0);
}

#[test]
fn a_dropped_gated_request_no_longer_counts_as_parked() {
    let gate = RequestGate::holding("slow");
    let transport = GatedTransport::new(Arc::new(ScriptedTransport::new()), Arc::clone(&gate));
    let mut slow = Box::pin(transport.send(HttpRequest::post_json("https://x.test", "slow")));
    assert!((&mut slow).now_or_never().is_none());
    assert_eq!(gate.held(), 1);
    drop(slow);
    assert_eq!(gate.held(), 0);
}

#[test]
fn scripted_stream_failures_are_observed_only_when_the_consumer_reaches_them() {
    block_on(async {
        let transport = ScriptedTransport::new()
            .answering(ScriptedReply::new(200).disconnected())
            .answering(
                ScriptedReply::new(200)
                    .chunks([Bytes::from_static(b"first"), Bytes::from_static(b"second")])
                    .failing_body(HttpError::Timeout),
            );
        drop(
            transport
                .send(HttpRequest::get("https://example.test/unread"))
                .await
                .unwrap(),
        );
        assert!(transport.served_failures().is_empty());
        let mut response = transport
            .send(HttpRequest::get("https://example.test/stream"))
            .await
            .unwrap();
        assert_eq!(response.body.next().await.unwrap().unwrap(), "first");
        assert_eq!(response.body.next().await.unwrap().unwrap(), "second");
        assert!(transport.served_failures().is_empty());
        assert_eq!(response.body.next().await, Some(Err(HttpError::Timeout)));
        assert!(response.body.next().await.is_none());
        assert_eq!(
            transport.served_failures(),
            vec![ScriptedFailure::Body(HttpError::Timeout)]
        );
        assert_eq!(transport.sent().len(), 2);
        transport.assert_consumed();
    });
}

#[test]
fn scripted_pending_cut_and_disconnected_bodies_have_distinct_evidence() {
    block_on(async {
        let transport = ScriptedTransport::new()
            .answering(ScriptedReply::new(200).body(b"partial").cut_off())
            .answering(ScriptedReply::new(200).pending_body())
            .answering(ScriptedReply::new(200).disconnected())
            .refusing(HttpError::Timeout);
        let mut cut = transport
            .send(HttpRequest::get("https://example.test/cut"))
            .await
            .unwrap();
        assert_eq!(cut.body.next().await.unwrap().unwrap(), "partial");
        assert!(cut.body.next().await.is_none());
        let mut pending = transport
            .send(HttpRequest::get("https://example.test/pending"))
            .await
            .unwrap();
        assert!(pending.body.next().now_or_never().is_none());
        assert!(pending.body.next().now_or_never().is_none());
        drop(pending);
        let mut disconnected = transport
            .send(HttpRequest::get("https://example.test/disconnected"))
            .await
            .unwrap();
        let error = disconnected.body.next().await.unwrap().unwrap_err();
        assert!(!error.is_retry_safe());
        assert_eq!(
            transport
                .send(HttpRequest::get("https://example.test/refused"))
                .await
                .unwrap_err(),
            HttpError::Timeout
        );
        assert_eq!(
            transport.served_failures(),
            vec![
                ScriptedFailure::CutOff,
                ScriptedFailure::PendingBody,
                ScriptedFailure::Body(error),
                ScriptedFailure::Request(HttpError::Timeout),
            ]
        );
        transport.assert_consumed();
    });
}

#[test]
#[should_panic(expected = "unclaimed scripted transport replies")]
fn script_consumption_assertion_detects_an_unexercised_reply() {
    ScriptedTransport::new()
        .answering(ScriptedReply::new(200))
        .assert_consumed();
}

#[test]
fn directories_are_implied_by_their_contents() {
    let fs = MemoryFileSystem::new().with_file("/w/src/a.rs", "fn a() {}");
    let host = memory_host(fs);
    let files = host.files();
    block_on(async {
        let meta = files.metadata(Path::new("/w/src")).await.expect("dir exists");
        assert!(meta.is_dir, "a path with children beneath it reads as a directory");
        let children = files.read_dir(Path::new("/w/src")).await.expect("listing");
        assert_eq!(children, vec![PathBuf::from("/w/src/a.rs")]);
    });
}

#[test]
fn a_host_that_cannot_stop_reading_still_answers_within_the_bound() {
    let files = MemoryFileSystem::new().with_file("/w/a.txt", "abcdefgh");
    block_on(async {
        assert_eq!(
            files.read_prefix(Path::new("/w/a.txt"), 3).await.expect("readable"),
            b"abc",
            "the default reads the file whole, but nobody past it can tell"
        );
        assert!(
            files.read_prefix(Path::new("/w/missing.txt"), 3).await.is_err(),
            "the bound does not turn a missing file into an empty one"
        );
    });
}

#[test]
fn a_window_into_a_file_starts_where_it_was_asked_to_and_ends_where_it_ran_out() {
    let files = MemoryFileSystem::new().with_file("/w/a.txt", "abcdefgh");
    block_on(async {
        assert_eq!(
            files.read_range(Path::new("/w/a.txt"), 2, 3).await.expect("readable"),
            b"cde"
        );
        assert_eq!(
            files.read_range(Path::new("/w/a.txt"), 6, 100).await.expect("readable"),
            b"gh",
            "a window reaching past the end is short rather than refused"
        );
        assert!(
            files
                .read_range(Path::new("/w/a.txt"), 99, 4)
                .await
                .expect("readable")
                .is_empty(),
            "arriving at the end reads the same whichever way it was reached"
        );
        assert!(
            files.read_range(Path::new("/w/missing.txt"), 0, 4).await.is_err(),
            "an offset does not turn a missing file into an empty one"
        );
    });
}

#[test]
fn a_link_reads_as_a_link_and_resolves_to_what_it_names() {
    let files = MemoryFileSystem::new()
        .with_file("/w/real.txt", "hello")
        .with_link("/w/link.txt", "real.txt");
    block_on(async {
        assert_eq!(
            files.read_link(Path::new("/w/link.txt")).await.expect("readable"),
            Some(PathBuf::from("real.txt"))
        );
        assert_eq!(
            files
                .entry_identity(Path::new("/w/link.txt"))
                .await
                .expect("it is there")
                .kind,
            FileKind::SymLink
        );
        assert_eq!(
            files.canonicalize(Path::new("/w/link.txt")).await.expect("resolvable"),
            PathBuf::from("/w/real.txt")
        );
    });
}

#[test]
fn links_in_parent_directories_are_followed_as_a_real_host_follows_them() {
    let files = MemoryFileSystem::new()
        .with_file("/w/real/SKILL.md", "body")
        .with_link("/w/real/note", "SKILL.md")
        .with_link("/w/alias", "real")
        .with_link("/w/gone", "/nowhere");
    block_on(async {
        // Listing a linked directory lists what it leads to, under the name asked for.
        let listed = [PathBuf::from("/w/alias/SKILL.md"), PathBuf::from("/w/alias/note")];
        assert_eq!(files.read_dir(Path::new("/w/alias")).await.expect("listable"), listed);
        let batch = files
            .read_dir_bounded(
                Path::new("/w/alias"),
                DirectoryEntryLimit::new(NonZeroUsize::MIN.saturating_add(9)),
            )
            .await
            .expect("listable");
        assert_eq!(batch.entries(), listed);
        // The last name is asked about as it stands; the names above it are followed.
        let real = files
            .entry_identity(Path::new("/w/real/SKILL.md"))
            .await
            .expect("there");
        let through = files
            .entry_identity(Path::new("/w/alias/SKILL.md"))
            .await
            .expect("there");
        assert_eq!(through, real);
        assert_eq!(through.kind, FileKind::File);
        let link = files.entry_identity(Path::new("/w/alias/note")).await.expect("there");
        assert_eq!(link.kind, FileKind::SymLink);
        assert_eq!(
            files.read_link(Path::new("/w/alias/note")).await.expect("readable"),
            Some(PathBuf::from("SKILL.md"))
        );
        assert_eq!(
            files.entry_identity(Path::new("/w/alias")).await.expect("there").kind,
            FileKind::SymLink
        );
        // A link to nothing lists as nothing, as a real host reports it.
        assert!(matches!(
            files.read_dir(Path::new("/w/gone")).await,
            Err(FsError::NotFound(_))
        ));
    });
}

#[test]
fn a_read_only_regular_file_accepts_hardlinks_and_holds_the_opened_bytes() {
    let files = MemoryFileSystem::new()
        .with_file("/w/target", "old")
        .with_hard_link("/w/target", "/w/alias");
    block_on(async {
        let root = files.root().await.expect("root opens");
        let opened = root
            .open_read_only_regular(Path::new("/w/target"), FinalSymlinkPolicy::NoFollow)
            .await
            .expect("a hardlinked regular file remains readable");

        files
            .write(Path::new("/w/target"), b"new")
            .await
            .expect("the name can change after the open");

        assert_eq!(opened.read_prefix(64).await.expect("held open"), b"old");
        assert_eq!(
            opened.path_evidence().await.expect("one name remains"),
            PathBuf::from("/w/alias")
        );
    });
}

#[test]
fn final_symlink_policy_controls_only_the_link_at_the_file_name() {
    let files = MemoryFileSystem::new()
        .with_file("/w/real/target", "metadata")
        .with_link("/w/via", "real")
        .with_link("/w/real/link", "target");
    block_on(async {
        let root = files.root().await.expect("root opens");
        assert!(matches!(
            root.open_read_only_regular(Path::new("/w/via/link"), FinalSymlinkPolicy::NoFollow,)
                .await,
            Err(FsError::WrongKind(_))
        ));

        let followed = root
            .open_read_only_regular(Path::new("/w/via/link"), FinalSymlinkPolicy::Follow)
            .await
            .expect("the caller explicitly chose to follow the final link");
        assert_eq!(followed.read_prefix(64).await.expect("regular file"), b"metadata");
        assert_eq!(
            followed.path_evidence().await.expect("absolute evidence"),
            PathBuf::from("/w/real/target")
        );
    });
}

#[test]
fn a_deleted_open_file_has_no_path_evidence() {
    let files = MemoryFileSystem::new().with_file("/w/target", "metadata");
    block_on(async {
        let root = files.root().await.expect("root opens");
        let opened = root
            .open_read_only_regular(Path::new("/w/target"), FinalSymlinkPolicy::NoFollow)
            .await
            .expect("the file is there");
        files
            .remove(Path::new("/w/target"))
            .await
            .expect("the name is removable");

        assert_eq!(opened.path_evidence().await, Err(HandlePathUnavailableError));
        assert_eq!(
            opened.read_prefix(64).await.expect("the descriptor is held"),
            b"metadata"
        );
    });
}

#[test]
fn a_link_that_leads_back_to_itself_is_refused_rather_than_chased_forever() {
    let files = MemoryFileSystem::new().with_link("/w/a", "b").with_link("/w/b", "a");
    block_on(async {
        assert!(matches!(
            files.canonicalize(Path::new("/w/a")).await,
            Err(FsError::NotFound(_))
        ));
    });
}

#[test]
fn a_directory_created_outright_exists_with_nothing_in_it() {
    let files = MemoryFileSystem::new().with_directory("/w/empty");
    block_on(async {
        assert!(files.metadata(Path::new("/w/empty")).await.expect("it is there").is_dir);
        let tree: &dyn DirectoryTree = &files;
        let root = tree.root().await.expect("root opens");
        let w = match root.open_child("w").await.expect("opens") {
            Child::Directory(w) => w,
            Child::SymLink => panic!("not a link"),
        };
        assert!(matches!(
            w.open_child("empty").await.expect("opens"),
            Child::Directory(_)
        ));
    });
}

#[test]
fn a_renamed_directory_takes_everything_under_it_along() {
    let files = MemoryFileSystem::new()
        .with_file("/w/staged/SKILL.md", "front")
        .with_file("/w/staged/deep/notes.md", "detail");
    block_on(async {
        files
            .create_dir_all(Path::new("/w/staged/empty"))
            .await
            .expect("makeable");
        let before = files
            .entry_identity(Path::new("/w/staged/SKILL.md"))
            .await
            .expect("it is there");

        files
            .rename(Path::new("/w/staged"), Path::new("/w/live"))
            .await
            .expect("movable");

        assert!(files.metadata(Path::new("/w/staged")).await.is_err());
        assert_eq!(
            files
                .read(Path::new("/w/live/deep/notes.md"))
                .await
                .expect("moved with the rest"),
            b"detail"
        );
        assert!(
            files
                .metadata(Path::new("/w/live/empty"))
                .await
                .expect("a directory holding nothing still moved")
                .is_dir
        );
        assert_eq!(
            before,
            files
                .entry_identity(Path::new("/w/live/SKILL.md"))
                .await
                .expect("it is there under the new name"),
            "a rename gives a tree another name, not another identity"
        );
    });
}

#[test]
fn a_renamed_file_is_still_the_same_file() {
    let files = MemoryFileSystem::new().with_file("/w/before.txt", "hello");
    block_on(async {
        let before = files
            .entry_identity(Path::new("/w/before.txt"))
            .await
            .expect("it is there");
        files
            .rename(Path::new("/w/before.txt"), Path::new("/w/after.txt"))
            .await
            .expect("movable");
        let after = files
            .entry_identity(Path::new("/w/after.txt"))
            .await
            .expect("it is there under the new name");
        assert_eq!(
            before, after,
            "a rename gives a file another name, not another identity"
        );
    });
}

#[test]
fn two_files_holding_the_same_bytes_are_still_two_files() {
    let files = MemoryFileSystem::new()
        .with_file("/w/one.txt", "same")
        .with_file("/w/two.txt", "same");
    block_on(async {
        let one = files
            .entry_identity(Path::new("/w/one.txt"))
            .await
            .expect("it is there");
        let two = files
            .entry_identity(Path::new("/w/two.txt"))
            .await
            .expect("it is there");
        assert_ne!(one, two);
    });
}

#[test]
fn a_file_replaced_in_place_keeps_the_identity_its_name_had() {
    let files = MemoryFileSystem::new().with_file("/w/note.txt", "first");
    block_on(async {
        let before = files
            .entry_identity(Path::new("/w/note.txt"))
            .await
            .expect("it is there");
        files
            .write(Path::new("/w/note.txt"), b"second")
            .await
            .expect("writable");
        assert_eq!(
            before,
            files
                .entry_identity(Path::new("/w/note.txt"))
                .await
                .expect("still there"),
            "overwriting a file is not replacing it"
        );
    });
}

#[test]
fn a_directory_answers_to_the_same_number_every_time_it_is_asked() {
    let files = MemoryFileSystem::new().with_file("/w/src/a.rs", "fn a() {}");
    block_on(async {
        let first = files
            .entry_identity(Path::new("/w/src"))
            .await
            .expect("implied by its contents");
        assert_eq!(first.kind, FileKind::Directory);
        assert_eq!(
            first,
            files.entry_identity(Path::new("/w/src")).await.expect("still implied")
        );
        assert_ne!(
            first,
            files.entry_identity(Path::new("/w")).await.expect("implied too"),
            "a parent is not its child"
        );
    });
}

#[test]
fn nothing_that_is_not_there_has_an_identity() {
    let files = MemoryFileSystem::new();
    assert!(matches!(
        block_on(files.entry_identity(Path::new("/w/absent.txt"))),
        Err(FsError::NotFound(_))
    ));
}

#[test]
fn writes_are_readable_back() {
    let fs = MemoryFileSystem::new().with_directory("/w");
    let host = memory_host(fs.clone());
    block_on(async {
        host.files()
            .write(Path::new("/w/out.txt"), b"hello")
            .await
            .expect("write");
    });
    assert_eq!(fs.snapshot("/w/out.txt").as_deref(), Some("hello"));
}

#[test]
fn missing_files_report_not_found() {
    let host = memory_host(MemoryFileSystem::new());
    block_on(async {
        let error = host.files().read(Path::new("/nope")).await.expect_err("absent");
        assert!(matches!(error, FsError::NotFound(_)));
    });
}

#[test]
fn a_refused_path_can_still_be_found_and_described_but_not_opened() {
    let files = MemoryFileSystem::new()
        .with_file("/w/locked.txt", "secret\n")
        .with_file("/w/locked/inside.txt", "x\n")
        .with_refused("/w/locked.txt")
        .with_refused("/w/locked");
    let host = memory_host(files);
    block_on(async {
        let fs = host.files();

        assert_eq!(
            fs.canonicalize(Path::new("/w/locked.txt"))
                .await
                .expect("a name is still a name"),
            Path::new("/w/locked.txt")
        );
        assert_eq!(
            fs.metadata(Path::new("/w/locked.txt"))
                .await
                .expect("a stat still answers")
                .len,
            7
        );

        assert!(matches!(
            fs.read(Path::new("/w/locked.txt")).await,
            Err(FsError::PermissionDenied(_))
        ));
        assert!(matches!(
            fs.read_prefix(Path::new("/w/locked.txt"), 4).await,
            Err(FsError::PermissionDenied(_))
        ));
        assert!(matches!(
            fs.write(Path::new("/w/locked.txt"), b"x").await,
            Err(FsError::PermissionDenied(_))
        ));
        assert!(matches!(
            fs.read_dir(Path::new("/w/locked")).await,
            Err(FsError::PermissionDenied(_))
        ));
    });
}

/// Opens the one directory a staging test needs, by walking to it.
async fn directory_of(files: &MemoryFileSystem, names: &[&str]) -> Box<dyn Directory> {
    let tree: &dyn DirectoryTree = files;
    let mut dir = tree.root().await.expect("root opens");
    for name in names {
        dir = match dir.open_child(name).await.expect("opens") {
            Child::Directory(next) => next,
            Child::SymLink => panic!("{name} is a link"),
        };
    }
    dir
}

#[test]
fn a_staged_file_is_created_under_a_name_nothing_else_holds() {
    let files = MemoryFileSystem::new().with_file("/w/taken.txt", "hello");
    block_on(async {
        let dir = directory_of(&files, &["w"]).await;
        assert!(matches!(
            dir.create_child_file("taken.txt", FilePermissions::DEFAULT_FILE).await,
            Err(FsError::AlreadyExists(_))
        ));
        let staged = dir
            .create_child_file("free.txt", FilePermissions::DEFAULT_FILE)
            .await
            .expect("the name is free");
        assert_eq!(staged.read_all().await.expect("readable"), Vec::<u8>::new());
    });
}

#[test]
fn what_a_staged_file_reads_back_is_what_was_written_to_it() {
    let files = MemoryFileSystem::new().with_directory("/w");
    block_on(async {
        let dir = directory_of(&files, &["w"]).await;
        let mut staged = dir
            .create_child_file("stage", FilePermissions::DEFAULT_FILE)
            .await
            .expect("the name is free");
        staged.write_all(b"first ").await.expect("writable");
        staged.write_all(b"second").await.expect("writable");
        staged.sync().await.expect("syncable");

        assert_eq!(staged.read_all().await.expect("readable"), b"first second");
        let state = staged.state().await.expect("describable");
        assert_eq!(state.size, 12);
        assert_eq!(state.names, 1);
        assert_eq!(state.permissions, FilePermissions::DEFAULT_FILE);
    });
}

/// The case a commit guards against: someone else writes to the staging
/// name between the write and the check.
#[test]
fn a_staged_file_reads_back_what_someone_else_put_under_its_name() {
    let files = MemoryFileSystem::new().with_directory("/w");
    block_on(async {
        let dir = directory_of(&files, &["w"]).await;
        let mut staged = dir
            .create_child_file("stage", FilePermissions::DEFAULT_FILE)
            .await
            .expect("the name is free");
        staged.write_all(b"mine").await.expect("writable");

        files.write(Path::new("/w/stage"), b"theirs").await.expect("writable");

        assert_eq!(staged.read_all().await.expect("readable"), b"theirs");
    });
}

#[test]
fn a_staged_file_keeps_the_bits_it_was_last_given() {
    let files = MemoryFileSystem::new().with_directory("/w");
    block_on(async {
        let dir = directory_of(&files, &["w"]).await;
        let mut staged = dir
            .create_child_file("stage", FilePermissions::from_mode(0o600))
            .await
            .expect("the name is free");
        assert_eq!(
            staged.state().await.expect("describable").permissions,
            FilePermissions::from_mode(0o600)
        );

        staged
            .set_permissions(FilePermissions::from_mode(0o640))
            .await
            .expect("settable");
        assert_eq!(
            dir.child_state("stage").await.expect("it is there").permissions,
            FilePermissions::from_mode(0o640)
        );
    });
}

#[test]
fn a_child_rename_moves_the_entry_without_making_it_another_entry() {
    let files = MemoryFileSystem::new()
        .with_file("/w/before", "hello")
        .with_file("/w/after", "goodbye");
    block_on(async {
        let dir = directory_of(&files, &["w"]).await;
        let before = dir.child_identity("before").await.expect("it is there");

        dir.rename_child("before", "after").await.expect("movable");

        assert_eq!(files.snapshot("/w/after"), Some("hello".to_owned()));
        assert_eq!(
            dir.child_identity("after").await.expect("it is there"),
            before,
            "a rename gives an entry another name, not another identity"
        );
        assert!(matches!(dir.child_identity("before").await, Err(FsError::NotFound(_))));
    });
}

#[test]
fn a_directory_is_created_only_where_nothing_answers_yet() {
    let files = MemoryFileSystem::new().with_file("/w/taken", "hello");
    block_on(async {
        let dir = directory_of(&files, &["w"]).await;
        dir.create_child_dir("fresh").await.expect("nothing is there");
        assert!(matches!(
            dir.create_child_dir("fresh").await,
            Err(FsError::AlreadyExists(_))
        ));
        assert!(matches!(
            dir.create_child_dir("taken").await,
            Err(FsError::AlreadyExists(_))
        ));
    });
}

#[test]
fn a_directory_that_still_holds_a_name_is_not_removed() {
    let files = MemoryFileSystem::new()
        .with_directory("/w/empty")
        .with_file("/w/full/inner.txt", "hello");
    block_on(async {
        let dir = directory_of(&files, &["w"]).await;
        assert!(matches!(dir.remove_child_dir("full").await, Err(FsError::NotEmpty(_))));
        dir.remove_child_dir("empty").await.expect("nothing is in it");
        assert!(matches!(dir.child_identity("empty").await, Err(FsError::NotFound(_))));
    });
}

#[test]
fn removing_a_child_file_leaves_a_directory_of_the_same_name_alone() {
    let files = MemoryFileSystem::new()
        .with_file("/w/file", "hello")
        .with_file("/w/dir/inner", "hello");
    block_on(async {
        let dir = directory_of(&files, &["w"]).await;
        assert!(matches!(dir.remove_child_file("dir").await, Err(FsError::WrongKind(_))));
        dir.remove_child_file("file").await.expect("it is there");
        assert!(matches!(dir.remove_child_file("file").await, Err(FsError::NotFound(_))));
    });
}

#[test]
fn a_scripted_terminal_hands_out_its_events_once_and_none_again() {
    let mut handle = ScriptedTerminalHandle::new().saying(TerminalEvent::Output(b"hi".to_vec()));
    let mut first = handle.events().expect("nothing has read the events yet");
    assert!(
        handle.events().is_none(),
        "a second reader would only see what the first one left"
    );
    let events: Vec<_> = block_on(async {
        let mut items = Vec::new();
        while let Some(item) = std::future::poll_fn(|cx| first.as_mut().poll_next(cx)).await {
            items.push(item);
        }
        items
    });
    assert_eq!(events, vec![Ok(TerminalEvent::Output(b"hi".to_vec()))]);
}

#[test]
fn a_scripted_terminal_remembers_what_it_was_written_resized_and_signalled() {
    let handle = ScriptedTerminalHandle::new();
    block_on(async {
        handle.write(b"ls\n").await.expect("not yet ended");
        handle.resize(TerminalSize::new(40, 100)).await.expect("not yet ended");
        handle.signal(TerminalSignal::Interrupt).await.expect("not yet ended");
        handle.close(Duration::from_millis(50)).await;
    });
    assert_eq!(handle.written(), vec![b"ls\n".to_vec()]);
    assert_eq!(handle.resized(), vec![TerminalSize::new(40, 100)]);
    assert_eq!(handle.signalled(), vec![TerminalSignal::Interrupt]);
    assert_eq!(handle.closed(), Some(Duration::from_millis(50)));
}

#[test]
fn a_terminal_that_has_ended_refuses_writes_resizes_and_signals() {
    let handle = ScriptedTerminalHandle::new().ended();
    block_on(async {
        assert_eq!(handle.write(b"ls\n").await, Err(TerminalSessionError::Ended));
        assert_eq!(
            handle.resize(TerminalSize::new(24, 80)).await,
            Err(TerminalSessionError::Ended)
        );
        assert_eq!(
            handle.signal(TerminalSignal::Kill).await,
            Err(TerminalSessionError::Ended)
        );
    });
}

#[test]
fn scripted_terminal_sessions_hands_out_scripted_opens_in_order_and_remembers_the_launches() {
    let sessions = ScriptedTerminalSessions::new()
        .answering(ScriptedTerminalHandle::new())
        .then_refusing(TerminalSessionError::Refused("no more ptys".to_owned()));
    let launch = TerminalLaunch::bare(Command::new("bash"), TerminalSize::new(24, 80));
    block_on(async {
        sessions
            .open(launch.clone())
            .await
            .expect("the first open was scripted to succeed");
        assert_eq!(
            sessions.open(launch.clone()).await.err(),
            Some(TerminalSessionError::Refused("no more ptys".to_owned()))
        );
    });
    assert_eq!(sessions.opened().len(), 2);
}

#[test]
fn a_directory_a_builder_implied_stays_when_what_is_under_it_is_taken_out() {
    let fs = MemoryFileSystem::new()
        .with_file("/w/removed/inner/f", "body")
        .with_file("/w/renamed/inner/f", "body");
    block_on(async {
        fs.remove(Path::new("/w/removed/inner/f")).await.expect("the file");
        fs.remove_dir(Path::new("/w/removed/inner"))
            .await
            .expect("its directory stays, and is empty");
        fs.write(Path::new("/w/removed/again"), b"body")
            .await
            .expect("the directory above stays");
        fs.rename(Path::new("/w/renamed/inner"), Path::new("/w/moved"))
            .await
            .expect("the directory");
        fs.write(Path::new("/w/renamed/again"), b"body")
            .await
            .expect("the directory above stays");
    });
}
