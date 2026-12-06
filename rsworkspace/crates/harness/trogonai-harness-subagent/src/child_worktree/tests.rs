use super::*;

fn worktree(dirty: &[&str]) -> ChildWorktree {
    let child = WorktreeChildId::new("child-1").expect("a child id");
    ChildWorktree {
        path: PathBuf::from("/home/ada/.trogonai-agent/worktrees/repo-0011/child-1"),
        branch: WorktreeBranch::for_child(&child),
        base_commit: CommitId::new("a".repeat(40)).expect("a commit"),
        parent_root: PathBuf::from("/projects/repo"),
        subdirectory: PathBuf::new(),
        parent_dirty: dirty.iter().map(|path| (*path).to_owned()).collect(),
        parent_dirty_truncated: false,
        removed: false,
    }
}

#[test]
fn a_rendered_record_reads_back_as_the_same_worktree() {
    let mut record = worktree(&["src/lib.rs"]);
    record.removed = true;
    assert_eq!(ChildWorktree::parse(&record.render()), Ok(record));
}

#[test]
fn a_record_of_a_parent_at_the_top_has_no_subdirectory_field_and_reads_back_with_none() {
    let rendered = worktree(&[]).render();
    assert!(rendered.get(SUBDIRECTORY_FIELD).is_none());
    let parsed = ChildWorktree::parse(&rendered).expect("a record the runtime writes");
    assert_eq!(parsed.subdirectory, PathBuf::new());
    assert_eq!(parsed.child_root(), parsed.path);
}

#[test]
fn a_child_of_a_parent_in_a_subdirectory_is_rooted_in_the_same_subdirectory() {
    let mut record = worktree(&[]);
    record.subdirectory = PathBuf::from("svc/api");
    let parsed = ChildWorktree::parse(&record.render()).expect("reads back");
    assert_eq!(parsed, record);
    assert_eq!(
        parsed.workspace_root().expect("utf-8").as_str(),
        "/home/ada/.trogonai-agent/worktrees/repo-0011/child-1/svc/api"
    );
    assert!(
        parsed
            .briefing()
            .contains("Your workspace root is /home/ada/.trogonai-agent/worktrees/repo-0011/child-1/svc/api")
    );
}

#[test]
fn a_subdirectory_briefing_maps_the_parent_s_root_to_the_child_s_and_pins_relative_paths_to_it() {
    let mut record = worktree(&[]);
    record.subdirectory = PathBuf::from("svc");
    let briefing = record.briefing();
    let child = "/home/ada/.trogonai-agent/worktrees/repo-0011/child-1/svc";
    assert!(briefing.contains(&format!(
        "A path under /projects/repo/svc in your task means the same path under {child},"
    )));
    assert!(
        briefing.contains("Relative paths, in your task and in your tool calls, are relative to your workspace root.")
    );
    assert!(briefing.contains("Your parent's checkout is /projects/repo; do not"));
}

#[test]
fn a_record_whose_subdirectory_climbs_or_is_empty_is_refused() {
    for bad in ["../outside", "/abs", ""] {
        let mut rendered = worktree(&[]).render();
        rendered[SUBDIRECTORY_FIELD] = bad.into();
        assert_eq!(
            ChildWorktree::parse(&rendered),
            Err(InvalidWorktreeRecordError),
            "{bad}"
        );
    }
}

#[test]
fn a_record_with_a_branch_the_runtime_would_not_name_is_refused() {
    let mut rendered = worktree(&[]).render();
    rendered[BRANCH_FIELD] = "main".into();
    assert_eq!(ChildWorktree::parse(&rendered), Err(InvalidWorktreeRecordError));
}

#[test]
fn a_record_with_a_field_too_many_is_refused() {
    let mut rendered = worktree(&[]).render();
    rendered["extra"] = true.into();
    assert_eq!(ChildWorktree::parse(&rendered), Err(InvalidWorktreeRecordError));
}

#[test]
fn the_briefing_names_the_worktree_the_branch_and_what_was_not_copied() {
    let briefing = worktree(&["notes.md", "src/main.rs"]).briefing();
    assert!(briefing.contains("/home/ada/.trogonai-agent/worktrees/repo-0011/child-1"));
    assert!(briefing.contains("trogonai/agent-child-1"));
    assert!(briefing.contains(&"a".repeat(40)));
    assert!(briefing.contains("notes.md; src/main.rs."));
    assert!(briefing.contains("Nothing is merged for you."));
}

#[test]
fn the_briefing_maps_paths_under_the_parent_s_checkout_into_the_worktree() {
    let child = worktree(&[]);
    let briefing = child.briefing();
    let parent = path_text(&child.parent_root);
    assert!(briefing.contains(&format!("Your parent's checkout is {parent}; do not")));
    assert!(briefing.contains(&format!(
        "A path under {parent} in your task means the same path under {}.",
        path_text(&child.path)
    )));
}

#[test]
fn the_briefing_warns_that_ignored_files_go_with_an_unchanged_worktree() {
    let briefing = worktree(&[]).briefing();
    assert!(briefing.contains(
            "Files git ignores are deleted with this worktree when nothing else changed; commit or un-ignore anything you need to keep."
        ));
}

#[test]
fn a_long_list_of_uncommitted_paths_is_cut_short_in_the_briefing() {
    let many: Vec<String> = (0..30).map(|n| format!("file-{n}")).collect();
    let many: Vec<&str> = many.iter().map(String::as_str).collect();
    let briefing = worktree(&many).briefing();
    assert!(briefing.contains("file-19;"));
    assert!(!briefing.contains("file-20"));
    assert!(briefing.contains("and more."));
}

#[test]
fn a_removed_worktree_is_reported_without_a_path() {
    let mut record = worktree(&[]);
    record.removed = true;
    let rendered = WorktreeReport::recorded(&record).render();
    assert_eq!(rendered["path"], Value::Null);
    assert_eq!(rendered["removed"], true);
    assert!(rendered.get("cleanup_error").is_none());
}

#[test]
fn a_report_goes_in_as_the_last_field_of_the_body() {
    let report = WorktreeReport::recorded(&worktree(&[]));
    let body = append_worktree("{\"ok\":true,\"result\":\"done\",\"error_code\":null}", &report);
    assert!(body.starts_with("{\"ok\":true,\"result\":\"done\",\"error_code\":null,\"worktree\":{"));
    let parsed: Value = serde_json::from_str(&body).expect("still one JSON object");
    assert_eq!(parsed["worktree"]["branch"], "trogonai/agent-child-1");
}
