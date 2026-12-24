use futures_executor::block_on;
use trogonai_harness_host::env::MapEnvironment;
use trogonai_harness_host::memory::MemoryFileSystem;

use super::super::layout::fixture::with_git_dir;
use super::*;
use trogonai_harness_host::FileSystem;

fn parse(bytes: &[u8]) -> Result<Vec<Entry>, InvalidConfig> {
    let mut budget = crate::discovery_budget::DiscoveryBudget::new(crate::discovery_budget::DiscoveryLimits::default());
    super::parse(bytes, &mut budget.repository, &CancelToken::new())
}

async fn discover(files: &dyn FileSystem, start: &Path) -> Result<Option<Layout>, DiscoveryError> {
    let mut budget = crate::discovery_budget::DiscoveryBudget::new(crate::discovery_budget::DiscoveryLimits::default());
    let mut coverage = crate::DiscoveryCoverage::default();
    let cancel = CancelToken::new();
    super::super::layout::discover(&mut ReadContext::new(files, &mut budget, &mut coverage, &cancel), start).await
}

async fn load(files: &dyn FileSystem, user: &GitUserConfig, layout: Option<&Layout>) -> Loaded {
    let mut budget = crate::discovery_budget::DiscoveryBudget::new(crate::discovery_budget::DiscoveryLimits::default());
    let mut coverage = crate::DiscoveryCoverage::default();
    let cancel = CancelToken::new();
    super::load(
        &mut ReadContext::new(files, &mut budget, &mut coverage, &cancel),
        user,
        layout,
    )
    .await
    .unwrap()
}

fn entry(section: &str, subsection: Option<&str>, name: &str, value: Option<&str>) -> Entry {
    Entry {
        section: section.to_owned(),
        subsection: subsection.map(str::to_owned),
        name: name.to_owned(),
        value: value.map(str::to_owned),
    }
}

#[test]
fn the_parser_follows_gits_section_key_and_value_syntax() {
    let parsed = parse(
        b"\xef\xbb\xbf# comment\r\n[Core]\r\n\tExcludesFile = ~/ignore  ; trailing comment\r\n\
          \tbare\n[filter \"My \\\"LFS\\\"\"]\n clean = run \"a  b\" # c\n\
          [Section.Sub]\nkey=one\\\n two\nesc = \"tab\\there\\n\"\nspaced =   inner  value   \n",
    )
    .expect("valid config");
    assert_eq!(
        parsed,
        [
            entry("core", None, "excludesfile", Some("~/ignore")),
            entry("core", None, "bare", None),
            entry("filter", Some("My \"LFS\""), "clean", Some("run a  b")),
            entry("section", Some("sub"), "key", Some("one two")),
            entry("section", Some("sub"), "esc", Some("tab\there\n")),
            entry("section", Some("sub"), "spaced", Some("inner  value")),
        ]
    );
}

#[test]
fn the_parser_refuses_what_git_refuses() {
    for text in [
        "key = value\n",
        "[core]\nname # no equals\n",
        "[core]\nname = \"unterminated\n",
        "[core]\nname = bad\\q\n",
        "[core\n",
        "[]\n",
        "[core \"sub\" ]\n",
        "[core]\n9name = x\n",
    ] {
        assert_eq!(parse(text.as_bytes()), Err(InvalidConfig::Syntax), "{text:?}");
    }
}

#[test]
fn booleans_follow_git() {
    assert_eq!(parse_bool(None), Some(true));
    assert_eq!(parse_bool(Some("")), Some(false));
    assert_eq!(parse_bool(Some("Yes")), Some(true));
    assert_eq!(parse_bool(Some("off")), Some(false));
    assert_eq!(parse_bool(Some("2")), Some(true));
    assert_eq!(parse_bool(Some("0")), Some(false));
    assert_eq!(parse_bool(Some("maybe")), None);
}

fn home() -> HomeDirectory {
    HomeDirectory::new("/t/home").expect("absolute")
}

fn user() -> GitUserConfig {
    GitUserConfig {
        system: None,
        ..GitUserConfig::at_home(home())
    }
}

fn settings_for(files: &MemoryFileSystem, user: &GitUserConfig, start: &str) -> (IgnoreSettings, usize) {
    let layout = block_on(discover(files, Path::new(start))).expect("valid");
    let loaded = block_on(load(files, user, layout.as_ref()));
    (loaded.ignore_settings(user, layout.as_ref()), loaded.unavailable)
}

#[test]
fn includes_follow_relative_and_home_paths_skip_missing_files_and_stop_at_depth() {
    let files = with_git_dir(MemoryFileSystem::new(), "/t/repo/.git")
        .with_file(
            "/t/home/.gitconfig",
            "[include]\npath = conf/a\npath = ~/conf/missing\n[core]\nignorecase = false\n",
        )
        .with_file("/t/home/conf/a", "[include]\npath = b\n[core]\nignorecase = true\n")
        .with_file("/t/home/conf/b", "[core]\nexcludesfile = ~/from-b\n")
        .with_file("/t/repo/.git/config", "[include]\npath = loop\n")
        .with_file("/t/repo/.git/loop", "[include]\npath = loop\n");

    let (settings, unavailable) = settings_for(&files, &user(), "/t/repo");
    assert_eq!(settings.case_folding, CaseFolding(false));
    assert_eq!(
        settings.excludes_file,
        Some(ExcludesFile {
            path: PathBuf::from("/t/home/from-b"),
            link: FinalLink::Follow,
        })
    );
    assert_eq!(unavailable, 1);
}

