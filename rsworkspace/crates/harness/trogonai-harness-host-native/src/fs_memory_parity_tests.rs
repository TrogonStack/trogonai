//! The in-memory host held to the real one, name for name.
//!
//! Each case seeds the same tree into a temporary directory and into a
//! [`MemoryFileSystem`] at the same absolute paths, runs one operation on both,
//! and requires the same outcome and the same tree afterwards. The names go
//! through links and `..`, which is where a map keyed by path and an operating
//! system part ways unless the map is told how the system walks a name.

use crate::scratch::TempTree;
use futures_executor::block_on;
use std::fs;
use std::num::NonZeroUsize;
use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};
use trogonai_harness_host::memory::MemoryFileSystem;
use trogonai_harness_host::{
    Child, Directory, DirectoryCoverage, DirectoryEntryLimit, DirectoryTree, FilePermissions, FileSystem, FsError,
};
use trogonai_harness_types::FileKind;

use super::NativeFileSystem;
use crate::directory::NativeDirectoryTree;

enum Seed {
    Dir(&'static str),
    File(&'static str, &'static str, u32),
    Link(&'static str, &'static str),
}

/// One tree for every case.
///
/// `link` leads to a directory whose parent is not the link's own, so `link/..`
/// and the name above `link` are different directories. `hop` is a link whose
/// target steps up after another link, and `abs` leads there by an absolute
/// target. `dangling` and `orphan` lead to nothing, `orphan` through a
/// directory that is not there either, and `loop` leads to itself.
const TREE: &[Seed] = &[
    Seed::Dir("real"),
    Seed::Dir("real/deep"),
    Seed::Dir("real/empty"),
    Seed::File("x", "outer-x", 0o644),
    Seed::File("real/x", "real-x", 0o644),
    Seed::File("real/deep/x", "deep-x", 0o644),
    Seed::File("real/bin", "bin", 0o755),
    Seed::File("real/copy", "copy", 0o644),
    Seed::Link("link", "real/deep"),
    Seed::Link("alias", "real"),
    Seed::Link("real/deep/back", ".."),
    Seed::Link("hop", "link/.."),
    Seed::Link("abs", "ROOT/real/deep"),
    Seed::Link("lnk", "real/x"),
    Seed::Link("dangling", "real/new"),
    Seed::Link("orphan", "missing/new"),
    Seed::Link("loop", "loop"),
    Seed::Link("binlink", "real/bin"),
    Seed::Link("copylink", "real/copy"),
];

/// Everything a case looks at afterwards.
const PROBES: &[&str] = &[
    "x",
    "real/x",
    "real/y",
    "real/z",
    "real/new",
    "real/fresh",
    "real/empty",
    "real/empty2",
    "real/deep",
    "alias",
    "lnk",
    "moved",
    "dangling",
    "missing",
    "made",
    "real/made",
    "real/empty/new",
    "real/empty2/new",
];

struct Twins {
    _tree: TempTree,
    root: PathBuf,
    native: NativeFileSystem,
    memory: MemoryFileSystem,
}

impl Twins {
    fn seeded(label: &str) -> Self {
        let tree = TempTree::new(label);
        let root = fs::canonicalize(tree.root()).unwrap();
        let mut memory = MemoryFileSystem::new();
        for seed in TREE {
            match seed {
                Seed::Dir(path) => {
                    fs::create_dir(root.join(path)).unwrap();
                    memory = memory.with_directory(root.join(path));
                }
                Seed::File(path, contents, mode) => {
                    fs::write(root.join(path), contents).unwrap();
                    fs::set_permissions(root.join(path), fs::Permissions::from_mode(*mode)).unwrap();
                    memory = memory
                        .with_file(root.join(path), contents)
                        .with_permissions(root.join(path), FilePermissions::from_mode(*mode));
                }
                Seed::Link(path, target) => {
                    let target = target.replace("ROOT", &root.display().to_string());
                    std::os::unix::fs::symlink(&target, root.join(path)).unwrap();
                    memory = memory.with_link(root.join(path), target);
                }
            }
        }
        Self {
            _tree: tree,
            root,
            native: NativeFileSystem,
            memory,
        }
    }

