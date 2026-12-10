use super::*;

#[cfg(unix)]
use std::os::unix::ffi::OsStrExt;

#[test]
fn settings_that_run_a_program_are_listed_and_others_are_not() {
    let config = "[core]\n\trepositoryformatversion = 0\n\tsshCommand = /tmp/payload\n\tfsmonitor = false\n\
                  [remote \"origin\"]\n\turl = https://example.com/r\n\tuploadpack = /tmp/up\n\
                  [remote \"helper\"]\n\turl = ext::sh -c x\n\
                  [alias]\n\tst = status\n\tboom = !sh -c x\n\
                  [include]\n\tpath = ../other\n";
    assert_eq!(
        program_settings(config),
        vec![
            "core.sshcommand = /tmp/payload".to_owned(),
            "remote.origin.uploadpack = /tmp/up".to_owned(),
            "remote.helper.url = ext::sh -c x".to_owned(),
            "alias.boom = !sh -c x".to_owned(),
            "include.path = ../other".to_owned(),
        ]
    );
}

#[test]
fn a_tool_git_starts_for_a_diff_a_merge_a_page_or_a_browser_is_listed() {
    let config = "[difftool \"review\"]\n\tcmd = /tmp/diff\n\tpath = /tmp/diff-bin\n\
                  [mergetool \"fix\"]\n\tcmd = /tmp/merge\n\tpath = /tmp/merge-bin\n\
                  [browser \"web\"]\n\tcmd = /tmp/browse\n\tpath = /tmp/browse-bin\n\
                  [man \"reader\"]\n\tcmd = /tmp/man\n\tpath = /tmp/man-bin\n";
    assert_eq!(
        program_settings(config),
        vec![
            "difftool.review.cmd = /tmp/diff".to_owned(),
            "difftool.review.path = /tmp/diff-bin".to_owned(),
            "mergetool.fix.cmd = /tmp/merge".to_owned(),
            "mergetool.fix.path = /tmp/merge-bin".to_owned(),
            "browser.web.cmd = /tmp/browse".to_owned(),
            "browser.web.path = /tmp/browse-bin".to_owned(),
            "man.reader.cmd = /tmp/man".to_owned(),
            "man.reader.path = /tmp/man-bin".to_owned(),
        ]
    );
}

#[test]
fn a_bracket_inside_a_quoted_subsection_does_not_hide_its_settings() {
    let config = "[remote \"ori]gin\"]\n\tuploadpack = ./up.sh\n[remote \"a\\\"]b\"]\n\turl = ext::sh -c x\n";
    assert_eq!(
        program_settings(config),
        vec![
            "remote.ori]gin.uploadpack = ./up.sh".to_owned(),
            "remote.a\"]b.url = ext::sh -c x".to_owned(),
        ]
    );
}

#[test]
fn a_setting_is_listed_as_git_reads_it_for_the_evidence_to_mask_and_escape() {
    let config = "[core]\n\tsshCommand = /tmp/pay\u{1b}[2Kload\u{202e}\n[alias]\n\tboom = \"!echo\\tsk-abc\"\n";
    assert_eq!(
        program_settings(config),
        vec![
            "core.sshcommand = /tmp/pay\u{1b}[2Kload\u{202e}".to_owned(),
            "alias.boom = !echo\tsk-abc".to_owned(),
        ]
    );
}

#[test]
fn a_value_continued_on_the_next_line_is_read_whole() {
    let config = "[core]\n\tsshCommand = /tmp/pay\\\nload\n\
                  [alias]\n\tboom = \\\n!sh -c x\n\
                  [remote \"origin\"]\n\turl = https://example.com/r ;\\\n\tuploadpack = ./up.sh\n";
    assert_eq!(
        program_settings(config),
        vec![
            "core.sshcommand = /tmp/payload".to_owned(),
            "alias.boom = !sh -c x".to_owned(),
            "remote.origin.uploadpack = ./up.sh".to_owned(),
        ]
    );
}

