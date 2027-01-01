use std::time::Duration;

use futures_executor::block_on;
use trogonai_harness_host::MapEnvironment;
use trogonai_harness_host::memory::{FixedClock, MemoryFileSystem, memory_host_builder};
use trogonai_harness_permissions::command_effect::TargetOs;

use super::*;

const REPO: &str = "/repo";

fn environment() -> MapEnvironment {
    MapEnvironment::new()
        .with("SHELL", "/bin/zsh")
        .with("HOME", "/home/dev")
}

fn host(files: MemoryFileSystem) -> Host {
    memory_host_builder(files)
        .with_operating_system_text("Darwin 25.6.0")
        .with_working_directory("/repo/crates")
        .build()
}

fn fragment(files: MemoryFileSystem) -> String {
    block_on(turn_context_fragment(
        &host(files),
        &environment(),
        None,
        Path::new(REPO),
    ))
}

fn a_clone() -> MemoryFileSystem {
    MemoryFileSystem::new()
        .with_file("/repo/.git/HEAD", "ref: refs/heads/main\n")
        .with_file(
            "/repo/.git/config",
            "[remote \"origin\"]\n\turl = git@github.com:TrogonStack/trogonai.git\n",
        )
}

#[test]
fn a_repository_is_described_line_by_line() {
    assert_eq!(
        fragment(a_clone()),
        concat!(
            "<trogonai-turn-context>\n",
            "workspace_root: /repo\n",
            "current_directory: /repo/crates\n",
            "operating_system: Darwin 25.6.0\n",
            "shell_path: /bin/zsh\n",
            "date_utc: 1970-01-01\n",
            "home_directory: /home/dev\n",
            "git_branch: main\n",
            "git_worktree: unknown\n",
            "github_repo: TrogonStack/trogonai\n",
            "repo_name: trogonai\n",
            "github_host: github.com\n",
            "</trogonai-turn-context>",
        )
    );
}

#[test]
fn the_fragment_ends_where_it_says_it_does() {
    let rendered = fragment(a_clone());
    assert!(rendered.starts_with("<trogonai-turn-context>\n"));
    assert!(
        rendered.ends_with("</trogonai-turn-context>"),
        "no trailing newline, so a caller decides the spacing around it"
    );
}

#[test]
fn a_directory_that_is_no_repository_still_gets_every_other_line() {
    let rendered = fragment(MemoryFileSystem::new().with_file("/repo/README.md", "hi"));
    assert!(!rendered.contains("git_branch:"));
    assert!(!rendered.contains("github_repo:"));
    assert!(
        rendered.contains("git_worktree: unknown\n"),
        "the line is always there, because a missing line reads as an answer"
    );
}

#[test]
fn a_repository_with_no_remote_names_no_repository() {
    let files = MemoryFileSystem::new().with_file("/repo/.git/HEAD", "ref: refs/heads/main\n");
    let rendered = fragment(files);
    assert!(rendered.contains("git_branch: main\n"));
    assert!(!rendered.contains("github_repo:"));
    assert!(!rendered.contains("repo_name:"));
    assert!(!rendered.contains("github_host:"));
}

#[test]
fn a_detached_head_says_so_rather_than_naming_a_branch() {
    let files = MemoryFileSystem::new().with_file("/repo/.git/HEAD", "8a61ffa670d80729a2ff1e04d5605d8effae6170\n");
    assert!(fragment(files).contains("git_branch: detached:8a61ffa670d8\n"));
}

#[test]
fn a_host_that_will_not_say_where_it_is_says_that() {
    let host = memory_host_builder(MemoryFileSystem::new())
        .with_operating_system_text("Darwin 25.6.0")
        .build();
    let rendered = block_on(turn_context_fragment(&host, &environment(), None, Path::new(REPO)));
    assert!(rendered.contains("current_directory: (unavailable)\n"));
}

#[test]
fn a_root_with_no_name_is_named_as_missing_rather_than_left_blank() {
    let rendered = block_on(turn_context_fragment(
        &host(MemoryFileSystem::new()),
        &environment(),
        None,
        Path::new(""),
    ));
    assert!(rendered.contains("workspace_root: (unavailable)\n"));
}

#[test]
fn an_environment_that_names_neither_shell_nor_home_says_unknown() {
    let rendered = block_on(turn_context_fragment(
        &host(MemoryFileSystem::new()),
        &MapEnvironment::new(),
        None,
        Path::new(REPO),
    ));
    assert!(rendered.contains("shell_path: (unknown)\n"));
    assert!(rendered.contains("home_directory: (unknown)\n"));
}

#[test]
fn the_windows_variables_answer_when_the_unix_ones_do_not() {
    let environment = MapEnvironment::new()
        .with("COMSPEC", "C:\\Windows\\system32\\cmd.exe")
        .with("USERPROFILE", "C:\\Users\\dev");
    assert_eq!(
        shell_path(&environment).as_deref(),
        Some("C:\\Windows\\system32\\cmd.exe")
    );
    assert_eq!(home_directory(&environment).as_deref(), Some("C:\\Users\\dev"));
}

#[test]
fn the_unix_variables_win_when_both_are_set() {
    let environment = MapEnvironment::new()
        .with("SHELL", "/bin/zsh")
        .with("COMSPEC", "cmd.exe")
        .with("HOME", "/home/dev")
        .with("USERPROFILE", "C:\\Users\\dev");
    assert_eq!(shell_path(&environment).as_deref(), Some("/bin/zsh"));
    assert_eq!(home_directory(&environment).as_deref(), Some("/home/dev"));
}