#[test]
fn include_if_evaluates_gitdir_gitdir_i_and_onbranch_and_never_hasconfig() {
    let gitconfig = "[includeIf \"gitdir:/t/work/\"]\npath = work.inc\n\
                     [includeIf \"gitdir/i:/t/PLAY/\"]\npath = play.inc\n\
                     [includeIf \"onbranch:feat/\"]\npath = feat.inc\n\
                     [includeIf \"hasconfig:remote.*.url:https://example.com/**\"]\npath = hasconfig.inc\n";
    let files = with_git_dir(MemoryFileSystem::new(), "/t/work/one/.git")
        .with_file("/t/work/one/.git/HEAD", "ref: refs/heads/feat/x\n");
    let files = with_git_dir(files, "/t/play/two/.git")
        .with_file("/t/home/.gitconfig", gitconfig)
        .with_file("/t/home/work.inc", "[core]\nexcludesfile = /work-excludes\n")
        .with_file("/t/home/play.inc", "[core]\nexcludesfile = /play-excludes\n")
        .with_file("/t/home/feat.inc", "[core]\nignorecase = true\n")
        .with_file("/t/home/hasconfig.inc", "[core]\nexcludesfile = /never\n")
        .with_directory("/t/elsewhere");

    let (work, _) = settings_for(&files, &user(), "/t/work/one");
    assert_eq!(
        work.excludes_file.map(|file| file.path),
        Some(PathBuf::from("/work-excludes"))
    );
    assert_eq!(work.case_folding, CaseFolding(true));

    let (play, _) = settings_for(&files, &user(), "/t/play/two");
    assert_eq!(
        play.excludes_file.map(|file| file.path),
        Some(PathBuf::from("/play-excludes"))
    );
    assert_eq!(play.case_folding, CaseFolding(false));

    let (outside, _) = settings_for(&files, &user(), "/t/elsewhere");
    assert_eq!(
        outside.excludes_file.map(|file| file.path),
        Some(PathBuf::from("/t/home/.config/git/ignore"))
    );
}

#[test]
fn user_config_links_are_followed_and_repository_config_links_are_not() {
    let files = with_git_dir(MemoryFileSystem::new(), "/t/repo/.git")
        .with_file(
            "/t/dotfiles/gitconfig",
            "[include]\npath = ~/.gitconfig.local\n[core]\nexcludesfile = ~/.gitignore_global\n",
        )
        .with_file("/t/dotfiles/local", "[core]\nignorecase = true\n")
        .with_link("/t/home/.gitconfig", "/t/dotfiles/gitconfig")
        .with_link("/t/home/.gitconfig.local", "/t/dotfiles/local");

    let (settings, unavailable) = settings_for(&files, &user(), "/t/repo");
    assert_eq!(unavailable, 0);
    assert_eq!(settings.case_folding, CaseFolding(true));
    assert_eq!(
        settings.excludes_file,
        Some(ExcludesFile {
            path: PathBuf::from("/t/home/.gitignore_global"),
            link: FinalLink::Follow,
        })
    );

    let files = files
        .with_file(
            "/t/repo/.git/config",
            "[include]\npath = linked.inc\n[core]\nexcludesfile = relative/ignore\n",
        )
        .with_link("/t/repo/.git/linked.inc", "/t/dotfiles/local");
    let (settings, unavailable) = settings_for(&files, &user(), "/t/repo");
    assert_eq!(unavailable, 1);
    assert_eq!(
        settings.excludes_file,
        Some(ExcludesFile {
            path: PathBuf::from("/t/repo/relative/ignore"),
            link: FinalLink::Refuse,
        })
    );
}

#[test]
fn sources_that_are_not_bounded_regular_files_are_unavailable() {
    let files = with_git_dir(MemoryFileSystem::new(), "/t/repo/.git")
        .with_directory("/t/repo/.git/config")
        .with_file("/t/home/.gitconfig", "[core]\nbroken = \"x\n");
    let layout = block_on(discover(&files, Path::new("/t/repo"))).expect("valid");
    let loaded = block_on(load(&files, &user(), layout.as_ref()));
    assert_eq!(loaded.unavailable, 2);
    assert!(loaded.entries.is_empty());
}

#[test]
fn the_environment_names_every_user_level_git_reads() {
    let environment = MapEnvironment::new()
        .with("HOME", "/t/home")
        .with("XDG_CONFIG_HOME", "/t/xdg")
        .with("GIT_CONFIG_SYSTEM", "/t/system");
    let config = GitUserConfig::from_environment(&environment);
    assert_eq!(config.system, Some(PathBuf::from("/t/system")));
    assert_eq!(
        config.user_files(),
        [PathBuf::from("/t/xdg/git/config"), PathBuf::from("/t/home/.gitconfig")]
    );
    assert_eq!(config.default_excludes_file(), Some(PathBuf::from("/t/xdg/git/ignore")));

    let quiet = GitUserConfig::from_environment(
        &MapEnvironment::new()
            .with("HOME", "/t/home")
            .with("GIT_CONFIG_GLOBAL", "")
            .with("GIT_CONFIG_NOSYSTEM", "1"),
    );
    assert_eq!(quiet.system, None);
    assert!(quiet.user_files().is_empty());
    assert_eq!(GitUserConfig::none().default_excludes_file(), None);
}
