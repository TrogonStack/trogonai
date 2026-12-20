//! How `grep_files` reads its pattern: as a regular expression, as rg does,
//! unless the call asks for literal text.

use serde_json::json;
use trogonai_harness_host::memory::MemoryFileSystem;

use super::support::Fixture;

fn files() -> MemoryFileSystem {
    MemoryFileSystem::new()
        .with_file("/w/a.py", "def split_before(x):\n    pass\n")
        .with_file("/w/b.py", "def split_after(x):\n    return call(x)\n")
        .with_file("/w/c.txt", "a regex such as split_.*\n")
}

fn grep(arguments: serde_json::Value) -> String {
    Fixture::new(files()).run("grep_files", arguments).content
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built file tool components")]
#[test]
fn an_unmarked_pattern_is_a_regular_expression() {
    let content = grep(json!({"pattern":"^def split_(before|after)","mode":"files_with_matches"}));
    assert_eq!(
        content,
        "[grep] 2 files with matches for ^def split_(before|after)\n - a.py\n - b.py\n"
    );
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built file tool components")]
#[test]
fn an_unmarked_pattern_that_does_not_compile_is_searched_as_the_text_it_spells() {
    let content = grep(json!({"pattern":"call(x","mode":"files_with_matches"}));
    assert_eq!(content, "[grep] 1 files with matches for call(x\n - b.py\n");
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built file tool components")]
#[test]
fn regex_false_searches_literal_text() {
    let content = grep(json!({"pattern":"split_.*","regex":false,"mode":"files_with_matches"}));
    assert_eq!(content, "[grep] 1 files with matches for split_.*\n - c.txt\n");
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built file tool components")]
#[test]
fn regex_true_refuses_a_pattern_that_does_not_compile() {
    let content = grep(json!({"pattern":"call(x","regex":true}));
    assert!(content.contains("this pattern is not supported"), "{content}");
}
