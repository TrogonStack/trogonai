//! Link smoke tests for both top-level trogonai worlds.

#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

mod support;

use support::required_component;
use trogonai_harness_wasmtime_host::{HostState, core_linker, engine, run_core, store, terminal_linker};
use wasmtime::component::Component;

#[tokio::test]
async fn both_world_linkers_satisfy_custom_trogonai_imports() -> anyhow::Result<()> {
    let engine = engine()?;
    let component = Component::new(
        &engine,
        wat::parse_str(
            r#"
                (component
                    (type $interface (instance))
                    (import "trogonstack:trogonai/host-tools@0.1.0" (instance (type $interface)))
                    (import "trogonstack:trogonai/workspace@0.1.0" (instance (type $interface)))
                    (import "trogonstack:trogonai/config-store@0.1.0" (instance (type $interface)))
                    (import "trogonstack:trogonai/session-store@0.1.0" (instance (type $interface)))
                    (import "trogonstack:trogonai/clipboard@0.1.0" (instance (type $interface)))
                )
            "#,
        )?,
    )?;

    let core = core_linker(&engine)?;
    let mut core_store = store(&engine, HostState::denied());
    core.instantiate_async(&mut core_store, &component).await?;

    let terminal = terminal_linker(&engine)?;
    let mut terminal_store = store(&engine, HostState::denied());
    terminal.instantiate_async(&mut terminal_store, &component).await?;

    Ok(())
}

#[tokio::test]
async fn active_linkers_refuse_an_oauth_store_import() -> anyhow::Result<()> {
    let engine = engine()?;
    // Wasmtime accepts an instance import that exports nothing even when the
    // linker never defined that name. `load` is an export, so a missing host
    // implementation is a real refusal.
    let component = Component::new(
        &engine,
        wat::parse_str(
            r#"
                (component
                    (import "trogonstack:trogonai/oauth-store@0.1.0" (instance $oauth
                        (export "load" (func (result u32)))
                    ))
                    (core func $load (canon lower (func $oauth "load")))
                    (core module $caller
                        (import "" "load" (func $load (result i32)))
                        (func (export "run") (result i32) call $load)
                    )
                    (core instance $caller (instantiate $caller
                        (with "" (instance (export "load" (func $load))))
                    ))
                    (func (export "run") (result u32)
                        (canon lift (core func $caller "run"))
                    )
                )
            "#,
        )?,
    )?;
    let imports: Vec<String> = component
        .component_type()
        .imports(&engine)
        .map(|(name, _)| name.to_owned())
        .collect();
    assert!(
        imports.iter().any(|name| name.contains("oauth-store")),
        "the fixture dropped its oauth-store import: {imports:?}"
    );

    // `Linker::instance` defines the name and errors when it already exists.
    // That fails if `oauth_store::add_to_linker` is wired in, even when this
    // fixture's `load` type would not match the host's.
    for (label, mut linker) in [("core", core_linker(&engine)?), ("terminal", terminal_linker(&engine)?)] {
        if let Err(error) = linker.instance("trogonstack:trogonai/oauth-store@0.1.0") {
            panic!("{label} linker already defines oauth-store: {error}");
        }
    }
    for (label, linker) in [("core", core_linker(&engine)?), ("terminal", terminal_linker(&engine)?)] {
        let mut guest = store(&engine, HostState::denied());
        let refused = linker
            .instantiate_async(&mut guest, &component)
            .await
            .err()
            .unwrap_or_else(|| panic!("{label} linked oauth-store, which must be refused"));
        let message = refused.to_string();
        assert!(
            message.contains("oauth-store"),
            "{label} refusal did not name oauth-store: {message}"
        );
    }
    Ok(())
}

#[cfg_attr(
    trogonai_skip_component_tests,
    ignore = "TROGONAI_AGENT_SKIP_COMPONENT_TESTS=1 was set when this test binary was built: the \
              component artifact this test needs was not found. See required_component's \
              own message for what was verified. Rebuild without the variable set to run \
              this test for real."
)]
#[tokio::test]
async fn the_built_core_guest_runs_its_full_lifecycle() -> anyhow::Result<()> {
    let Some(component) = required_component("trogonai-core.wasm") else {
        return Ok(());
    };

    run_core(component).await
}

#[cfg_attr(
    trogonai_skip_component_tests,
    ignore = "TROGONAI_AGENT_SKIP_COMPONENT_TESTS=1 was set when this test binary was built: the \
              component artifact this test needs was not found. See required_component's \
              own message for what was verified. Rebuild without the variable set to run \
              this test for real."
)]
#[tokio::test]
async fn the_built_terminal_guest_links() -> anyhow::Result<()> {
    let Some(path) = required_component("trogonai-term.wasm") else {
        return Ok(());
    };
    let engine = engine()?;
    let component = Component::from_file(&engine, path)?;
    let linker = terminal_linker(&engine)?;
    let mut store = store(&engine, HostState::denied());
    linker.instantiate_async(&mut store, &component).await?;
    Ok(())
}
