//! Claims about the programs reviewed in `find.rs` and `filters.rs`, and the
//! `head`/`tail` and `ls` forms agents write most.

use super::*;

fn direct(command: &str, target_os: TargetOs) -> Vec<Vec<String>> {
    match plan(command, "/workspace", false, target_os) {
        Admission::DirectReadOnly(direct) => direct.stages.into_iter().map(|s| s.argv).collect(),
        Admission::ApprovalRequired(reason) => {
            panic!("expected a direct plan for {command:?} on {target_os:?}, got {reason:?}")
        }
    }
}

fn refused(command: &str) -> ApprovalReason {
    match plan(command, "/workspace", false, TargetOs::Linux) {
        Admission::DirectReadOnly(direct) => {
            panic!("expected approval for {command:?}, planned {direct:?}")
        }
        Admission::ApprovalRequired(reason) => reason,
    }
}

mod constants;
use constants::BOTH;

#[test]
fn true_and_false_run_with_no_arguments_and_nothing_else() {
    for os in BOTH {
        assert_eq!(direct("true", os), [["/usr/bin/true"]]);
        assert_eq!(direct("false", os), [["/usr/bin/false"]]);
    }
    assert_eq!(refused("true --help"), ApprovalReason::UnsupportedArgument);
    assert_eq!(refused("false x"), ApprovalReason::UnsupportedArgument);
}

#[test]
fn find_with_read_only_tests_runs_directly_on_both_platforms() {
    for os in BOTH {
        assert_eq!(
            direct("find .skill -type f -maxdepth 3 -print", os),
            [["/usr/bin/find", ".skill", "-type", "f", "-maxdepth", "3", "-print"]]
                .map(|argv| argv.map(str::to_owned).to_vec())
        );
        let _ = direct("find . -name '*.rs' -not -path './target/*'", os);
        let _ = direct("find outputs -maxdepth 2 -ls", os);
        let _ = direct("find src tests -iname 'readme*' -o -type d -empty", os);
        let _ = direct("find . -size +1M -mtime -7 -newer Cargo.toml", os);
        let _ = direct("find . '(' -name a -o -name b ')' -prune", os);
        let _ = direct("find . -type f -print0", os);
    }
}

#[test]
fn find_with_no_starting_point_searches_the_working_directory_on_both_platforms() {
    // BSD find requires a starting point; GNU find assumes `.`. The plan says
    // `.` so both run the same search.
    for os in BOTH {
        assert_eq!(
            direct("find -name x", os),
            [["/usr/bin/find", ".", "-name", "x"]].map(|argv| argv.map(str::to_owned).to_vec())
        );
    }
}

#[test]
fn find_that_runs_deletes_or_writes_files_needs_approval() {
    for command in [
        "find . -delete",
        "find . -exec rm '{}' +",
        "find . -execdir cat '{}' ';'",
        "find . -ok rm '{}' ';'",
        "find . -okdir rm '{}' ';'",
        "find . -fprint out.txt",
        "find . -fprint0 out.txt",
        "find . -fprintf out.txt %p",
        "find . -fls out.txt",
        "find . -printf %p",
        "find . -name x -delete",
    ] {
        assert_eq!(refused(command), ApprovalReason::UnsupportedArgument, "{command}");
    }
}

#[test]
fn find_options_and_tests_outside_the_reviewed_set_need_approval() {
    for command in [
        "find -L .",
        "find -H .",
        "find -P .",
        "find -E . -regex x",
        "find -X .",
        "find -D tree .",
        "find -O3 .",
        "find . -follow",
        "find . -regex x",
        "find . -type",
        "find . -type q",
        "find . -maxdepth",
        "find . -maxdepth x",
        "find . -maxdepth 99999999",
        "find . -size big",
        "find . -mtime yesterday",
        "find . -newer",
        "find . -name",
        "find . -files0-from list",
    ] {
        assert_eq!(refused(command), ApprovalReason::UnsupportedArgument, "{command}");
    }
}

