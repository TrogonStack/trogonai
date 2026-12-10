#![allow(clippy::expect_used)]
//! Resolution against a filesystem that has symlinks.
//!
//! The in-memory host has none, so the escapes this crate exists to close
//! cannot be shown with it. This tree can hold a link, including a dangling
//! one, which is the case a create target is chased through.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use async_trait::async_trait;
use futures_executor::block_on;
use trogonai_harness_host::{FileSystem, FsError, Metadata};
use trogonai_harness_types::FileIdentity;
use trogonai_harness_types::path;
use trogonai_harness_workspace::{
    EntryExpectation, PathResolver, PathScope, ResolveError, ResolveMode, ResolvedEntry, WorkspaceRoot,
};

#[derive(Debug, Clone)]
enum Entry {
    File,
    Dir,
    Link(PathBuf),
}

#[derive(Debug, Default)]
struct Tree {
    entries: BTreeMap<PathBuf, Entry>,
}

impl Tree {
    fn with(mut self, path: &str, entry: Entry) -> Self {
        self.entries.insert(PathBuf::from(path), entry);
        self
    }

    fn file(self, path: &str) -> Self {
        self.with(path, Entry::File)
    }

    fn dir(self, path: &str) -> Self {
        self.with(path, Entry::Dir)
    }

    fn link(self, path: &str, target: &str) -> Self {
        self.with(path, Entry::Link(PathBuf::from(target)))
    }

    fn link_at(&self, path: &Path) -> Option<PathBuf> {
        match self.entries.get(path) {
            Some(Entry::Link(target)) => Some(target.clone()),
            _ => None,
        }
    }

    fn is_dir(&self, path: &Path) -> bool {
        matches!(self.entries.get(path), Some(Entry::Dir))
            || self
                .entries
                .keys()
                .any(|candidate| candidate != path && candidate.starts_with(path))
    }
}

#[async_trait]
impl FileSystem for Tree {
    async fn read(&self, _path: &Path) -> Result<Vec<u8>, FsError> {
        unimplemented!("resolution never reads")
    }

    async fn write(&self, _path: &Path, _contents: &[u8]) -> Result<(), FsError> {
        unimplemented!("resolution never writes")
    }

    async fn metadata(&self, path: &Path) -> Result<Metadata, FsError> {
        if path == Path::new("/") || self.entries.contains_key(path) || self.is_dir(path) {
            return Ok(Metadata {
                is_dir: self.is_dir(path),
                is_file: !self.is_dir(path),
                len: 0,
                modified: None,
            });
        }
        Err(FsError::NotFound(path.to_path_buf()))
    }

    async fn read_dir(&self, _path: &Path) -> Result<Vec<PathBuf>, FsError> {
        unimplemented!("resolution never lists")
    }

    async fn entry_identity(&self, _path: &Path) -> Result<FileIdentity, FsError> {
        unimplemented!("resolution never asks what a file is")
    }

    async fn remove(&self, _path: &Path) -> Result<(), FsError> {
        unimplemented!("resolution never removes")
    }

    async fn remove_dir(&self, _path: &Path) -> Result<(), FsError> {
        unimplemented!("resolution never removes a directory")
    }

    async fn create_dir_all(&self, _path: &Path) -> Result<(), FsError> {
        unimplemented!("resolution never creates a directory")
    }

    async fn rename(&self, _from: &Path, _to: &Path) -> Result<(), FsError> {
        unimplemented!("resolution never moves anything")
    }

    async fn canonicalize(&self, path: &Path) -> Result<PathBuf, FsError> {
        let mut resolved = PathBuf::from("/");
        for component in path::normalize(path).components().skip(1) {
            resolved.push(component);
            let mut hops = 0;
            while let Some(target) = self.link_at(&resolved) {
                hops += 1;
                if hops > 40 {
                    return Err(FsError::Other {
                        path: path.to_path_buf(),
                        message: "too many levels of symbolic links".into(),
                    });
                }
                resolved = match resolved.parent() {
                    Some(parent) => path::resolve_against(parent, &target),
                    None => path::normalize(&target),
                };
            }
        }

        if resolved == Path::new("/") || self.entries.contains_key(&resolved) {
            return Ok(resolved);
        }
        Err(FsError::NotFound(path.to_path_buf()))
    }

    async fn read_link(&self, path: &Path) -> Result<Option<PathBuf>, FsError> {
        Ok(self.link_at(&path::normalize(path)))
    }
}

fn workspace() -> WorkspaceRoot {
    WorkspaceRoot::new("/w").expect("static root")
}

