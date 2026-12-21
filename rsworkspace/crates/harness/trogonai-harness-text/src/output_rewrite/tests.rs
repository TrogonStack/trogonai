use super::*;

fn all(text: &str) -> RewrittenOutput {
    rewrite_command_output(text, &RewriteRule::ALL)
}

#[test]
fn output_no_rule_recognizes_is_returned_byte_for_byte() {
    for text in [
        "",
        "\n",
        "hello\r\nworld\r\n",
        "test a ... ok\ntest b ... ok\n",
        "   Compiling one v1.0.0\n",
        "no trailing newline",
    ] {
        let rewritten = all(text);
        assert_eq!(rewritten.text(), text);
        assert!(!rewritten.is_rewritten());
    }
}

#[test]
fn cargo_progress_lines_collapse_into_one_marker_where_they_began() {
    let text = "warning: manifest note\n   Compiling a v1.0.0\n   Compiling b v1.0.0\n    Checking c v0.1.0 (/w/c)\n    Finished `test` profile in 2.1s\n     Running unittests src/lib.rs (target/debug/deps/c-1)\n";
    let rewritten = all(text);
    assert_eq!(
        rewritten.text(),
        "warning: manifest note\n[cargo: 3 progress lines omitted]\n    Finished `test` profile in 2.1s\n     Running unittests src/lib.rs (target/debug/deps/c-1)\n"
    );
    assert_eq!(
        rewritten.applied(),
        &[AppliedRewrite {
            rule: RewriteRule::BuildProgress,
            lines_removed: 3
        }]
    );
}

#[test]
fn an_unindented_compiling_line_is_not_cargo_progress() {
    let text = "Compiling a\nCompiling b\nCompiling c\n";
    assert_eq!(all(text).text(), text);
}

#[test]
fn passing_libtest_lines_collapse_but_failures_and_the_summary_stay() {
    let text = "running 5 tests\ntest a::one ... ok\ntest a::two ... ok\ntest a::three ... ok\ntest a::four ... FAILED\ntest a::five ... ignored\n\nfailures:\n\n---- a::four stdout ----\nassertion failed\n\ntest result: FAILED. 3 passed; 1 failed; 1 ignored; 0 measured; 0 filtered out; finished in 0.01s\n";
    let rewritten = all(text);
    assert_eq!(
        rewritten.text(),
        "running 5 tests\n[3 passing tests omitted]\ntest a::four ... FAILED\ntest a::five ... ignored\n\nfailures:\n\n---- a::four stdout ----\nassertion failed\n\ntest result: FAILED. 3 passed; 1 failed; 1 ignored; 0 measured; 0 filtered out; finished in 0.01s\n"
    );
}

#[test]
fn passing_tests_on_either_side_of_a_failure_are_counted_separately() {
    let text =
        "test a ... ok\ntest b ... ok\ntest c ... ok\ntest d ... FAILED\ntest e ... ok\ntest f ... ok\ntest g ... ok";
    assert_eq!(
        all(text).text(),
        "[3 passing tests omitted]\ntest d ... FAILED\n[3 passing tests omitted]"
    );
}

#[test]
fn unittest_and_pytest_passing_lines_are_recognized() {
    let unittest = "test_empty (test_pagination.PageCountTest) ... ok\ntest_exact (test_pagination.PageCountTest) ... ok\ntest_rest (test_pagination.PageCountTest) ... ok\n\n----------------------------------------------------------------------\nRan 3 tests in 0.000s\n\nOK\n";
    assert_eq!(
        all(unittest).text(),
        "[3 passing tests omitted]\n\n----------------------------------------------------------------------\nRan 3 tests in 0.000s\n\nOK\n"
    );
    let pytest = "tests/test_x.py::test_a PASSED  [ 33%]\ntests/test_x.py::test_b PASSED  [ 66%]\ntests/test_x.py::test_c PASSED [100%]\n";
    assert_eq!(all(pytest).text(), "[3 passing tests omitted]\n");
}

#[test]
fn cargo_targets_that_ran_no_tests_are_counted_in_one_marker() {
    let text = "     Running unittests src/main.rs (target/debug/deps/x-1)\n\nrunning 0 tests\n\ntest result: ok. 0 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.00s\n\n     Running tests/real.rs (target/debug/deps/real-2)\n\nrunning 1 test\ntest works ... ok\n\ntest result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.00s\n\n   Doc-tests x\n\nrunning 0 tests\n\ntest result: ok. 0 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.00s\n\n";
    let rewritten = all(text);
    assert_eq!(
        rewritten.text(),
        "[2 test targets that ran 0 tests omitted]\n     Running tests/real.rs (target/debug/deps/real-2)\n\nrunning 1 test\ntest works ... ok\n\ntest result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.00s\n\n"
    );
}