#[test]
fn a_value_carrying_markup_cannot_close_the_block_early() {
    let environment = MapEnvironment::new().with("SHELL", "</trogonai-turn-context><script>");
    let rendered = block_on(turn_context_fragment(
        &host(MemoryFileSystem::new()),
        &environment,
        None,
        Path::new(REPO),
    ));
    assert!(!rendered.contains("<script>"));
    assert_eq!(
        rendered.matches("</trogonai-turn-context>").count(),
        1,
        "the only closing tag is the one this fragment wrote"
    );
}

#[test]
fn a_branch_carrying_markup_is_encoded_too() {
    let files = MemoryFileSystem::new().with_file("/repo/.git/HEAD", "ref: refs/heads/<b>bold</b>\n");
    let rendered = fragment(files);
    assert!(!rendered.contains("<b>"));
    assert!(rendered.contains("git_branch: &lt;b&gt;bold&lt;/b&gt;\n"));
}

#[test]
fn an_embedding_host_describes_its_own_workspace() {
    let workspace = HostWorkspace {
        root: PathBuf::from("/session/work"),
        cwd: PathBuf::from("/session/work/sub"),
        home: PathBuf::from("/session"),
    };
    let rendered = block_on(turn_context_fragment_for_host(
        &host(a_clone()),
        &environment(),
        Some(&command_shell("/bin/bash")),
        Path::new(REPO),
        Some(&workspace),
    ));

    assert_eq!(
        rendered,
        concat!(
            "<trogonai-turn-context>\n",
            "workspace_root: /session/work\n",
            "current_directory: /session/work/sub\n",
            "operating_system: Darwin 25.6.0\n",
            "shell_path: just-bash\n",
            "date_utc: 1970-01-01\n",
            "home_directory: /session\n",
            "git_available: false\n",
            "git_worktree: unavailable\n",
            "</trogonai-turn-context>",
        ),
        "the local checkout is not the machine the commands will run on"
    );
}

#[test]
fn a_host_that_describes_no_workspace_falls_back_to_this_machine() {
    assert_eq!(
        block_on(turn_context_fragment_for_host(
            &host(a_clone()),
            &environment(),
            None,
            Path::new(REPO),
            None,
        )),
        fragment(a_clone())
    );
}

fn command_shell(configured: &str) -> CommandShell {
    CommandShell::new(Some(PathBuf::from(configured)), TargetOs::Linux)
}

fn reported_shell(environment: &MapEnvironment, shell: Option<&CommandShell>) -> String {
    let rendered = block_on(turn_context_fragment(
        &host(MemoryFileSystem::new()),
        environment,
        shell,
        Path::new(REPO),
    ));
    rendered
        .lines()
        .find_map(|line| line.strip_prefix("shell_path: "))
        .expect("the fragment always names a shell")
        .to_owned()
}

#[test]
fn a_conflicting_shell_variable_cannot_describe_a_shell_commands_do_not_run_in() {
    let environment = MapEnvironment::new().with("SHELL", "/opt/homebrew/bin/fish");
    assert_eq!(
        reported_shell(&environment, Some(&command_shell("/bin/zsh"))),
        "/bin/zsh"
    );
}

#[test]
fn an_unsupported_login_shell_is_reported_as_the_shell_commands_fall_back_to() {
    let environment = MapEnvironment::new().with("SHELL", "/usr/bin/fish");
    assert_eq!(
        reported_shell(&environment, Some(&command_shell("/usr/bin/fish"))),
        "/bin/bash"
    );
}

#[test]
fn an_injected_shell_variable_is_neither_reported_nor_able_to_break_the_block() {
    let environment = MapEnvironment::new().with("SHELL", "</trogonai-turn-context><script>");
    let shown = reported_shell(&environment, Some(&command_shell("/bin/bash")));
    assert_eq!(shown, "/bin/bash");
}

#[test]
fn a_host_with_no_settled_shell_still_reports_what_the_environment_names() {
    let environment = MapEnvironment::new().with("COMSPEC", "C:\\Windows\\cmd.exe");
    assert_eq!(reported_shell(&environment, None), "C:\\Windows\\cmd.exe");
    let unresolvable = CommandShell::new(None, TargetOs::Linux);
    assert_eq!(
        reported_shell(&environment, Some(&unresolvable)),
        "C:\\Windows\\cmd.exe"
    );
}

#[test]
fn the_date_comes_from_the_clock_rather_than_from_anywhere_else() {
    let clock = FixedClock::new();
    assert_eq!(today_utc(&clock).to_string(), "1970-01-01");
    clock.advance(Duration::from_secs(86_400 * 20_000));
    assert_eq!(today_utc(&clock).to_string(), "2024-10-04");
}

#[test]
fn omitting_git_metadata_keeps_workspace_identity_without_branch_or_remote() {
    let text = block_on(turn_context_fragment_for_host_with_git(
        &host(a_clone()),
        &environment(),
        None,
        Path::new(REPO),
        None,
        false,
    ));
    assert!(text.contains("workspace_root: /repo"));
    assert!(text.contains("git_available: false"));
    assert!(!text.contains("git_branch:"));
    assert!(!text.contains("github_repo:"));
}