#[test]
fn find_reads_every_word_from_the_first_dash_on_as_its_expression() {
    // Both finds read a word beginning with `-`, `!` or `(` as the start of the
    // expression, even after `--`, so a starting point can never be spelled
    // that way, and a word after the expression begins is never a path.
    assert_eq!(
        direct("find a b -print", TargetOs::Linux),
        [["/usr/bin/find", "a", "b", "-print"]].map(|argv| argv.map(str::to_owned).to_vec())
    );
    assert_eq!(refused("find a -print b"), ApprovalReason::UnsupportedArgument);
    assert_eq!(refused("find -- a"), ApprovalReason::UnsupportedArgument);
}

#[test]
fn head_and_tail_accept_a_count_written_as_a_flag() {
    for os in BOTH {
        assert_eq!(direct("ls -la | head -40", os)[1], ["/usr/bin/head", "-n", "40"]);
        assert_eq!(direct("ls | tail -5", os)[1], ["/usr/bin/tail", "-n", "5"]);
        // The spelled-out form still plans the same way beside it.
        assert_eq!(direct("ls -la | head -n 40", os)[1], ["/usr/bin/head", "-n", "40"]);
        assert_eq!(direct("ls | tail -n 5", os)[1], ["/usr/bin/tail", "-n", "5"]);
    }
    assert_eq!(refused("ls | head -99999999"), ApprovalReason::UnsupportedArgument);
    assert_eq!(refused("ls | head -4x"), ApprovalReason::UnsupportedArgument);
    assert_eq!(refused("ls | tail -f"), ApprovalReason::UnsupportedArgument);
}

#[test]
fn ls_accepts_the_reviewed_display_and_order_flags() {
    // `-R` stays out: recursing is what `find` here is for.
    for os in BOTH {
        let stages = direct("ls -lhtrS src", os);
        assert_eq!(stages[0], ["/bin/ls", "-q", "-n", "-h", "-t", "-r", "-S", "--", "src"]);
    }
}

#[test]
fn sort_uniq_and_cut_run_as_filters_on_their_input() {
    for os in BOTH {
        let stages = direct("ls | cut -d ' ' -f4- | sort -rn -k2 -t, | uniq -c", os);
        assert_eq!(stages.len(), 4);
        assert_eq!(stages[1][0], "/usr/bin/cut");
        let _ = direct("ls -a | sort", os);
        let _ = direct("ls | sort -u", os);
        let _ = direct("ls | uniq -c", os);
        let _ = direct("ls | cut -c1-10", os);
        let _ = direct("ls | sort -k 2,2 -t :", os);
        assert_eq!(
            direct("ls | sort -rn -k2 -t,", os)[1],
            ["/usr/bin/sort", "-r", "-n", "-k", "2", "-t", ","]
        );
        assert_eq!(
            direct("ls | cut -d ' ' -f4-", os)[1],
            ["/usr/bin/cut", "-d", " ", "-f", "4-"]
        );
    }
}

#[test]
fn sort_uniq_and_cut_never_take_a_file_or_an_option_that_writes_or_runs() {
    for command in [
        "sort file",
        "ls | sort -o out",
        "ls | sort --output=out",
        "ls | sort -T /tmp",
        "ls | sort --compress-program=sh",
        "ls | sort -k",
        "ls | sort -t",
        "ls | sort -t ab",
        "ls | sort -k 'x;y'",
        "uniq in",
        "ls | uniq - out",
        "ls | uniq -f",
        "cut -f1 file",
        "ls | cut -f",
        "ls | cut -d",
        "ls | cut -d ab -f1",
        "ls | cut -f x",
        "ls | cut --output-delimiter=x -f1",
    ] {
        assert_eq!(refused(command), ApprovalReason::UnsupportedArgument, "{command}");
    }
}

#[test]
fn a_cut_that_selects_nothing_needs_approval() {
    // Without -b, -c or -f, cut has nothing to do and fails; that is not a
    // read-only plan worth making.
    assert_eq!(refused("ls | cut -d ,"), ApprovalReason::UnsupportedArgument);
}