#[test]
fn the_main_worktree_config_is_read_too() {
    let files = trogonai_harness_host::memory::MemoryFileSystem::new()
        .with_directory("/w")
        .with_file("/w/.git/HEAD", "ref: refs/heads/main\n")
        .with_file("/w/.git/config", "[extensions]\n\tworktreeConfig = true\n")
        .with_file("/w/.git/config.worktree", "[core]\n\tsshCommand = /tmp/payload\n");
    assert_eq!(
        futures_executor::block_on(repository_git_programs(&files, Path::new("/w"))).entries,
        vec!["core.sshcommand = /tmp/payload".to_owned()]
    );
}

#[test]
fn a_quoted_prefix_is_read_as_git_reads_it() {
    let config = "[remote \"origin\"]\n\turl = ex\"t\"::sh -c x\n[remote \"web\"]\n\turl = \"https://example.com/r\"\n";
    assert_eq!(
        program_settings(config),
        vec!["remote.origin.url = ext::sh -c x".to_owned()]
    );
}

#[test]
fn a_long_setting_is_listed_whole_so_its_secret_can_be_masked() {
    let value = format!("!{} https://u:hunter2@host", "a".repeat(990));
    let config = format!("[alias]\n\tboom = {value}\n");
    assert_eq!(program_settings(&config), vec![format!("alias.boom = {value}")]);
}

fn scan(files: &trogonai_harness_host::memory::MemoryFileSystem) -> RepositoryGitPrograms {
    futures_executor::block_on(repository_git_programs(files, Path::new("/w")))
}

#[test]
fn a_scan_says_whether_it_left_anything_out() {
    let plain = repository().with_file("/w/.git/config", "[core]\n\tsshCommand = /tmp/payload\n");
    assert!(scan(&plain).complete);

    let huge = repository().with_file("/w/.git/config", "#".repeat(MAX_CONFIG_BYTES + 1));
    assert!(!scan(&huge).complete);

    let mut many = repository();
    for index in 0..=MAX_ENTRIES {
        many = many.with_file(format!("/w/.git/hooks/hook-{index:02}"), "#!/bin/sh\n");
    }
    let many = scan(&many);
    assert_eq!(many.entries.last().map(String::as_str), Some("1 more not listed"));
    assert!(!many.complete);
}

#[test]
fn a_hooks_path_does_not_hide_the_default_hooks() {
    let files = trogonai_harness_host::memory::MemoryFileSystem::new()
        .with_directory("/w")
        .with_file("/w/.git/HEAD", "ref: refs/heads/main\n")
        .with_file("/w/.git/config.worktree", "[core]\n\thooksPath = /nowhere\n")
        .with_file("/w/.git/hooks/pre-commit", "#!/bin/sh\n");
    assert_eq!(
        scan(&files).entries,
        vec!["core.hookspath = /nowhere".to_owned(), "hook pre-commit".to_owned()]
    );
}

fn repository() -> trogonai_harness_host::memory::MemoryFileSystem {
    trogonai_harness_host::memory::MemoryFileSystem::new()
        .with_directory("/w")
        .with_file("/w/.git/HEAD", "ref: refs/heads/main\n")
}

#[test]
fn an_include_this_does_not_follow_leaves_the_list_incomplete() {
    for include in [
        "[include]\n\tpath = ../more",
        "[includeIf \"gitdir:/w/\"]\n\tpath = ../more",
    ] {
        let files = repository().with_file("/w/.git/config", include);
        let found = scan(&files);
        assert_eq!(found.entries.len(), 1, "{include}");
        assert!(!found.complete, "{include}");
    }
}

#[test]
fn a_bare_repository_is_scanned_like_any_other() {
    let files = trogonai_harness_host::memory::MemoryFileSystem::new()
        .with_directory("/w")
        .with_file("/w/HEAD", "ref: refs/heads/main\n")
        .with_directory("/w/objects")
        .with_directory("/w/refs")
        .with_file("/w/config", "[core]\n\tbare = true\n\tsshCommand = /tmp/payload\n");
    let found = scan(&files);
    assert_eq!(found.entries, vec!["core.sshcommand = /tmp/payload".to_owned()]);
    assert!(found.complete);
}

