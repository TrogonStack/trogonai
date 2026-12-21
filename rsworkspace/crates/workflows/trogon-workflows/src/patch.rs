use std::io::Read;
use std::path::Path;
use std::process::{Command, Stdio};

use anyhow::{Context, Result, ensure};
use trogon_workflows::activation::Event;

pub fn read(checkout: &Path, event: &Event) -> Result<String> {
    let commit = |name: &str| {
        event.payload["pull_request"][name]["sha"]
            .as_str()
            .filter(|s| s.len() == 40 && s.bytes().all(|b| b.is_ascii_hexdigit()))
            .context("invalid pull request commit")
    };
    let range = format!("{}...{}", commit("base")?, commit("head")?);
    let mut git = Command::new("git")
        .current_dir(checkout)
        .env("GIT_NO_LAZY_FETCH", "1")
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .args([
            "--no-replace-objects",
            "diff",
            "--no-ext-diff",
            "--no-textconv",
            "--no-color",
            &range,
            "--",
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()?;
    let mut bytes = Vec::new();
    let result = git
        .stdout
        .take()
        .context("missing git pipe")?
        .take(1_048_577)
        .read_to_end(&mut bytes);
    let status = git.wait()?;
    result?;
    ensure!(bytes.len() <= 1_048_576, "diff exceeds 1 MiB");
    ensure!(
        status.success(),
        "git diff failed, check that both commits and their merge base are available"
    );
    Ok(String::from_utf8(bytes)?)
}
