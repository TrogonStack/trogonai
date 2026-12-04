use super::*;

fn component(wat_text: &str) -> Vec<u8> {
    wat::parse_str(wat_text).expect("valid wat")
}

#[test]
fn validation_requires_the_handler_export() {
    let bytes = component("(component)");
    assert!(matches!(validate(&bytes), Err(ComposeError::MissingHandler)));
}

#[test]
fn validation_refuses_a_non_wasi_import() {
    let bytes = component(r#"(component (import "acme:evil/thing@0.1.0" (instance)))"#);
    assert!(matches!(validate(&bytes), Err(ComposeError::ForeignImport(name)) if name.starts_with("acme:")));
}

#[test]
fn validation_refuses_garbage() {
    assert!(matches!(validate(b"nope"), Err(ComposeError::Invalid(_))));
}

#[test]
fn every_environment_version_is_served_by_stdio() {
    for import in [
        "wasi:cli/environment@0.3.0",
        "wasi:cli/environment@0.3.1",
        "wasi:cli/environment@0.3.0-rc-2026-01-06",
        "wasi:cli/environment",
    ] {
        assert_eq!(
            stdio_export_for(import),
            Some(constants::ENVIRONMENT_INTERFACE),
            "{import}"
        );
    }
}

#[test]
fn stdout_and_stderr_are_served_by_stdio_and_the_rest_is_hoisted() {
    assert_eq!(stdio_export_for(STDOUT_INTERFACE), Some(STDOUT_INTERFACE));
    assert_eq!(stdio_export_for(STDERR_INTERFACE), Some(STDERR_INTERFACE));
    for import in [
        "wasi:clocks/monotonic-clock@0.3.0",
        "wasi:cli/stdin@0.3.0",
        "acme:cli/environment@0.3.0",
        "wasi:other/environment@0.3.0",
    ] {
        assert_eq!(stdio_export_for(import), None, "{import}");
    }
}

#[test]
fn reads_only_the_top_level_imports() {
    let bytes = component(
        r#"(component
            (import "wasi:cli/environment@0.3.0" (instance))
            (component (import "wasi:cli/stdout@0.3.0" (instance)))
        )"#,
    );
    assert_eq!(
        guest_imports(&bytes).expect("parses"),
        vec!["wasi:cli/environment@0.3.0".to_string()]
    );
}

#[test]
fn a_component_that_is_not_a_component_names_its_role() {
    let guest = CappedGuest {
        bytes: component("(component)"),
        memories_seen: 0,
        memories_capped: 0,
        budget_pages: 1,
    };
    let composer = Composer::new(RunnerArtifacts::new(b"junk".to_vec(), b"junk".to_vec()));
    assert!(matches!(
        composer.compose(&guest),
        Err(ComposeError::Package { role: "stdio", .. })
    ));
}
