//! The host refuses a component whose resolved imports reach `wasi:filesystem`.
//!
//! The `components` task greps WIT text for direct `import wasi:filesystem`
//! lines. These tests cover the routes a grep misses: a dependency interface
//! that `use`s a filesystem type, and a nested component inside a composition.

#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

mod support;

use support::{recorded_components, required_component};
use trogonai_harness_wasmtime_host::{engine, forbidden_imports, load_component};
use wasmtime::component::Component;

fn component(wat_text: &str) -> anyhow::Result<(wasmtime::Engine, Component)> {
    let engine = engine()?;
    let component = Component::new(&engine, wat::parse_str(wat_text)?)?;
    Ok((engine, component))
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "TROGONAI_AGENT_SKIP_COMPONENT_TESTS is set")]
#[test]
fn every_built_component_resolves_no_forbidden_import() -> anyhow::Result<()> {
    let engine = engine()?;
    // Every artifact `components` builds, not a copy of its list that can drift.
    let Some(names) = recorded_components() else {
        return Ok(());
    };
    for name in &names {
        let Some(path) = required_component(name) else {
            return Ok(());
        };
        let component = load_component(&engine, path)?;
        assert_eq!(forbidden_imports(&engine, &component), Vec::<String>::new(), "{name}");
    }
    Ok(())
}

#[test]
fn a_filesystem_type_used_by_a_dependency_interface_is_a_forbidden_import() -> anyhow::Result<()> {
    let (engine, component) = component(
        r#"
            (component
                (import "wasi:filesystem/types@0.3.0" (instance $fs
                    (export "descriptor" (type (sub resource)))
                ))
                (alias export $fs "descriptor" (type $descriptor))
                (import "example:dep/reader@0.1.0" (instance
                    (alias outer 1 $descriptor (type $d))
                    (export "read" (func (param "file" (borrow $d))))
                ))
            )
        "#,
    )?;

    assert_eq!(
        forbidden_imports(&engine, &component),
        vec!["wasi:filesystem/types@0.3.0".to_owned()]
    );
    Ok(())
}

#[test]
fn a_filesystem_import_inside_a_composition_is_a_forbidden_import() -> anyhow::Result<()> {
    let (engine, component) = component(
        r#"
            (component
                (import "wasi:filesystem/preopens@0.3.0" (instance $preopens))
                (component $inner
                    (import "wasi:filesystem/preopens@0.3.0" (instance))
                )
                (instance (instantiate $inner
                    (with "wasi:filesystem/preopens@0.3.0" (instance $preopens))
                ))
            )
        "#,
    )?;

    assert_eq!(
        forbidden_imports(&engine, &component),
        vec!["wasi:filesystem/preopens@0.3.0".to_owned()]
    );
    Ok(())
}

#[test]
fn a_component_without_filesystem_imports_has_none_to_report() -> anyhow::Result<()> {
    let (engine, component) = component(
        r#"
            (component
                (import "wasi:cli/stdin@0.3.0" (instance))
                (import "trogonstack:trogonai/workspace@0.1.0" (instance))
            )
        "#,
    )?;

    assert!(forbidden_imports(&engine, &component).is_empty());
    Ok(())
}

#[test]
fn loading_a_component_with_a_forbidden_import_fails_and_names_it() -> anyhow::Result<()> {
    let path = std::env::temp_dir().join(format!("trogonai-import-guard-{}.wasm", std::process::id()));
    std::fs::write(
        &path,
        wat::parse_str(
            r#"
                (component
                    (import "wasi:filesystem/types@0.3.0" (instance))
                )
            "#,
        )?,
    )?;

    let error = load_component(&engine()?, &path).expect_err("refused");
    std::fs::remove_file(&path)?;
    let message = error.to_string();
    assert!(message.contains("forbidden"), "{message}");
    assert!(message.contains("wasi:filesystem/types@0.3.0"), "{message}");
    Ok(())
}