    fn native_mode(path: &Path) -> Option<u32> {
        fs::metadata(path)
            .ok()
            .map(|metadata| metadata.permissions().mode() & 0o7777)
    }

    fn memory_mode(&self, path: &Path) -> Option<u32> {
        self.memory.permissions(path).map(FilePermissions::mode)
    }

    /// Runs `op` on both sides and requires the same outcome and the same tree.
    ///
    /// `outcome` is what the real host answered, written down so a case cannot
    /// pass by both sides being wrong in the same way.
    fn agree(&self, op: &Op, outcome: &str, modes: &[&str]) {
        let native = block_on(self.run(&self.native, op));
        let memory = block_on(self.run(&self.memory, op));
        assert_eq!(
            native, outcome,
            "the real host answers {op:?} differently from the case"
        );
        assert_eq!(memory, native, "the in-memory host answers {op:?} differently");
        let native_tree = block_on(self.observe(&self.native));
        let memory_tree = block_on(self.observe(&self.memory));
        assert_eq!(memory_tree, native_tree, "the tree after {op:?} differs");
        for name in modes {
            let path = self.root.join(name);
            assert_eq!(
                self.memory_mode(&path),
                Self::native_mode(&path),
                "the bits on {name} after {op:?} differ"
            );
        }
    }

    async fn run(&self, files: &dyn FileSystem, op: &Op) -> String {
        let at = |name: &str| self.root.join(name);
        match op {
            Op::Read(name) => shape(files.read(&at(name)).await, |bytes| {
                String::from_utf8_lossy(&bytes).into_owned()
            }),
            Op::Canonicalize(name) => shape(files.canonicalize(&at(name)).await, |path| {
                path.strip_prefix(&self.root).unwrap().display().to_string()
            }),
            Op::Kind(name) => shape(files.entry_identity(&at(name)).await, |identity| {
                format!("{:?}", identity.kind)
            }),
            Op::CreateDirAll(name) => shape(files.create_dir_all(&at(name)).await, |()| String::new()),
            Op::RemoveDir(name) => shape(files.remove_dir(&at(name)).await, |()| String::new()),
            Op::CopyPermissions(from, to) => {
                shape(files.copy_permissions(&at(from), &at(to)).await, |()| String::new())
            }
            Op::Remove(name) => shape(files.remove(&at(name)).await, |()| String::new()),
            Op::Rename(from, to) => shape(files.rename(&at(from), &at(to)).await, |()| String::new()),
            Op::Write(name, bytes) => shape(files.write(&at(name), bytes.as_bytes()).await, |()| String::new()),
        }
    }