fn resolver(tree: Tree) -> PathResolver {
    PathResolver::new(Arc::new(tree)).with_home("/home/user")
}

fn resolve(tree: Tree, input: &str, mode: ResolveMode, scope: PathScope) -> Result<PathBuf, ResolveError> {
    block_on(resolver(tree).resolve(&workspace(), input, mode, scope))
        .map(trogonai_harness_workspace::ResolvedPath::into_path)
}

fn existing(tree: Tree, input: &str) -> Result<PathBuf, ResolveError> {
    resolve(tree, input, ResolveMode::Existing, PathScope::WorkspaceOnly)
}

fn creating(tree: Tree, input: &str) -> Result<PathBuf, ResolveError> {
    resolve(tree, input, ResolveMode::Create, PathScope::WorkspaceOnly)
}

#[test]
fn a_relative_path_resolves_against_the_workspace() {
    let tree = Tree::default().file("/w/src/lib.rs");
    assert_eq!(
        existing(tree, "src/lib.rs").expect("inside"),
        Path::new("/w/src/lib.rs")
    );
}

#[test]
fn surrounding_whitespace_is_trimmed_off_the_input() {
    let tree = Tree::default().file("/w/src/lib.rs");
    assert_eq!(
        existing(tree, "  src/lib.rs\n").expect("inside"),
        Path::new("/w/src/lib.rs")
    );
}

#[test]
fn an_empty_path_is_refused_before_the_host_is_asked() {
    let tree = Tree::default();
    assert!(matches!(existing(tree, "   \t "), Err(ResolveError::Empty)));
}

#[test]
fn a_path_climbing_out_of_the_workspace_is_refused() {
    let tree = Tree::default().file("/etc/passwd");
    assert!(matches!(
        existing(tree, "../etc/passwd"),
        Err(ResolveError::PathOutsideWorkspace(_))
    ));
}

#[test]
fn an_absolute_path_inside_the_workspace_is_still_accepted() {
    let tree = Tree::default().file("/w/src/lib.rs");
    assert_eq!(
        existing(tree, "/w/src/lib.rs").expect("inside"),
        Path::new("/w/src/lib.rs")
    );
}

#[test]
fn a_symlink_leaving_the_workspace_is_followed_and_then_refused() {
    let tree = Tree::default()
        .dir("/etc")
        .file("/etc/passwd")
        .link("/w/escape", "/etc");
    assert!(matches!(
        existing(tree, "escape/passwd"),
        Err(ResolveError::PathOutsideWorkspace(_))
    ));
}

#[test]
fn leaving_is_allowed_when_the_caller_asked_to_leave() {
    let tree = Tree::default().dir("/etc").file("/etc/passwd");
    assert_eq!(
        resolve(
            tree,
            "/etc/passwd",
            ResolveMode::Existing,
            PathScope::WorkspaceOrExternal,
        )
        .expect("external"),
        Path::new("/etc/passwd")
    );
}

#[test]
fn a_tilde_path_expands_to_the_configured_home() {
    let tree = Tree::default().dir("/home/user").file("/home/user/notes.md");
    assert_eq!(
        resolve(
            tree,
            "~/notes.md",
            ResolveMode::Existing,
            PathScope::WorkspaceOrExternal,
        )
        .expect("home"),
        Path::new("/home/user/notes.md")
    );
}

#[test]
fn a_tilde_path_is_refused_when_no_home_is_configured() {
    let resolver = PathResolver::new(Arc::new(Tree::default()));
    let outcome = block_on(resolver.resolve(
        &workspace(),
        "~/notes.md",
        ResolveMode::Existing,
        PathScope::WorkspaceOrExternal,
    ));
    assert!(matches!(outcome, Err(ResolveError::HomeNotSet)));
}

#[test]
fn another_users_home_is_not_a_shape_the_resolver_expands() {
    let tree = Tree::default();
    assert!(matches!(
        resolve(
            tree,
            "~root/.ssh/id_rsa",
            ResolveMode::Existing,
            PathScope::WorkspaceOrExternal,
        ),
        Err(ResolveError::InvalidPath { .. })
    ));
}

#[test]
fn a_tilde_inside_the_workspace_is_never_expanded() {
    let tree = Tree::default().file("/w/~notes.md");
    assert_eq!(existing(tree, "~notes.md").expect("literal"), Path::new("/w/~notes.md"));
}

#[test]
fn a_create_target_resolves_through_its_nearest_existing_ancestor() {
    let tree = Tree::default().dir("/w/src");
    assert_eq!(
        creating(tree, "src/generated/out.rs").expect("inside"),
        Path::new("/w/src/generated/out.rs")
    );
}

