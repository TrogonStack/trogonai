use super::{Detection, PROFILES, infer, is_valid_json, resolve};

#[test]
fn typescript_assertions_infer_the_canonical_typescript_label() {
    let source = b"const hook = await resumeHook(token, { cleanup: true } as CleanupSignal);";

    assert_eq!(infer(source).expect("TypeScript profile").label, "ts");
    assert!(infer(b"const value = 1;").is_none());
    assert!(infer(b"const value = {} as cleanupSignal;").is_none());
}

#[test]
fn supported_code_fence_labels_resolve_case_insensitively() {
    let cases = [
        (b"Zig".as_slice(), "zig"),
        (b"js".as_slice(), "ts"),
        (b"JSX".as_slice(), "ts"),
        (b"javascript".as_slice(), "ts"),
        (b"TS".as_slice(), "ts"),
        (b"tsx".as_slice(), "ts"),
        (b"TypeScript".as_slice(), "ts"),
        (b"JSON".as_slice(), "json"),
        (b"sh".as_slice(), "sh"),
        (b"BASH".as_slice(), "sh"),
        (b"zsh".as_slice(), "sh"),
        (b"Shell".as_slice(), "sh"),
    ];
    for (label, profile) in cases {
        assert_eq!(resolve(label).expect("profile").label, profile);
    }
    assert!(resolve(b"").is_none());
    assert_eq!(resolve(b"text").expect("text profile").label, "text");
}

#[test]
fn expanded_code_fence_labels_resolve_through_the_language_registry() {
    let cases = [
        (b"python".as_slice(), "python"),
        (b"py".as_slice(), "python"),
        (b"yaml".as_slice(), "yaml"),
        (b"yml".as_slice(), "yaml"),
        (b"toml".as_slice(), "toml"),
        (b"sql".as_slice(), "sql"),
        (b"dockerfile".as_slice(), "dockerfile"),
        (b"rust".as_slice(), "rust"),
        (b"rs".as_slice(), "rust"),
        (b"go".as_slice(), "go"),
        (b"c".as_slice(), "c"),
        (b"cpp".as_slice(), "cpp"),
        (b"c++".as_slice(), "cpp"),
        (b"csharp".as_slice(), "csharp"),
        (b"cs".as_slice(), "csharp"),
        (b"java".as_slice(), "java"),
        (b"kotlin".as_slice(), "kotlin"),
        (b"php".as_slice(), "php"),
        (b"ruby".as_slice(), "ruby"),
        (b"swift".as_slice(), "swift"),
        (b"powershell".as_slice(), "powershell"),
        (b"ps1".as_slice(), "powershell"),
        (b"lua".as_slice(), "lua"),
        (b"html".as_slice(), "html"),
        (b"xml".as_slice(), "xml"),
        (b"css".as_slice(), "css"),
        (b"hcl".as_slice(), "hcl"),
        (b"terraform".as_slice(), "hcl"),
        (b"tf".as_slice(), "hcl"),
    ];
    for (label, profile) in cases {
        assert_eq!(resolve(label).expect("profile").label, profile);
    }
}

#[test]
fn high_confidence_source_shapes_infer_registered_profiles() {
    let cases = [
        (b"{\"ready\": true}".as_slice(), "json"),
        (b"#!/usr/bin/env bash\necho ready".as_slice(), "sh"),
        (b"def render(value):\n    return value".as_slice(), "python"),
        (b"SELECT id FROM users".as_slice(), "sql"),
        (b"FROM alpine:3.20\nRUN echo ready".as_slice(), "dockerfile"),
        (b"package main\nfunc main() {}".as_slice(), "go"),
        (b"fn main() { println!(\"ready\"); }".as_slice(), "rust"),
    ];

    for (source, profile) in cases {
        assert_eq!(infer(source).expect("profile").label, profile);
    }
    assert!(infer(b"const value = 1;").is_none());
    assert!(infer(b"title: ready").is_none());
}

#[test]
fn aliases_do_not_collide_across_profiles() {
    for (profile_index, profile) in PROFILES.iter().enumerate() {
        for alias in profile.aliases {
            for other in &PROFILES[profile_index + 1..] {
                for other_alias in other.aliases {
                    assert!(!alias.eq_ignore_ascii_case(other_alias));
                }
            }
        }
    }
}