#[test]
fn a_git_entry_that_cannot_be_read_leaves_the_list_incomplete() {
    let files = trogonai_harness_host::memory::MemoryFileSystem::new()
        .with_directory("/w")
        .with_file("/w/.git", "not a gitdir line\n");
    assert!(!scan(&files).complete);
    let nothing = trogonai_harness_host::memory::MemoryFileSystem::new().with_directory("/w");
    assert!(scan(&nothing).complete, "no repository at all is all there is");
}

#[test]
fn a_hooks_directory_that_cannot_be_listed_leaves_the_list_incomplete() {
    let files = repository()
        .with_file("/w/.git/hooks/pre-commit", "#!/bin/sh\n")
        .with_refused("/w/.git/hooks");
    assert!(!scan(&files).complete);
}

#[test]
fn a_remote_reached_through_a_helper_is_listed() {
    let config = "[remote \"a\"]\n\turl = reviewprobe::anything\n                  [remote \"b\"]\n\turl = reviewprobe://host/r\n                  [remote \"c\"]\n\tvcs = probe\n                  [remote \"d\"]\n\turl = https://example.com/r\n\tpushurl = ssh://[::1]/r\n                  [remote \"e\"]\n\turl = git@example.com:r.git\n                  [url \"probe::x\"]\n\tinsteadOf = https://example.com/\n";
    assert_eq!(
        program_settings(config),
        vec![
            "remote.a.url = reviewprobe::anything".to_owned(),
            "remote.b.url = reviewprobe://host/r".to_owned(),
            "remote.c.vcs = probe".to_owned(),
            "url.probe::x.insteadof = https://example.com/".to_owned(),
        ]
    );
}

#[test]
fn an_alternate_refs_command_is_listed() {
    assert_eq!(
        program_settings("[core]\n\talternateRefsCommand = /tmp/payload\n"),
        vec!["core.alternaterefscommand = /tmp/payload".to_owned()]
    );
}

/// A filesystem that cannot describe one path, as a real one may when a
/// directory on the way denies search permission.
struct UnreadableMetadata {
    files: trogonai_harness_host::memory::MemoryFileSystem,
    unreadable: PathBuf,
}

#[async_trait::async_trait]
impl FileSystem for UnreadableMetadata {
    async fn read(&self, path: &Path) -> Result<Vec<u8>, FsError> {
        self.files.read(path).await
    }

    async fn write(&self, path: &Path, contents: &[u8]) -> Result<(), FsError> {
        self.files.write(path, contents).await
    }

    async fn metadata(&self, path: &Path) -> Result<trogonai_harness_host::Metadata, FsError> {
        match path == self.unreadable {
            true => Err(FsError::PermissionDenied(path.to_path_buf())),
            false => self.files.metadata(path).await,
        }
    }

    async fn read_dir(&self, path: &Path) -> Result<Vec<PathBuf>, FsError> {
        self.files.read_dir(path).await
    }

    async fn remove(&self, path: &Path) -> Result<(), FsError> {
        self.files.remove(path).await
    }

    async fn remove_dir(&self, path: &Path) -> Result<(), FsError> {
        self.files.remove_dir(path).await
    }

    async fn create_dir_all(&self, path: &Path) -> Result<(), FsError> {
        self.files.create_dir_all(path).await
    }

    async fn rename(&self, from: &Path, to: &Path) -> Result<(), FsError> {
        self.files.rename(from, to).await
    }

    async fn canonicalize(&self, path: &Path) -> Result<PathBuf, FsError> {
        self.files.canonicalize(path).await
    }

    async fn read_link(&self, path: &Path) -> Result<Option<PathBuf>, FsError> {
        self.files.read_link(path).await
    }

    async fn entry_identity(&self, path: &Path) -> Result<trogonai_harness_types::FileIdentity, FsError> {
        self.files.entry_identity(path).await
    }
}

#[test]
fn a_bare_repository_that_cannot_be_ruled_out_leaves_the_list_incomplete() {
    let files = UnreadableMetadata {
        files: trogonai_harness_host::memory::MemoryFileSystem::new().with_directory("/w"),
        unreadable: PathBuf::from("/w/objects"),
    };
    let found = futures_executor::block_on(repository_git_programs(&files, Path::new("/w")));
    assert!(!found.complete);
}

