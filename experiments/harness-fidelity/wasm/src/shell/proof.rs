//! Exercise the same ProcessSpawn adapter and linked utility as the session tools.
use super::*;
use crate::{ROOT, workspace};
use anyhow::Context;

enum Expected {
    Output(i32, &'static str),
    Edited(&'static str),
    Refusal(&'static str),
}

pub fn probe(data: &str) -> Result<Value> {
    use Expected::{Edited, Output, Refusal};
    ensure!(
        hex::decode(data)? == b"{}",
        "shell proof accepts no parameters"
    );
    let mut records = Vec::new();
    for (case, script, expected) in [
        (
            "quoted",
            r#"echo 'a && b; c | d' | grep -Fx "a && b; c | d""#,
            Output(0, "a && b; c | d\n"),
        ),
        (
            "filters",
            "cat app.conf|grep -F '='|head -n 2|tail -n 1",
            Output(0, "debug=true\n"),
        ),
        (
            "counts",
            "wc -l app.conf; echo café | wc -c;",
            Output(0, "3 app.conf\n6\n"),
        ),
        (
            "skip-pipeline",
            "false && cat missing | wc -l || echo fallback",
            Output(0, "fallback\n"),
        ),
        (
            "last-status",
            "grep -F absent app.conf | wc -l && echo ok",
            Output(0, "0\nok\n"),
        ),
        (
            "failure",
            "true || echo skipped; cat app.conf | grep -Fx absent && echo skipped",
            Output(1, ""),
        ),
        (
            "skip-write",
            "true || sed -i 's/3000/8080/' app.conf && echo ok",
            Output(0, "ok\n"),
        ),
        (
            "edit",
            "sed -i 's/3000/8080/;s/true/false/' app.conf && cat app.conf | tail -n 2",
            Edited("port=8080\ndebug=false\n"),
        ),
        (
            "denied",
            "sed -i 's/3000/8080/' app.conf || echo recovered",
            Refusal("mutation denied"),
        ),
        (
            "preflight",
            "sed -i 's/3000/8080/' app.conf; uname",
            Refusal("unsupported command"),
        ),
        (
            "traversal",
            "cat ../outside | wc -l",
            Refusal("workspace file name"),
        ),
        (
            "symlink",
            "sed -i 's/before/after/' link",
            Refusal("symbolic links"),
        ),
        (
            "expansion",
            "echo $(cat app.conf)",
            Refusal("unsupported shell syntax"),
        ),
        (
            "output-limit",
            "echo start; cat large",
            Refusal("command output exceeds shell limit"),
        ),
    ] {
        let mut files = workspace::seed(workspace::BEFORE)
            .with_file("/outside", "before")
            .with_link("/work/link", "/outside");
        if case == "output-limit" {
            files = files.with_file("/work/large", "x".repeat(MAX_BYTES));
        }
        let shell = Shell::new(files.clone(), ROOT, case != "denied");
        let command = Command::new("bash").current_dir(ROOT).arg("-c").arg(script);
        let output = futures_executor::block_on(shell.run(command));
        let record = shell.captures().pop().context("missing shell capture")?;
        let edited = matches!(expected, Edited(_));
        ensure!(
            files.snapshot(workspace::APP).as_deref()
                == Some(if edited {
                    workspace::AFTER
                } else {
                    workspace::BEFORE
                })
                && files.snapshot("/outside").as_deref() == Some("before")
                && record["writes"]
                    == if edited {
                        json!(["app.conf"])
                    } else {
                        json!([])
                    },
            "unexpected write in {case}"
        );
        match expected {
            Refusal(reason) => ensure!(
                output.is_err() && record["error"].as_str().is_some_and(|s| s.contains(reason)),
                "wrong refusal in {case}: {}",
                record["error"]
            ),
            Output(_, stdout) | Edited(stdout) => {
                let code = match expected {
                    Output(code, _) => code,
                    _ => 0,
                };
                let output = output.with_context(|| format!("command failed in {case}"))?;
                ensure!(
                    matches!(output.status, ExitStatus::Code(status) if status == code)
                        && output.stdout == stdout.as_bytes()
                        && output.stderr.is_empty()
                        && record["stdout"] == stdout
                        && record["exit_code"] == code,
                    "wrong command result in {case}"
                );
            }
        }
        records.push(json!({"case": case, "capture": record}));
    }
    Ok(json!({"passed": true, "cases": records}))
}
