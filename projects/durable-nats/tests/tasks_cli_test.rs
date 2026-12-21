//! Tests for `parse_task_ref` behavior.
//!
//! `parse_task_ref` lives in the binary crate (`src/cmd/tasks.rs`), so this
//! test duplicates the function locally to keep coverage without exposing
//! CLI internals through the library.

fn parse_task_ref(s: &str) -> anyhow::Result<(String, i32)> {
    let (id, ver) = s
        .rsplit_once(':')
        .ok_or_else(|| anyhow::anyhow!("invalid task ref {s:?}: expected id:version"))?;
    let version: i32 = ver
        .parse()
        .map_err(|e| anyhow::anyhow!("invalid version in task ref {s:?}: {e}"))?;
    Ok((id.to_string(), version))
}

#[test]
fn parse_task_ref_ok() {
    let ok: &[(&str, &str, i32)] = &[("my-task:3", "my-task", 3), ("task:id:7", "task:id", 7)];
    for (input, want_id, want_ver) in ok {
        let (id, ver) = parse_task_ref(input).expect("parse_task_ref");
        assert_eq!(id, *want_id);
        assert_eq!(ver, *want_ver);
    }
}

#[test]
fn parse_task_ref_err() {
    let bad: &[&str] = &["notaskref", "task:", "task:notanumber"];
    for s in bad {
        assert!(
            parse_task_ref(s).is_err(),
            "parse_task_ref({s:?}) expected error"
        );
    }
}
