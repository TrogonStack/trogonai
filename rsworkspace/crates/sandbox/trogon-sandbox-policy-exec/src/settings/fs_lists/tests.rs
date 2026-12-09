use super::super::{HostPaths, SandboxSettings};

type TestResult = Result<(), Box<dyn std::error::Error>>;

fn writes(allow_write: &str, deny_write: &str) -> String {
    format!(
        r#"{{"network": {{"allowedDomains": [], "deniedDomains": []}},
            "filesystem": {{"denyRead": [], "allowWrite": {allow_write}, "denyWrite": {deny_write}}}}}"#
    )
}

fn accepted(json: &str) -> TestResult {
    SandboxSettings::from_json(json).map_err(|err| format!("{json} was refused: {err}"))?;
    Ok(())
}

fn refusal(json: &str) -> Result<String, Box<dyn std::error::Error>> {
    SandboxSettings::from_json(json)
        .err()
        .map(|err| err.to_string())
        .ok_or_else(|| format!("{json} was accepted").into())
}

#[test]
fn an_allow_write_inside_another_is_refused_naming_both() -> TestResult {
    let message = refusal(&writes(r#"["/work", "/work/build"]"#, "[]"))?;
    assert!(message.contains("filesystem.allowWrite.1"), "{message}");
    assert!(message.contains("\"/work/build\" decides nothing"), "{message}");
    assert!(message.contains("filesystem.allowWrite.0 (\"/work\")"), "{message}");
    Ok(())
}

#[test]
fn a_deny_write_inside_another_is_refused_whichever_comes_first() -> TestResult {
    let message = refusal(&writes(r#"["/work"]"#, r#"["/work/.git/hooks", "/work/.git"]"#))?;
    assert!(message.contains("filesystem.denyWrite.0"), "{message}");
    assert!(message.contains("filesystem.denyWrite.1 (\"/work/.git\")"), "{message}");
    Ok(())
}

#[test]
fn the_later_of_two_settings_naming_one_path_is_refused() -> TestResult {
    let message = refusal(&writes(r#"["/work", "/work/"]"#, "[]"))?;
    assert!(message.contains("filesystem.allowWrite.1"), "{message}");
    assert!(message.contains("filesystem.allowWrite.0"), "{message}");
    Ok(())
}

#[test]
fn a_name_a_pattern_covers_is_refused() -> TestResult {
    let message = refusal(&writes(r#"["/work/**/cache", "/work/a/cache/tmp"]"#, "[]"))?;
    assert!(message.contains("filesystem.allowWrite.1"), "{message}");
    Ok(())
}

#[test]
fn siblings_and_entries_of_different_lists_are_kept() -> TestResult {
    accepted(&writes(r#"["/work/a", "/work/b"]"#, r#"["/work/a/secret"]"#))
}

#[test]
fn a_pattern_is_never_refused_as_covered() -> TestResult {
    accepted(&writes(r#"["/work", "/work/**/cache"]"#, "[]"))
}

#[test]
fn a_disabled_filesystem_policy_refuses_nothing_as_covered() -> TestResult {
    accepted(
        r#"{"network": {"allowedDomains": [], "deniedDomains": []},
        "filesystem": {"disabled": true, "denyRead": [], "allowWrite": ["/work", "/work/build"], "denyWrite": []}}"#,
    )
}

#[test]
fn read_lists_keep_entries_inside_others() -> TestResult {
    accepted(
        r#"{"network": {"allowedDomains": [], "deniedDomains": []},
        "filesystem": {"denyRead": ["/home", "/home/me/.ssh"], "allowRead": ["/home"], "allowWrite": [], "denyWrite": []}}"#,
    )
}

#[test]
fn a_home_entry_and_one_inside_it_are_compared_as_spelled() -> TestResult {
    let host = HostPaths::new("/work/project").with_home("/home/me");
    let message = SandboxSettings::from_json_for_host(&writes(r#"["~", "~/.cache"]"#, "[]"), &host)
        .err()
        .map(|err| err.to_string())
        .ok_or("~/.cache lies inside ~, so the settings should have been refused")?;
    assert!(message.contains("filesystem.allowWrite.0 (\"~\")"), "{message}");
    Ok(())
}
