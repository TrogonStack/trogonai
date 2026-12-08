use super::*;
use std::time::Duration;

fn t(path: &str, gb: u64, age_days: u64) -> TargetDir {
    TargetDir {
        path: path.into(),
        bytes: gb << 30,
        last_build: SystemTime::UNIX_EPOCH + Duration::from_secs(1_000_000_000 - age_days * 86_400),
    }
}

#[test]
fn deletes_oldest_first_until_under_the_cap() {
    let targets = vec![
        t("/w/a/target", 40, 1),
        t("/w/b/target", 40, 9),
        t("/w/c/target", 40, 5),
    ];
    let p = plan(
        targets,
        &[],
        0,
        &Limits {
            max_total_bytes: Some(50 << 30),
            min_free_bytes: None,
        },
    );
    let del: Vec<_> = p.delete.iter().map(|t| t.path.to_str().unwrap()).collect();
    assert_eq!(del, ["/w/b/target", "/w/c/target"]);
    assert_eq!(p.kept.len(), 1);
}

#[test]
fn never_deletes_a_checkout_with_a_live_lease() {
    let dir = tempfile::tempdir().unwrap();
    for wt in ["old", "new"] {
        std::fs::create_dir_all(dir.path().join(wt).join(".git")).unwrap();
        std::fs::create_dir_all(dir.path().join(wt).join("target")).unwrap();
    }
    let busy = dir.path().join("old/crates/x");
    std::fs::create_dir_all(&busy).unwrap();
    let mut old = t("", 40, 30);
    old.path = dir.path().join("old/target");
    let mut new = t("", 40, 1);
    new.path = dir.path().join("new/target");
    let p = plan(
        vec![old.clone(), new.clone()],
        &[busy],
        0,
        &Limits {
            max_total_bytes: Some(0),
            min_free_bytes: None,
        },
    );
    assert_eq!(p.protected.len(), 1);
    assert!(p.protected[0].path.ends_with("old/target"));
    assert!(p.delete[0].path.ends_with("new/target"));
}

#[test]
fn free_space_goal_stops_once_met() {
    let targets = vec![t("/w/a/target", 10, 3), t("/w/b/target", 10, 2)];
    let p = plan(
        targets,
        &[],
        5 << 30,
        &Limits {
            max_total_bytes: None,
            min_free_bytes: Some(12 << 30),
        },
    );
    assert_eq!(p.delete.len(), 1);
}

#[test]
fn busy_checkout_after_planning_survives_apply() {
    let dir = tempfile::tempdir().unwrap();
    let target = dir.path().join("target");
    std::fs::create_dir(&target).unwrap();
    std::fs::write(target.join(".rustc_info.json"), "{}").unwrap();
    let plan = plan(
        vec![measure(target)],
        &[],
        0,
        &Limits {
            max_total_bytes: Some(0),
            min_free_bytes: Some(1),
        },
    );
    let target = &plan.delete[0].path;
    let locks = build_locks(&[dir.path().to_path_buf()]).unwrap();
    assert!(!delete_if_idle(target).unwrap(), "late build lost its target");
    assert!(target.exists());
    drop(locks);
    assert!(delete_if_idle(target).unwrap());
}

fn cargo_target(dir: &Path) -> PathBuf {
    let target = dir.join("target");
    std::fs::create_dir_all(&target).unwrap();
    std::fs::write(target.join(".rustc_info.json"), "{}").unwrap();
    target
}

#[test]
fn outside_cargo_and_git_a_build_does_not_lock_its_parents() {
    let dir = tempfile::tempdir().unwrap();
    let parent_target = cargo_target(dir.path());
    let cwd = dir.path().join("scratch/run");
    std::fs::create_dir_all(&cwd).unwrap();
    let locks = build_locks(std::slice::from_ref(&cwd)).unwrap();
    assert!(
        delete_if_idle(&parent_target).unwrap(),
        "a build locked a directory above it"
    );
    drop(locks);
}