    async fn observe(&self, files: &dyn FileSystem) -> Vec<String> {
        let mut seen = Vec::new();
        for name in PROBES {
            let path = self.root.join(name);
            let line = match files.entry_identity(&path).await {
                Err(error) => variant(&error),
                Ok(identity) => match identity.kind {
                    FileKind::File => format!("file {}", String::from_utf8_lossy(&files.read(&path).await.unwrap())),
                    FileKind::SymLink => format!("link {:?}", files.read_link(&path).await.unwrap()),
                    other => format!("{other:?}"),
                },
            };
            seen.push(format!("{name}: {line}"));
        }
        seen
    }
}

#[derive(Debug)]
enum Op {
    Read(&'static str),
    Canonicalize(&'static str),
    Kind(&'static str),
    CreateDirAll(&'static str),
    RemoveDir(&'static str),
    CopyPermissions(&'static str, &'static str),
    Remove(&'static str),
    Rename(&'static str, &'static str),
    Write(&'static str, &'static str),
}

/// What an operation answered, with the error reduced to its kind.
fn shape<T>(result: Result<T, FsError>, show: impl FnOnce(T) -> String) -> String {
    match result {
        Ok(value) => format!("ok {}", show(value)).trim_end().to_owned(),
        Err(error) => variant(&error),
    }
}

fn variant(error: &FsError) -> String {
    let text = format!("{error:?}");
    text.split(['(', ' ', '{']).next().unwrap_or_default().to_owned()
}

#[test]
fn a_step_up_after_a_link_applies_to_the_directory_the_link_leads_to() {
    // `link` leads to `real/deep`, so `link/..` is `real`, not the directory
    // `link` sits in. Folding the step up before following the link would read
    // `x` at the root and find `outer-x`.
    for (op, outcome) in [
        (Op::Read("link/../x"), "ok real-x"),
        (Op::Read("link/../../x"), "ok outer-x"),
        (Op::Read("hop/x"), "ok real-x"),
        (Op::Read("abs/../x"), "ok real-x"),
        (Op::Read("alias/deep/back/x"), "ok real-x"),
        (Op::Read("alias/deep/back/../x"), "ok outer-x"),
        (Op::Canonicalize("link/../x"), "ok real/x"),
        (Op::Canonicalize("hop"), "ok real"),
        (Op::Canonicalize("link/.."), "ok real"),
        (Op::Kind("link/../x"), "ok File"),
        (Op::Kind("link/.."), "ok Directory"),
        (Op::Kind("hop"), "ok SymLink"),
        (Op::Kind("hop/x"), "ok File"),
    ] {
        Twins::seeded("dotdot-resolve").agree(&op, outcome, &[]);
    }
}

#[test]
fn removing_a_directory_follows_the_links_above_its_name() {
    for (op, outcome) in [
        (Op::RemoveDir("alias/empty"), "ok"),
        (Op::RemoveDir("link/../empty"), "ok"),
        (Op::RemoveDir("hop/empty"), "ok"),
        (Op::RemoveDir("alias"), "WrongKind"),
        (Op::RemoveDir("alias/deep"), "NotEmpty"),
        (Op::RemoveDir("alias/x"), "WrongKind"),
        (Op::RemoveDir("link/../nowhere"), "NotFound"),
    ] {
        Twins::seeded("dotdot-remove-dir").agree(&op, outcome, &[]);
    }
}

#[test]
fn copying_permissions_follows_links_in_the_names_and_at_their_ends() {
    for (op, outcome) in [
        (Op::CopyPermissions("alias/bin", "alias/copy"), "ok"),
        (Op::CopyPermissions("binlink", "copylink"), "ok"),
        (Op::CopyPermissions("link/../bin", "hop/copy"), "ok"),
        (Op::CopyPermissions("alias/missing", "alias/copy"), "NotFound"),
        (Op::CopyPermissions("alias/bin", "alias/missing"), "NotFound"),
    ] {
        Twins::seeded("dotdot-copy-permissions").agree(&op, outcome, &["real/bin", "real/copy"]);
    }
}

#[test]
fn removing_a_file_follows_the_links_above_its_name_and_unlinks_a_link_last() {
    for (op, outcome) in [
        (Op::Remove("alias/x"), "ok"),
        (Op::Remove("link/../x"), "ok"),
        // A link named last is removed, not the file it leads to.
        (Op::Remove("lnk"), "ok"),
        (Op::Remove("alias"), "ok"),
        (Op::Remove("alias/nowhere"), "NotFound"),
    ] {
        Twins::seeded("dotdot-remove").agree(&op, outcome, &[]);
    }
}

#[test]
fn renaming_follows_the_links_above_both_names_and_moves_a_link_as_a_link() {
    for (op, outcome) in [
        (Op::Rename("alias/x", "alias/y"), "ok"),
        (Op::Rename("link/../x", "alias/z"), "ok"),
        (Op::Rename("x", "link/../y"), "ok"),
        (Op::Rename("alias/empty", "alias/empty2"), "ok"),
        (Op::Rename("lnk", "moved"), "ok"),
        (Op::Rename("alias/nowhere", "alias/y"), "NotFound"),
    ] {
        Twins::seeded("dotdot-rename").agree(&op, outcome, &[]);
    }
}

#[test]
fn writing_follows_links_in_the_name_and_at_its_end() {
    for (op, outcome) in [
        (Op::Write("link/../x", "new"), "ok"),
        (Op::Write("alias/fresh", "fresh"), "ok"),
        // Through a link to a file, the file changes and the link stays.
        (Op::Write("lnk", "through"), "ok"),
        // Through a link to nothing, the file the link names is created.
        (Op::Write("dangling", "made"), "ok"),
    ] {
        Twins::seeded("dotdot-write").agree(&op, outcome, &[]);
    }
}

#[test]
fn a_step_up_out_of_a_missing_name_is_not_found() {
    for op in [
        Op::Read("missing/../x"),
        Op::Read("missing/.."),
        Op::Read("link/missing/../x"),
        Op::Canonicalize("missing/../x"),
        Op::Kind("missing/../x"),
        Op::Write("missing/../x", "new"),
        Op::Remove("missing/../x"),
        Op::RemoveDir("missing/../real/empty"),
        Op::Rename("missing/../x", "moved"),
        Op::Rename("x", "missing/../moved"),
        Op::CopyPermissions("missing/../real/bin", "real/copy"),
    ] {
        Twins::seeded("dotdot-missing").agree(&op, "NotFound", &["real/copy"]);
    }
}

#[test]
fn a_step_up_out_of_a_file_is_the_wrong_kind() {
    for op in [
        Op::Read("x/../x"),
        Op::Read("lnk/../x"),
        Op::Read("x/under/../x"),
        Op::Canonicalize("x/../x"),
        Op::Kind("x/../x"),
        Op::Write("x/../real/new", "new"),
        Op::CreateDirAll("x/../made"),
        Op::Remove("x/../x"),
        Op::RemoveDir("x/../real/empty"),
        Op::Rename("x/../x", "moved"),
        Op::Rename("x", "real/x/../moved"),
        Op::CopyPermissions("x/../real/bin", "real/copy"),
    ] {
        Twins::seeded("dotdot-file").agree(&op, "WrongKind", &["real/copy"]);
    }
}

#[test]
fn creating_directories_creates_the_ones_the_name_steps_back_out_of() {
    Twins::seeded("dotdot-create-dir-all").agree(&Op::CreateDirAll("missing/../real/made"), "ok", &[]);
}

#[test]
fn creating_directories_refuses_a_dangling_link_without_creating_its_target() {
    for name in ["dangling", "dangling/sub", "dangling/../made", "orphan", "orphan/sub"] {
        Twins::seeded("create-dir-dangling").agree(&Op::CreateDirAll(name), "AlreadyExists", &[]);
    }
}

#[test]
fn creating_directories_answers_for_a_name_that_is_taken() {
    for (name, outcome) in [
        ("real", "ok"),
        ("alias", "ok"),
        ("link/..", "ok"),
        ("link/../made", "ok"),
        ("x", "AlreadyExists"),
        ("lnk", "AlreadyExists"),
        ("loop", "AlreadyExists"),
        ("x/sub", "WrongKind"),
        ("lnk/sub", "WrongKind"),
        ("loop/sub", "Other"),
        // What was created before the refusal stays.
        ("missing/../dangling", "AlreadyExists"),
    ] {
        Twins::seeded("create-dir-taken").agree(&Op::CreateDirAll(name), outcome, &[]);
    }
}

#[test]
fn nothing_is_created_through_a_link_that_leads_nowhere() {
    for (op, outcome) in [
        (Op::Write("dangling/sub", "new"), "NotFound"),
        (Op::Write("orphan", "new"), "NotFound"),
        (Op::Rename("x", "dangling/moved"), "NotFound"),
        (Op::Write("lnk/sub", "new"), "WrongKind"),
    ] {
        Twins::seeded("through-dangling").agree(&op, outcome, &[]);
    }
}

#[test]
fn a_parent_made_on_the_way_stays_when_its_child_is_removed() {
    let twins = Twins::seeded("create-dir-parents");
    twins.agree(&Op::CreateDirAll("made/deep"), "ok", &[]);
    twins.agree(&Op::RemoveDir("made/deep"), "ok", &[]);
}

#[test]
fn nothing_is_written_under_a_parent_that_is_not_a_directory() {
    for (op, outcome) in [
        (Op::Write("missing/file", "new"), "NotFound"),
        (Op::Write("real/missing/file", "new"), "NotFound"),
        (Op::Write("x/child", "new"), "WrongKind"),
        (Op::Write("x/under/child", "new"), "WrongKind"),
    ] {
        Twins::seeded("write-parent").agree(&op, outcome, &[]);
    }
}

#[test]
fn nothing_is_renamed_under_a_parent_that_is_not_a_directory() {
    for (op, outcome) in [
        (Op::Rename("x", "missing/moved"), "NotFound"),
        (Op::Rename("lnk", "missing/moved"), "NotFound"),
        (Op::Rename("real/empty", "missing/moved"), "NotFound"),
        (Op::Rename("x", "real/x/moved"), "WrongKind"),
        (Op::Rename("lnk", "x/moved"), "WrongKind"),
    ] {
        Twins::seeded("rename-parent").agree(&op, outcome, &[]);
    }
}

#[test]
fn a_directory_is_not_written_over() {
    for name in ["real", "real/empty", "alias", "link/.."] {
        Twins::seeded("write-directory").agree(&Op::Write(name, "new"), "WrongKind", &[]);
    }
}

#[test]
fn a_rename_answers_for_what_already_sits_at_the_target() {
    for (op, outcome) in [
        (Op::Rename("x", "real/empty"), "WrongKind"),
        (Op::Rename("lnk", "real/empty"), "WrongKind"),
        (Op::Rename("real/empty", "x"), "WrongKind"),
        (Op::Rename("real/empty", "lnk"), "WrongKind"),
        (Op::Rename("real/empty", "alias"), "WrongKind"),
        (Op::Rename("real/empty", "real/deep"), "NotEmpty"),
        (Op::Rename("real/deep", "real"), "NotEmpty"),
        // A link named at either end is the link itself, and it is replaced.
        (Op::Rename("x", "lnk"), "ok"),
        (Op::Rename("lnk", "x"), "ok"),
        // Nothing to move comes before anything about the target.
        (Op::Rename("nowhere", "real/empty"), "NotFound"),
        // An empty directory is replaced, and a name moved onto itself stays.
        (Op::Rename("real/deep", "real/empty"), "ok"),
        (Op::Rename("real", "real"), "ok"),
    ] {
        Twins::seeded("rename-target").agree(&op, outcome, &[]);
    }
}

#[test]
fn a_directory_is_not_renamed_into_its_own_subtree() {
    for op in [
        Op::Rename("real", "real/made"),
        Op::Rename("real", "real/empty"),
        Op::Rename("real", "link/inside"),
        Op::Rename("real/deep", "alias/deep/inside"),
    ] {
        Twins::seeded("rename-subtree").agree(&op, "Other", &[]);
    }
}

async fn open_directory(tree: &dyn DirectoryTree, path: &Path) -> Box<dyn Directory> {
    let mut directory = tree.root().await.unwrap();
    for name in path.components().skip(1) {
        let Child::Directory(child) = directory.open_child(name.as_os_str().to_str().unwrap()).await.unwrap() else {
            panic!("{} is not a directory", path.display());
        };
        directory = child;
    }
    directory
}

impl Twins {
    /// Runs `op` through each side's directory handles and requires the same
    /// outcome and the same tree.
    fn agree_through_handles(
        &self,
        label: &str,
        outcome: &str,
        op: impl Fn(&dyn FileSystem, &dyn DirectoryTree) -> Result<(), FsError>,
    ) {
        let native = shape(op(&self.native, &NativeDirectoryTree::new()), |()| String::new());
        let memory = shape(op(&self.memory, &self.memory), |()| String::new());
        assert_eq!(
            native, outcome,
            "the real host answers {label} differently from the case"
        );
        assert_eq!(memory, native, "the in-memory host answers {label} differently");
        let native_tree = block_on(self.observe(&self.native));
        let memory_tree = block_on(self.observe(&self.memory));
        assert_eq!(memory_tree, native_tree, "the tree after {label} differs");
    }
}

#[derive(Debug, Clone, Copy)]
enum HandleOp {
    CreateFile,
    CreateDir,
    RenameIn,
}

#[test]
fn nothing_is_stored_through_a_handle_whose_directory_was_removed() {
    for op in [HandleOp::CreateFile, HandleOp::CreateDir, HandleOp::RenameIn] {
        let twins = Twins::seeded("removed-handle");
        twins.agree_through_handles(&format!("{op:?}"), "NotFound", |files, tree| {
            block_on(async {
                let real = open_directory(tree, &twins.root.join("real")).await;
                let gone = open_directory(tree, &twins.root.join("real/empty")).await;
                files.remove_dir(&twins.root.join("real/empty")).await.unwrap();
                match op {
                    HandleOp::CreateFile => gone
                        .create_child_file("new", FilePermissions::DEFAULT_FILE)
                        .await
                        .map(drop),
                    HandleOp::CreateDir => gone.create_child_dir("new").await,
                    HandleOp::RenameIn => real.rename_child_to("x", gone.as_ref(), "moved", true).await,
                }
            })
        });
    }
}

#[test]
fn a_rename_through_handles_answers_for_what_sits_at_the_target() {
    for (from, to, replace, outcome) in [
        ("x", "empty", true, "WrongKind"),
        ("empty", "x", true, "WrongKind"),
        ("empty", "deep", true, "NotEmpty"),
        ("deep", "empty", true, "ok"),
        ("nowhere", "x", false, "NotFound"),
    ] {
        let twins = Twins::seeded("rename-handles");
        twins.agree_through_handles(&format!("{from} -> {to}"), outcome, |_, tree| {
            block_on(async {
                let real = open_directory(tree, &twins.root.join("real")).await;
                real.rename_child_to(from, real.as_ref(), to, replace).await
            })
        });
    }
}

#[test]
fn nothing_is_stored_through_a_handle_whose_directory_was_made_again() {
    // The handle is for the directory that was removed, not for whatever is
    // later made at its name.
    for op in [HandleOp::CreateFile, HandleOp::CreateDir, HandleOp::RenameIn] {
        let twins = Twins::seeded("recreated-handle");
        twins.agree_through_handles(&format!("{op:?}"), "NotFound", |files, tree| {
            block_on(async {
                let real = open_directory(tree, &twins.root.join("real")).await;
                let gone = open_directory(tree, &twins.root.join("real/empty")).await;
                files.remove_dir(&twins.root.join("real/empty")).await.unwrap();
                files.create_dir_all(&twins.root.join("real/empty")).await.unwrap();
                match op {
                    HandleOp::CreateFile => gone
                        .create_child_file("new", FilePermissions::DEFAULT_FILE)
                        .await
                        .map(drop),
                    HandleOp::CreateDir => gone.create_child_dir("new").await,
                    HandleOp::RenameIn => real.rename_child_to("x", gone.as_ref(), "moved", true).await,
                }
            })
        });
    }
}

#[test]
fn a_handle_follows_its_directory_to_the_name_it_was_renamed_to() {
    // The handle is for the directory, wherever it is called, so storing through
    // it lands in the renamed directory and the old name stays empty.
    for op in [HandleOp::CreateFile, HandleOp::CreateDir, HandleOp::RenameIn] {
        let twins = Twins::seeded("renamed-handle");
        twins.agree_through_handles(&format!("{op:?}"), "ok", |files, tree| {
            block_on(async {
                let real = open_directory(tree, &twins.root.join("real")).await;
                let moved = open_directory(tree, &twins.root.join("real/empty")).await;
                files
                    .rename(&twins.root.join("real/empty"), &twins.root.join("real/empty2"))
                    .await
                    .unwrap();
                match op {
                    HandleOp::CreateFile => moved
                        .create_child_file("new", FilePermissions::DEFAULT_FILE)
                        .await
                        .map(drop),
                    HandleOp::CreateDir => moved.create_child_dir("new").await,
                    HandleOp::RenameIn => real.rename_child_to("x", moved.as_ref(), "new", true).await,
                }
            })
        });
    }
}

#[test]
fn a_handle_on_a_removed_directory_still_lists_it_as_empty() {
    // A removed directory stays alive while a handle holds it, so listing
    // through the handle reads the empty directory rather than failing.
    for bounded in [false, true] {
        let twins = Twins::seeded("removed-listing");
        twins.agree_through_handles(&format!("bounded {bounded}"), "ok", |files, tree| {
            block_on(async {
                let gone = open_directory(tree, &twins.root.join("real/empty")).await;
                files.remove_dir(&twins.root.join("real/empty")).await.unwrap();
                let listed = if bounded {
                    let batch = gone
                        .children_bounded(DirectoryEntryLimit::new(NonZeroUsize::MIN))
                        .await?;
                    assert_eq!(batch.coverage(), DirectoryCoverage::Complete);
                    assert_eq!(batch.raw_entries(), 0);
                    batch.into_entries()
                } else {
                    gone.children().await?
                };
                assert!(listed.is_empty(), "a removed directory lists {listed:?}");
                Ok(())
            })
        });
    }
}
