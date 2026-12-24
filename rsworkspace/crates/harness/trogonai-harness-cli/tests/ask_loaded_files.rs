//! Drives the real `trogonai-agent` binary through `trogonai-agent ask --json` twice
//! against the scripted provider, changing one skill file in between, and reads
//! which loaded file the two result objects disagree about.
#![allow(clippy::expect_used, clippy::panic)]

use std::path::Path;
use std::process::{Command, Output};

use serde_json::{Value, json};

#[path = "support/agent_binary.rs"]
mod agent_binary;
#[path = "support/terminal_acceptance.rs"]
mod terminal_acceptance_tests;

use terminal_acceptance_tests::{Profile, Provider, Reply};

fn ask(profile: &Profile) -> Output {
    Command::new(agent_binary::path())
        .args(["ask", "--json", "--no-save", "--"])
        .arg("Load the deploy and review skills, then answer.")
        .env_clear()
        .env("HOME", profile.home())
        .env("PATH", "/usr/bin:/bin")
        .env("SHELL", "/bin/sh")
        .env("NO_PROXY", "127.0.0.1,localhost")
        .env("TROGONAI_AGENT_DISABLE_KEYCHAIN", "1")
        .env("TROGONAI_AGENT_AUTO_UPGRADE", "0")
        .current_dir(profile.workspace())
        .output()
        .expect("the actual trogonai binary runs")
}

fn result(output: &Output) -> Value {
    let stdout = String::from_utf8_lossy(&output.stdout);
    let last = stdout
        .lines()
        .last()
        .unwrap_or_else(|| panic!("no result line; stderr={}", String::from_utf8_lossy(&output.stderr)));
    serde_json::from_str(last).unwrap_or_else(|_| panic!("{stdout}"))
}

fn write_skill(workspace: &Path, name: &str, body: &str) {
    let skill = workspace.join(".agents/skills").join(name);
    std::fs::create_dir_all(&skill).expect("skill directory");
    std::fs::write(
        skill.join("SKILL.md"),
        format!("---\nname: {name}\ndescription: A fixture skill named {name}.\n---\n{body}\n"),
    )
    .expect("skill is writable");
}

/// One run's script: load both skills, then answer.
fn script() -> [Reply; 3] {
    [
        Reply::Tool {
            id: "load-deploy",
            name: "skill",
            arguments: json!({"name": "deploy"}),
        },
        Reply::Tool {
            id: "load-review",
            name: "skill",
            arguments: json!({"name": "review"}),
        },
        Reply::Text("done"),
    ]
}

fn loaded_files(output: &Output) -> Vec<Value> {
    let result = result(output);
    assert_eq!(
        result["exit_code"],
        0,
        "{result}; stderr={}",
        String::from_utf8_lossy(&output.stderr)
    );
    result["loaded_files"]
        .as_array()
        .unwrap_or_else(|| panic!("no loaded_files: {result}"))
        .clone()
}

#[test]
fn two_runs_that_differ_by_one_skill_file_disagree_about_exactly_that_file() {
    let provider = Provider::new(script().into_iter().chain(script()).collect());
    let profile = Profile::new("loaded-files", Some(provider.url()), false);
    profile.enable_project_context();
    let workspace = profile.workspace();
    std::fs::write(workspace.join("AGENTS.md"), "Prefer small changes.\n").expect("instructions are writable");
    write_skill(&workspace, "deploy", "Deploy with the blue-green script.");
    write_skill(&workspace, "review", "Flag amounts more than 10 cents apart.");

    let before = loaded_files(&ask(&profile));
    write_skill(&workspace, "review", "Flag amounts more than 11 cents apart.");
    let after = loaded_files(&ask(&profile));

    let kinds_and_paths = |files: &[Value]| -> Vec<(String, String)> {
        files
            .iter()
            .map(|file| {
                (
                    file["kind"].as_str().unwrap_or_default().to_owned(),
                    file["path"].as_str().unwrap_or_default().to_owned(),
                )
            })
            .collect()
    };
    assert_eq!(kinds_and_paths(&before), kinds_and_paths(&after));
    let kinds: Vec<_> = kinds_and_paths(&before).into_iter().map(|(kind, _)| kind).collect();
    assert_eq!(kinds, ["instruction", "skill", "skill"], "{before:?}");

    let changed: Vec<_> = before
        .iter()
        .zip(&after)
        .filter(|(left, right)| left != right)
        .map(|(_, right)| right)
        .collect();
    assert_eq!(changed.len(), 1, "before={before:?} after={after:?}");
    assert_eq!(changed[0]["kind"], "skill");
    assert_eq!(changed[0]["skill"], "review");
    let review = workspace.join(".agents/skills/review/SKILL.md");
    assert_eq!(changed[0]["path"], json!(review.to_string_lossy()));
    // The digest is the file's own, so an outside tool can check it.
    let on_disk = std::fs::read(&review).expect("the review skill is readable");
    assert_eq!(
        changed[0]["sha256"],
        json!(trogonai_harness_types::ContentHash::of(&on_disk).to_string())
    );
    assert!(
        before[0]["delivered_sha256"]
            .as_str()
            .is_some_and(|digest| digest.len() == 64),
        "{before:?}"
    );
    // An instruction also names its whole file's digest, which `sha256sum`
    // can check, beside the digest of the section the model was shown.
    let instructions = std::fs::read(workspace.join("AGENTS.md")).expect("the instructions are readable");
    assert_eq!(
        before[0]["sha256_at_end"],
        json!(trogonai_harness_types::ContentHash::of(&instructions).to_string())
    );
    assert_ne!(before[0]["sha256_at_end"], before[0]["delivered_sha256"]);
}

// Scoped instructions arrive only when a file tool reaches their directory,
// and a binary built without the file-tool components has no file tools: the
// read fails and nothing past the opening instructions is ever delivered.
#[cfg_attr(
    not(trogonai_embedded_tool_components),
    ignore = "needs the file-tool components; run mise run harness:components and rebuild"
)]
#[test]
fn instructions_a_tool_call_reaches_are_listed_after_the_opening_ones() {
    let provider = Provider::new(vec![
        Reply::Tool {
            id: "read-src",
            name: "read_file",
            arguments: json!({"path": "src/lib.rs"}),
        },
        Reply::Text("done"),
    ]);
    let profile = Profile::new("loaded-scoped", Some(provider.url()), false);
    profile.enable_project_context();
    let workspace = profile.workspace();
    std::fs::create_dir_all(workspace.join("src")).expect("src is writable");
    std::fs::write(workspace.join("src/lib.rs"), "pub fn unit() {}\n").expect("source");
    std::fs::write(workspace.join("AGENTS.md"), "Indent with tabs.\n").expect("root rules");
    std::fs::write(workspace.join("src/AGENTS.md"), "Indent with spaces.\n").expect("src rules");

    let output = ask(&profile);
    let outcome = result(&output);
    assert_eq!(
        outcome["tool_calls"][0]["status"],
        "success",
        "the read that reaches src/ must succeed: {outcome}; stderr={}",
        String::from_utf8_lossy(&output.stderr)
    );
    let files = loaded_files(&output);

    let instructions: Vec<&str> = files
        .iter()
        .filter(|file| file["kind"] == "instruction")
        .filter_map(|file| file["path"].as_str())
        .collect();
    assert_eq!(instructions.len(), 2, "{files:?}");
    assert!(instructions[0].ends_with("workspace/AGENTS.md"), "{files:?}");
    assert!(instructions[1].ends_with("src/AGENTS.md"), "{files:?}");
}
