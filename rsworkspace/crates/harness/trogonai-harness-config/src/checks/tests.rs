use serde_json::json;

use super::*;

#[test]
fn a_declared_check_is_read_with_its_defaults() {
    let checks = Checks::parse(&json!({
        "format": {"program": "/bin/rustfmt", "args": ["--check", "a.rs"], "inputs": ["a.rs"]}
    }))
    .expect("valid");
    let check = &checks.checks()[0];
    assert_eq!(check.name, "format");
    assert_eq!(check.description, "Runs /bin/rustfmt.");
    assert_eq!(check.args, ["--check", "a.rs"]);
    assert_eq!(check.timeout_secs, 120);
}

#[test]
fn a_check_that_could_cover_less_than_it_claims_is_refused() {
    for declaration in [
        json!({"program": "rustfmt", "inputs": ["a.rs"]}),
        json!({"program": "/bin/rustfmt"}),
        json!({"program": "/bin/rustfmt", "inputs": []}),
        json!({"program": "/bin/rustfmt", "inputs": ["../a.rs"]}),
        json!({"program": "/bin/rustfmt", "inputs": ["/etc/a.rs"]}),
        json!({"program": "/bin/rustfmt", "inputs": ["./a.rs"]}),
        json!({"program": "/bin/rustfmt", "inputs": ["a.rs"], "timeout_secs": 0}),
        json!({"program": "/bin/rustfmt", "inputs": ["a.rs"], "cwd": "src"}),
        json!({"program": "/bin/rustfmt", "inputs": ["a.rs"], "env": {"A": "1"}}),
    ] {
        assert!(Checks::parse(&json!({"format": declaration})).is_err(), "{declaration}");
    }
    assert!(Checks::parse(&json!({"a/b": {"program": "/x", "inputs": ["a"]}})).is_err());
    assert!(Checks::parse(&json!(["format"])).is_err());
}