const WARNING_RUN: &str = "warning: unused variable: `x`\n  --> src/lib.rs:27:26\n   |\n27 | fn a() { let x = 1; }\n   |              ^ help: prefix it with an underscore: `_x`\n\nwarning: unused variable: `x`\n  --> src/lib.rs:28:26\n   |\n28 | fn b() { let x = 1; }\n   |              ^\n\nwarning: unused variable: `x`\n  --> src/lib.rs:28:26\n   |\n28 | fn b() { let x = 1; }\n   |              ^\n\nerror[E0308]: mismatched types\n  --> src/lib.rs:35:42\n   |\n35 | let s: String = 5;\n   |                 ^ expected `String`, found integer\n\nwarning: `crate` (lib) generated 3 warnings\nerror: could not compile `crate` (lib) due to 1 previous error; 3 warnings emitted\n";

#[test]
fn a_repeated_warning_is_kept_once_with_the_places_it_repeated() {
    let rewritten = all(WARNING_RUN);
    assert_eq!(
        rewritten.text(),
        "warning: unused variable: `x`\n  --> src/lib.rs:27:26\n   |\n27 | fn a() { let x = 1; }\n   |              ^ help: prefix it with an underscore: `_x`\n[2 more identical warnings at: src/lib.rs:28:26 (x2)]\n\nerror[E0308]: mismatched types\n  --> src/lib.rs:35:42\n   |\n35 | let s: String = 5;\n   |                 ^ expected `String`, found integer\n\nwarning: `crate` (lib) generated 3 warnings\nerror: could not compile `crate` (lib) due to 1 previous error; 3 warnings emitted\n"
    );
    assert_eq!(
        rewritten.applied(),
        &[AppliedRewrite {
            rule: RewriteRule::RepeatedWarnings,
            lines_removed: 12
        }]
    );
}

#[test]
fn a_collapsed_warning_takes_only_its_own_lines_with_it() {
    // Cargo prints the build summary and the program's own output after
    // the last warning, with no diagnostic header in between.
    let text = "warning: unused variable: `x`\n --> src/a.rs:1:1\n\nwarning: unused variable: `x`\n --> src/a.rs:2:1\n\n    Finished `dev` profile in 0.1s\n     Running `target/debug/app`\nprogram output line\n";
    assert_eq!(
        all(text).text(),
        "warning: unused variable: `x`\n --> src/a.rs:1:1\n[1 more identical warnings at: src/a.rs:2:1]\n\n    Finished `dev` profile in 0.1s\n     Running `target/debug/app`\nprogram output line\n"
    );
}

#[test]
fn the_dependencies_cargo_add_reports_are_not_progress() {
    let text = "    Updating crates.io index\n      Adding serde v1.0.210 to dependencies\n      Adding tokio v1.41.0 to dependencies\n      Adding anyhow v1.0.93 to dependencies\n";
    assert_eq!(all(text).text(), text);
}

#[test]
fn lines_ending_in_ok_that_are_not_tests_are_kept() {
    let text = "checking disk ... ok\nchecking network ... ok\nchecking memory ... ok\n";
    assert_eq!(all(text).text(), text);
}

#[test]
fn repeated_errors_are_never_collapsed() {
    let text = "error[E0425]: cannot find value `y`\n --> src/a.rs:1:1\n\nerror[E0425]: cannot find value `y`\n --> src/a.rs:2:1\n\nerror[E0425]: cannot find value `y`\n --> src/a.rs:3:1\n";
    assert_eq!(all(text).text(), text);
}

#[test]
fn warnings_with_different_messages_are_all_kept() {
    let text = "warning: unused variable: `x`\n --> a.rs:1:1\n\nwarning: unused variable: `y`\n --> a.rs:2:1\n";
    assert_eq!(all(text).text(), text);
}

#[test]
fn only_the_selected_rules_run() {
    let text = "   Compiling a v1\n   Compiling b v1\n   Compiling c v1\ntest a ... ok\ntest b ... ok\ntest c ... ok\n";
    let rewritten = rewrite_command_output(text, &[RewriteRule::PassingTests]);
    assert_eq!(
        rewritten.text(),
        "   Compiling a v1\n   Compiling b v1\n   Compiling c v1\n[3 passing tests omitted]\n"
    );
    assert_eq!(rewrite_command_output(text, &[]).text(), text);
}

#[test]
fn rewriting_is_idempotent_so_history_projects_to_the_same_bytes_every_request() {
    let text = format!(
        "   Compiling a v1\n   Compiling b v1\n   Compiling c v1\ntest a ... ok\ntest b ... ok\ntest c ... ok\n{WARNING_RUN}"
    );
    let once = all(&text).into_text();
    let twice = all(&once);
    assert_eq!(twice.text(), once);
    assert!(!twice.is_rewritten());
}