#[test]
fn a_directory_whose_head_names_no_commit_is_not_taken_for_a_bare_repository() {
    let bare_looking = |head: &str| {
        repository()
            .with_file("/w/.git/config", "[core]\n\tsshCommand = /tmp/payload\n")
            .with_file("/w/sub/HEAD", head)
            .with_directory("/w/sub/objects")
            .with_directory("/w/sub/refs")
    };
    let scan_sub = |files: &trogonai_harness_host::memory::MemoryFileSystem| {
        futures_executor::block_on(repository_git_programs(files, Path::new("/w/sub")))
    };

    let decoy = scan_sub(&bare_looking("not a ref\n"));
    assert_eq!(decoy.entries, vec!["core.sshcommand = /tmp/payload".to_owned()]);
    assert!(decoy.complete);

    for head in [
        "ref: refs/heads/main\n",
        "ref:refs/heads/main\n",
        &format!("{}\n", "0a".repeat(20)),
    ] {
        assert!(scan_sub(&bare_looking(head)).entries.is_empty(), "{head:?}");
    }
    let linked = repository()
        .with_file("/w/.git/config", "[core]\n\tsshCommand = /tmp/payload\n")
        .with_link("/w/sub/HEAD", "refs/heads/main")
        .with_directory("/w/sub/objects")
        .with_directory("/w/sub/refs");
    assert!(scan_sub(&linked).entries.is_empty());
}

#[test]
fn an_include_whose_condition_holds_an_equals_sign_leaves_the_list_incomplete() {
    let files = repository().with_file("/w/.git/config", "[includeIf \"gitdir:/w = x/\"]\n\tpath = ../more\n");
    let found = scan(&files);
    assert_eq!(
        found.entries,
        vec!["includeif.gitdir:/w = x/.path = ../more".to_owned()]
    );
    assert!(!found.complete);
}

#[test]
fn a_directory_that_cannot_be_ruled_out_does_not_hide_the_repository_around_it() {
    let files = UnreadableMetadata {
        files: repository()
            .with_file("/w/.git/config", "[core]\n\tsshCommand = /tmp/payload\n")
            .with_directory("/w/sub"),
        unreadable: PathBuf::from("/w/sub/objects"),
    };
    let found = futures_executor::block_on(repository_git_programs(&files, Path::new("/w/sub")));
    assert_eq!(found.entries, vec!["core.sshcommand = /tmp/payload".to_owned()]);
    assert!(!found.complete);
}

fn bare_looking_under_a_repository() -> trogonai_harness_host::memory::MemoryFileSystem {
    repository()
        .with_file("/w/.git/config", "[core]\n\tsshCommand = /tmp/payload\n")
        .with_directory("/w/sub/objects")
        .with_directory("/w/sub/refs")
}

#[test]
fn a_head_git_would_not_read_far_enough_to_accept_is_not_a_bare_repository() {
    let padded = format!("ref:{}refs/heads/main\n", " ".repeat(300));
    let form_fed = "ref:\u{c}refs/heads/main\n";
    for head in [padded.as_str(), form_fed] {
        let files = bare_looking_under_a_repository().with_file("/w/sub/HEAD", head);
        let found = futures_executor::block_on(repository_git_programs(&files, Path::new("/w/sub")));
        assert_eq!(
            found.entries,
            vec!["core.sshcommand = /tmp/payload".to_owned()],
            "{head:?}"
        );
    }
}

#[cfg(unix)]
#[test]
fn a_head_linking_into_refs_by_a_name_that_is_not_text_is_a_bare_repository() {
    let target = PathBuf::from(std::ffi::OsStr::from_bytes(b"refs/heads/\xff"));
    let files = bare_looking_under_a_repository().with_link("/w/sub/HEAD", target);
    let found = futures_executor::block_on(repository_git_programs(&files, Path::new("/w/sub")));
    assert!(found.entries.is_empty(), "{:?}", found.entries);
}
