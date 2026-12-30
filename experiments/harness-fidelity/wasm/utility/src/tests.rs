use super::*;

#[test]
fn batch_edits_are_derived_from_input_and_preserve_unmatched_bytes() {
    let script =
        "sed -i 's/port=3000/port=8080/;s/debug=true/debug=false/' app.conf && cat app.conf";
    let mut steps = Commands::compile(script.into()).unwrap().into_iter();
    let edit = steps.next().unwrap();
    assert_eq!(edit.file.as_deref(), Some("app.conf"));
    let before = "# café\nport=3000\nport=5000\ndebug=true\n";
    let result = Commands::execute(edit.action, before.into()).unwrap();
    assert_eq!(result.exit_code, 0);
    assert_eq!(result.stdout, "");
    let after = result.proposed_write.unwrap();
    assert_eq!(after, "# café\nport=8080\nport=5000\ndebug=false\n");
    let read = Commands::execute(steps.next().unwrap().action, after.clone()).unwrap();
    assert_eq!(read.stdout, after);
    assert!(read.proposed_write.is_none());
    assert!(steps.next().is_none());
}

#[test]
fn grep_checks_exact_lines_and_reports_absence() {
    let script = "grep -Fx 'port=8080' app.conf && grep -Fx debug=false app.conf";
    let mut steps = Commands::compile(script.into()).unwrap().into_iter();
    let input = "port=80800\ndebug=false\ndebug=false";
    let missing = Commands::execute(steps.next().unwrap().action, input.into()).unwrap();
    assert_eq!(missing.exit_code, 1);
    assert!(missing.stdout.is_empty());
    let present = Commands::execute(steps.next().unwrap().action, input.into()).unwrap();
    assert_eq!(present.exit_code, 0);
    assert_eq!(present.stdout, "debug=false\ndebug=false\n");
}

#[test]
fn unsupported_grammar_is_rejected_before_any_steps_are_returned() {
    for script in [
        "cat ../file",
        "cat /file",
        "cat .",
        "cat ..",
        "cat a/b",
        "cat -",
        "cat $HOME",
        "cat a\ncat b",
        "sed -i 's/a/b/' f && uname",
        "sed -i 's/.*/x/' f",
        "sed -i 's/a/b/g' f",
        "grep -Fx -i a",
        "cat a &&",
        "cat a > b",
        "cat a;;cat b",
        "echo a & echo b",
        "echo $(cat f)",
        "echo \"$HOME\"",
        "echo `cat f`",
        "echo 'unfinished",
        "echo dangling\\",
        "cat ''",
        "cat a |",
        "cat a | cat b",
        "cat a ||",
        "sed -i 's/a/b/' f | cat",
        "cat f | sed -i 's/a/b/' f",
        "echo -e hello",
        "head -n -1 f",
        "tail -n +1 f",
        "tail -n 262145 f",
        "wc -l",
        "grep -Fx abc",
        "cat a | grep x",
        "cat a && cat b && && cat c",
    ] {
        assert!(Commands::compile(script.into()).is_err(), "{script}");
    }
}

#[test]
fn bounds_apply_to_inputs_outputs_and_chain_length() {
    let input = "a\n".repeat(MAX_BYTES / 2);
    assert_eq!(
        Commands::execute(Operation::Cat, input.clone())
            .unwrap()
            .stdout,
        input
    );
    assert!(Commands::execute(Operation::Cat, format!("{input}x")).is_err());
    let edit = Commands::compile("sed -i 's/a/ab/' f".into())
        .unwrap()
        .pop()
        .unwrap();
    assert!(Commands::execute(edit.action, input).is_err());
    assert!(Commands::compile(vec!["cat f"; MAX_STEPS + 1].join(" && ")).is_err());
}

#[test]
fn quoted_literals_and_escapes_do_not_create_operators() {
    let steps = Commands::compile(
        r#"echo a" | b"' && c' d\;e '' '$HOME' | grep -F "&&" || false; true;"#.into(),
    )
    .unwrap();
    assert_eq!(steps.len(), 4);
    assert!(matches!(steps[0].connector, Connector::Always));
    assert!(matches!(&steps[0].action, Operation::Echo(value) if value == "a | b && c d;e  $HOME"));
    assert!(matches!(steps[1].connector, Connector::Pipe));
    assert!(matches!(&steps[1].action, Operation::FixedString(value) if value == "&&"));
    assert!(matches!(steps[2].connector, Connector::OnFailure));
    assert!(matches!(steps[3].connector, Connector::Always));
    assert!(steps.iter().all(|s| s.file.is_none()));
}

#[test]
fn filters_preserve_partial_lines_and_count_utf8_bytes() {
    let input = "é\n\nend";
    for (action, expected) in [
        (Operation::CountLines, "2\n"),
        (Operation::CountBytes, "7\n"),
        (Operation::Head(2), "é\n\n"),
        (Operation::Tail(2), "\nend"),
        (Operation::Head(999), input),
        (Operation::Tail(0), ""),
        (Operation::ExactLine(String::new()), "\n"),
        (Operation::FixedString("en".into()), "end\n"),
    ] {
        let result = Commands::execute(action, input.into()).unwrap();
        assert_eq!(result.exit_code, 0);
        assert_eq!(result.stdout, expected);
        assert!(result.proposed_write.is_none());
    }
    assert!(Commands::execute(Operation::FixedString("a".into()), "a".repeat(MAX_BYTES)).is_err());
}