#[test]
fn json_inference_rejects_duplicate_keys() {
    assert!(infer(br#"{"ready":true,"ready":false}"#).is_none());
}

#[test]
fn json_inference_accepts_deep_and_huge_valid_values() {
    let deep = format!("{}0{}", "[".repeat(200), "]".repeat(200));
    assert_eq!(infer(deep.as_bytes()).expect("deep JSON").label, "json");

    let huge = b"[999999999999999999999999999999999999999999999999999999999999999999]";
    assert_eq!(infer(huge).expect("huge JSON").label, "json");
}

#[test]
fn json_inference_rejects_missing_values_and_trailing_commas() {
    for source in [
        br#"[1,]"#.as_slice(),
        br#"{"ready":true,}"#.as_slice(),
        br#"{"ready":}"#.as_slice(),
        br#"{"ready" 1}"#.as_slice(),
        br#"[true false]"#.as_slice(),
    ] {
        assert!(infer(source).is_none(), "accepted invalid JSON: {source:?}");
    }
}

#[test]
fn byte_matching_keeps_malformed_utf8_outside_ascii_aliases() {
    assert!(resolve(b"JS\xff").is_none());
    assert!(infer(b"{\xff}").is_none());
    assert_eq!(Detection::Json, resolve(b"json").expect("json").detection);
}

#[test]
fn json_nesting_uses_heap_frames_for_arrays_and_objects() {
    let arrays = format!("{}0{}", "[".repeat(20_000), "]".repeat(20_000));
    let objects = format!("{}0{}", "{\"x\":".repeat(5_000), "}".repeat(5_000));
    assert!(is_valid_json(arrays.as_bytes()));
    assert!(is_valid_json(objects.as_bytes()));
    assert!(!is_valid_json(&arrays.as_bytes()[..arrays.len() - 1]));
}

#[test]
fn json_keys_are_compared_after_unescaping_and_within_their_own_object() {
    assert!(!is_valid_json(br#"{"a":1,"\u0061":2}"#));
    assert!(!is_valid_json(br#"[{"a":1,"a":2}]"#));
    assert!(is_valid_json(br#"{"a":{"x":1},"b":{"x":2}}"#));
}

#[test]
fn json_lexical_validation_preserves_number_string_and_whitespace_rules() {
    for source in [
        r#"{"number":-12.5e+7,"flags":[true,false,null],"text":"a\"b"}"#,
        " \t\r\n[]\n",
        "[1e999999]",
        r#"["\uD83D\uDE00"]"#,
    ] {
        assert!(is_valid_json(source.as_bytes()), "{source}");
    }
    for source in [
        "",
        "true",
        "12",
        "[,1]",
        "{,}",
        "{} []",
        "[truefalse]",
        "[+1]",
        "[01]",
        "[1.]",
        "[1e]",
        "[NaN]",
        "[Infinity]",
        "[--1]",
        "[.1]",
        "\u{b}[]",
        r#"["\uD800"]"#,
        r#"["\x20"]"#,
        "[\"\n\"]",
    ] {
        assert!(!is_valid_json(source.as_bytes()), "{source:?}");
    }
    assert!(!is_valid_json(b"[\"\xff\"]"));
}

#[test]
fn resolve_covers_the_added_languages_and_aliases() {
    let cases = [
        (b"makefile".as_slice(), "make"),
        (b"conf".as_slice(), "ini"),
        (b"env".as_slice(), "dotenv"),
        (b"gql".as_slice(), "graphql"),
        (b"dart".as_slice(), "dart"),
        (b"sc".as_slice(), "scala"),
        (b"exs".as_slice(), "elixir"),
        (b"hs".as_slice(), "haskell"),
        (b"pl".as_slice(), "perl"),
        (b"r".as_slice(), "r"),
        (b"gradle".as_slice(), "groovy"),
        (b"nginx".as_slice(), "nginx"),
        (b"md".as_slice(), "markdown"),
        (b"txt".as_slice(), "text"),
        (b"patch".as_slice(), "diff"),
        (b"shellscript".as_slice(), "sh"),
        (b"mm".as_slice(), "c"),
        (b"vue".as_slice(), "html"),
    ];
    for (alias, label) in cases {
        assert_eq!(resolve(alias).expect("profile").label, label);
    }
}

#[test]
fn infer_detects_diff_patches_without_a_fence_label() {
    for patch in [
        b"--- a/main.zig\n+++ b/main.zig\n@@ -1 +1 @@\n-old\n+new".as_slice(),
        b"diff --git a/f b/f\nindex 1..2\n".as_slice(),
        b"\n@@ -3,2 +3,2 @@\n-x\n+y".as_slice(),
    ] {
        assert_eq!(infer(patch).expect("diff profile").label, "diff");
    }
    assert!(infer(b"plain prose about --- things").is_none());
    assert!(infer(b"--- a heading rule\nbody").is_none());
    assert!(infer(b"- item\n+ other").is_none());
}
