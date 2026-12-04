//! Compile-fail and compile-pass cases for `TestCase`'s given/when/then typestate chain,
//! and for the `must_use` guards on `ActBuilder` and `ActChain`.
#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

fn expose_mbx_fingerprint_to_trybuild() {
    let Some(exe) = std::env::args_os().next().map(std::path::PathBuf::from) else {
        return;
    };
    let Some(out) = exe.parent().and_then(|parent| parent.parent()) else {
        return;
    };
    if out.join("deps").is_dir() {
        return;
    }
    let Some(hash) = exe
        .file_name()
        .and_then(|name| name.to_str())
        .and_then(|name| name.rsplit_once('-'))
        .map(|(_, hash)| hash)
    else {
        return;
    };
    let fingerprint = out.join(".fingerprint").join(format!("trogon-decider-{hash}"));
    if std::fs::create_dir_all(&fingerprint).is_err() {
        return;
    }
    let _ = std::fs::write(
        fingerprint.join("features.json"),
        r#"{"features":"[\"test-support\"]"}"#,
    );
}

#[test]
fn given_when_then_typestate() {
    expose_mbx_fingerprint_to_trybuild();
    let tests = trybuild::TestCases::new();
    tests.pass("tests/ui/pass/*.rs");
    tests.compile_fail("tests/ui/fail/*.rs");
}