#[test]
fn a_workspace_member_build_protects_the_workspace_target() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(dir.path().join("Cargo.toml"), "[workspace]").unwrap();
    let target = cargo_target(dir.path());
    let member = dir.path().join("crates/x");
    std::fs::create_dir_all(&member).unwrap();
    std::fs::write(member.join("Cargo.toml"), "[package]").unwrap();
    let locks = build_locks(std::slice::from_ref(&member)).unwrap();
    assert!(!delete_if_idle(&target).unwrap(), "deleted a workspace's live target");
    drop(locks);
    assert!(delete_if_idle(&target).unwrap());
}

#[test]
fn in_git_the_lock_covers_targets_anywhere_in_the_checkout() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::create_dir(dir.path().join(".git")).unwrap();
    let target = dir.path().join("rsworkspace/target");
    std::fs::create_dir_all(&target).unwrap();
    std::fs::write(target.join(".rustc_info.json"), "{}").unwrap();
    let cwd = dir.path().join("crates/x");
    std::fs::create_dir_all(&cwd).unwrap();
    let locks = build_locks(std::slice::from_ref(&cwd)).unwrap();
    assert!(!delete_if_idle(&target).unwrap());
    drop(locks);
    assert!(delete_if_idle(&target).unwrap());
}

#[test]
fn a_file_rebuilt_deep_in_a_target_makes_it_recent() {
    let dir = tempfile::tempdir().unwrap();
    let deps = dir.path().join("target/debug/deps");
    std::fs::create_dir_all(&deps).unwrap();
    let out = deps.join("libfoo.rlib");
    std::fs::write(&out, b"old").unwrap();
    let old = SystemTime::now() - Duration::from_secs(86_400);
    for p in [dir.path().join("target"), dir.path().join("target/debug"), deps.clone()] {
        std::fs::File::open(&p).unwrap().set_modified(old).unwrap();
    }
    // Rewriting an existing output leaves every directory mtime alone.
    std::fs::write(&out, b"new").unwrap();
    let t = measure(dir.path().join("target"));
    assert!(t.last_build > old + Duration::from_secs(3600));
    assert_eq!(t.bytes, 3);
}

#[test]
fn finds_only_cargo_marked_target_dirs() {
    let d = tempfile::tempdir().unwrap();
    let real = d.path().join("wt1/rsworkspace/target");
    std::fs::create_dir_all(real.join("debug")).unwrap();
    std::fs::write(real.join("CACHEDIR.TAG"), "Signature: 8a477f597d28d172789f06886806bc55").unwrap();
    std::fs::create_dir_all(d.path().join("wt2/target")).unwrap(); // not Cargo's
    std::fs::create_dir_all(d.path().join("wt3/node_modules/x/target")).unwrap();
    assert_eq!(find_targets(d.path(), 4), vec![real]);
}

#[test]
fn a_build_keeps_the_target_dir_it_writes_in_another_checkout() {
    let dir = tempfile::tempdir().unwrap();
    for wt in ["a", "b"] {
        std::fs::create_dir_all(dir.path().join(wt).join(".git")).unwrap();
    }
    let elsewhere = cargo_target(&dir.path().join("b"));
    let lease = crate::ledger::Request {
        cpu: 1,
        mem_mb: 0,
        key: None,
        cwd: dir.path().join("a"),
        target_dir: Some("../b/target".into()),
        label: "build".into(),
        fit: false,
    };

    let p = plan(
        vec![measure(elsewhere.clone())],
        &lease.work_dirs(),
        0,
        &Limits {
            max_total_bytes: Some(0),
            min_free_bytes: None,
        },
    );
    assert_eq!(p.protected.len(), 1, "planned to delete a live build's target dir");

    let locks = build_locks(&lease.work_dirs()).unwrap();
    assert!(
        !delete_if_idle(&elsewhere).unwrap(),
        "deleted a live build's target dir"
    );
    drop(locks);
    assert!(delete_if_idle(&elsewhere).unwrap());
}
