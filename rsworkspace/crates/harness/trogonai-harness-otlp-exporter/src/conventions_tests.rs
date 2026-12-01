#[test]
fn the_schema_url_is_the_one_the_registry_manifest_declares() {
    let manifest = include_str!("../../../../../otel/semconv/harness/registry/manifest.yaml");

    assert!(
        manifest.contains(&format!("schema_url: {}", super::SCHEMA_URL)),
        "manifest.yaml declares a different schema_url"
    );
}

/// Every attribute, metric and event name the registry defines, read
/// with the few line shapes the registry files use.
fn registry_names() -> Vec<String> {
    let files = [
        include_str!("../../../../../otel/semconv/harness/registry/trogonai.yaml"),
        include_str!("../../../../../otel/semconv/harness/registry/upstream_gen_ai.yaml"),
        include_str!("../../../../../otel/semconv/harness/registry/upstream_http.yaml"),
    ];
    let mut names = Vec::new();
    for file in files {
        for line in file.lines() {
            // Attribute ids sit at six spaces; a group's own id at two and
            // an enum member's (which has no dot) deeper.
            let attribute = line.strip_prefix("      - id: ").filter(|name| name.contains('.'));
            let metric = line.trim_start().strip_prefix("metric_name: ");
            let event = line.strip_prefix("    name: ");
            names.extend(attribute.or(metric).or(event).map(str::to_owned));
        }
    }
    names
}

#[test]
fn every_name_the_registry_defines_is_generated() {
    let generated = include_str!("semconv/mod.rs");
    let names = registry_names();

    assert!(names.len() > 30, "the registry reads back: {names:?}");
    for name in names {
        assert!(
            generated.contains(&format!("\"{name}\"")),
            "`{name}` is in the registry but not generated; run mise run semconv-generate"
        );
    }
}
