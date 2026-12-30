use super::*;
use serde_json::json;
#[cfg(unix)]
use std::{fs, os::unix::fs::PermissionsExt};

#[test]
fn profiles_without_tools_keep_their_revision() -> Result<()> {
    let profile = r#"{"reviewer":{"system":"Reviewer","model":"example/default","allowed_models":[]}}"#;
    let host: Host = serde_json::from_str(profile)?;
    assert_eq!(serde_json::to_string(&host)?, profile);
    Ok(())
}

#[test]
fn only_known_file_tools_and_bounded_relative_seed_paths_are_admitted() -> Result<()> {
    for tools in [
        json!(["read_file", "read_file"]),
        json!(["*"]),
        json!(["shell"]),
        json!(["web_fetch"]),
        json!(["read_file,shell"]),
        json!(["run_script"]),
    ] {
        assert!(
            serde_json::from_value::<Host>(json!({
                "editor":{"system":"Edit", "model":"m", "tools":tools}
            }))
            .is_err()
        );
    }
    let admits = |tools, path: &str, body: &str| -> Result<bool> {
        let host: Host = serde_json::from_value(json!({
            "editor":{"system":"Edit", "model":"m", "tools":tools, "workspace_files":{(path):body}}
        }))?;
        Ok(host.select("editor", None).is_ok())
    };
    for path in [
        "",
        "/absolute",
        "a/../b",
        "a//b",
        "./a",
        "a/",
        "a\\b",
        ".git/config",
        "x/.env",
    ] {
        assert!(!admits(json!(["read_file"]), path, "")?, "{path}");
    }
    assert!(!admits(json!([]), "a", "")?);
    assert!(!admits(
        json!(["read_file"]),
        "a",
        &"x".repeat(crate::constants::MAX_BYTES)
    )?);
    assert!(admits(json!(["read_file"]), "docs/index.md", "hello")?);
    Ok(())
}

#[cfg(unix)]
#[test]
fn managed_sessions_get_fresh_seeded_files_outside_the_tenant_home() -> Result<()> {
    let home = tempfile::tempdir()?;
    let binary = home.path().join("agent");
    fs::write(
        &binary,
        r#"#!/bin/sh
set -eu
test "$1" = --no-additional-dirs
test "$2" = ask
test "$PWD" != "$HOME"
test "$(/bin/cat docs/note.txt)" = seeded
test "$(/bin/cat)" = edit
test ! -e marker
echo changed >marker
case " $* " in
  *" --deny=* --tools=only:copy_file,read_file --allow=copy_file --allow=read_file --deny=*:/** "*) ;;
  *) exit 1 ;;
esac
printf '{"session_id":"local","final_output":"%s"}' "$PWD"
"#,
    )?;
    fs::set_permissions(&binary, fs::Permissions::from_mode(0o700))?;
    let host: Host = serde_json::from_value(json!({
        "editor":{"system":"Edit", "model":"m", "tools":["read_file", "copy_file"], "workspace_files":{"docs/note.txt":"seeded"}}
    }))?;
    let run = || -> Result<String> {
        let request = Request {
            key: "draft".into(),
            agent: "editor".into(),
            prompt: "edit".into(),
            model: None,
            effort: None,
        };
        let receipt = host
            .session(&request, tempfile::tempfile()?, home.path(), &binary)
            .map_err(|error| match error {
                DispatchError::NotStarted(error) | DispatchError::Uncertain(error) => error,
            })?;
        assert!(!Path::new(&receipt.final_output).exists());
        Ok(receipt.final_output)
    };
    assert_ne!(run()?, run()?);
    assert!(!home.path().join("marker").exists());
    Ok(())
}