#[test]
fn a_create_target_under_a_file_is_refused() {
    let tree = Tree::default().file("/w/notes.txt");
    assert!(matches!(
        creating(tree, "notes.txt/child"),
        Err(ResolveError::Fs(FsError::WrongKind(_)))
    ));
}

#[test]
fn a_create_target_behind_a_dangling_symlink_that_leaves_is_refused() {
    let tree = Tree::default().dir("/w/dir").link("/w/dir/out", "/outside");
    assert!(matches!(
        creating(tree, "dir/out/file.txt"),
        Err(ResolveError::PathOutsideWorkspace(_))
    ));
}

#[test]
fn a_create_target_behind_a_symlink_that_stays_is_allowed() {
    let tree = Tree::default()
        .dir("/w/dir")
        .dir("/w/real")
        .link("/w/dir/out", "/w/real");
    assert_eq!(
        creating(tree, "dir/out/file.txt").expect("inside"),
        Path::new("/w/real/file.txt")
    );
}

#[test]
fn creating_outside_is_allowed_when_the_caller_asked_to_leave() {
    let tree = Tree::default().dir("/outside");
    assert_eq!(
        resolve(
            tree,
            "/outside/new.txt",
            ResolveMode::Create,
            PathScope::WorkspaceOrExternal,
        )
        .expect("external"),
        Path::new("/outside/new.txt")
    );
}

#[test]
fn a_dot_segment_in_the_root_does_not_turn_the_workspace_into_the_outside() {
    let root = WorkspaceRoot::new("/w/./").expect("static root");
    let tree = Tree::default().file("/w/file.txt");
    let resolved =
        block_on(resolver(tree).resolve(&root, "file.txt", ResolveMode::Existing, PathScope::WorkspaceOrExternal))
            .expect("inside");

    assert_eq!(resolved.as_path(), Path::new("/w/file.txt"));
    assert!(
        !resolved.is_external(),
        "a path in the workspace must not be classified as leaving it"
    );
}

fn entry(tree: Tree, input: &str, expectation: EntryExpectation) -> Result<ResolvedEntry, ResolveError> {
    block_on(resolver(tree).resolve_entry(&workspace(), input, expectation))
}

#[test]
fn a_link_is_named_rather_than_what_it_points_at() {
    let tree = Tree::default().dir("/w").dir("/etc").link("/w/current", "/etc");
    let resolved = entry(tree, "current", EntryExpectation::ParentExists).expect("an entry");
    assert_eq!(resolved.parent(), Path::new("/w"));
    assert_eq!(resolved.name().as_os_str(), "current");
    assert_eq!(
        resolved.to_path(),
        Path::new("/w/current"),
        "following the link would rename `/etc` instead"
    );
}

#[test]
fn a_link_pointing_at_nothing_is_still_an_entry_that_exists() {
    let tree = Tree::default().dir("/w").link("/w/dangling", "/w/gone");
    let resolved = entry(tree, "dangling", EntryExpectation::EntryExists).expect("an entry");
    assert_eq!(resolved.to_path(), Path::new("/w/dangling"));
}

#[test]
fn a_name_nothing_is_under_is_refused_when_the_entry_has_to_be_there() {
    let tree = Tree::default().dir("/w");
    assert!(matches!(
        entry(tree, "free.txt", EntryExpectation::EntryExists),
        Err(ResolveError::Fs(FsError::NotFound(_)))
    ));
}

#[test]
fn a_free_name_is_still_an_entry_when_only_its_directory_has_to_be_there() {
    let tree = Tree::default().dir("/w");
    let resolved = entry(tree, "free.txt", EntryExpectation::ParentExists).expect("an entry");
    assert_eq!(resolved.to_path(), Path::new("/w/free.txt"));
}

#[test]
fn a_directory_that_is_not_there_yet_can_still_be_named_as_the_place_to_create_in() {
    let tree = Tree::default().dir("/w");
    let resolved = entry(tree, "new/dir/file.txt", EntryExpectation::ParentCreatable).expect("an entry");
    assert_eq!(resolved.parent(), Path::new("/w/new/dir"));
    assert_eq!(resolved.name().as_os_str(), "file.txt");
}

#[test]
fn an_entry_whose_directory_leaves_the_workspace_is_refused() {
    let tree = Tree::default()
        .dir("/w")
        .dir("/etc")
        .file("/etc/passwd")
        .link("/w/escape", "/etc");
    assert!(matches!(
        entry(tree, "escape/passwd", EntryExpectation::ParentExists),
        Err(ResolveError::PathOutsideWorkspace(_))
    ));
}
