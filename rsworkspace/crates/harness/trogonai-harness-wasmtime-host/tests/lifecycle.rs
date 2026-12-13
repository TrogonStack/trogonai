//! Lifecycle tests against built `trogonai-harness-core` / `trogonai-harness-term` component artifacts.

#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

mod support;

use std::path::Path;
use std::pin::Pin;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::task::{Context, Poll};
use std::time::Duration;

use core::exports::trogonstack::trogonai::core_lifecycle::{Initialization, LifecycleError};
use support::required_component;
use terminal::exports::trogonstack::trogonai::terminal_lifecycle::TerminalRunError;
use tokio::io::{AsyncRead, ReadBuf};
use tokio::sync::Notify;
use trogonai_harness_wasmtime_host::{
    HostState, INTERRUPTED, core, core_linker, engine, run_core_with_state, store, terminal, terminal_linker,
};
use wasmtime::component::Component;
use wasmtime_wasi::WasiCtx;
use wasmtime_wasi::cli::{IsTerminal, StdinStream};

#[cfg_attr(
    trogonai_skip_component_tests,
    ignore = "TROGONAI_AGENT_SKIP_COMPONENT_TESTS=1 was set when this test binary was built: the \
              component artifact this test needs was not found. See required_component's \
              own message for what was verified. Rebuild without the variable set to run \
              this test for real."
)]
#[tokio::test]
async fn core_component_initializes_and_shuts_down() -> anyhow::Result<()> {
    let Some(path) = required_component("trogonai-core.wasm") else {
        return Ok(());
    };
    initialize_core(&path).await
}

#[cfg_attr(
    trogonai_skip_component_tests,
    ignore = "TROGONAI_AGENT_SKIP_COMPONENT_TESTS=1 was set when this test binary was built: the \
              component artifact this test needs was not found. See required_component's \
              own message for what was verified. Rebuild without the variable set to run \
              this test for real."
)]
#[tokio::test]
async fn terminal_component_links_and_reports_lifecycle() -> anyhow::Result<()> {
    let Some(path) = required_component("trogonai-term.wasm") else {
        return Ok(());
    };
    let engine = engine()?;
    let component = Component::from_file(&engine, &path)?;
    let linker = terminal_linker(&engine)?;
    let mut store = store(&engine, HostState::in_memory());
    let instance = terminal::Terminal::instantiate_async(&mut store, &component, &linker).await?;
    let lifecycle = instance.trogonstack_trogonai_terminal_lifecycle();
    let options = terminal::exports::trogonstack::trogonai::terminal_lifecycle::Initialization {
        configuration: None,
        initial_size: None,
    };
    let initialized = store
        .run_concurrent(async |accessor| lifecycle.call_initialize(accessor, options).await)
        .await??;
    match initialized {
        Ok(()) => {
            store
                .run_concurrent(async |accessor| lifecycle.call_shutdown(accessor).await)
                .await??
                .map_err(|error| anyhow::anyhow!("terminal shutdown failed: {error:?}"))?;
        }
        Err(terminal::exports::trogonstack::trogonai::terminal_lifecycle::TerminalRunError::TerminalUnavailable) => {
            // Isolated WASI context has no TTY; linking plus the lifecycle error is the contract.
        }
        Err(error) => anyhow::bail!("unexpected terminal initialize error: {error:?}"),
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
async fn terminal_component_validates_the_launch_document_before_the_tty() -> anyhow::Result<()> {
    let Some(path) = required_component("trogonai-term.wasm") else {
        return Ok(());
    };
    let engine = engine()?;
    let component = Component::from_file(&engine, &path)?;
    let linker = terminal_linker(&engine)?;

    for (configuration, expected) in [
        (
            br#"{"resumme":"last"}"#.to_vec(),
            TerminalRunError::InvalidConfiguration,
        ),
        (b"not json".to_vec(), TerminalRunError::InvalidConfiguration),
        (br#"{"model":""}"#.to_vec(), TerminalRunError::InvalidConfiguration),
        (
            br#"{"permissionMode":"code"}"#.to_vec(),
            TerminalRunError::InvalidConfiguration,
        ),
        // A well-formed launch passes validation; the isolated context then has no TTY.
        (
            br#"{"resume":"last","record":true,"model":"provider/launch-model","permissionMode":"ask"}"#.to_vec(),
            TerminalRunError::TerminalUnavailable,
        ),
    ] {
        let mut store = store(&engine, HostState::in_memory());
        let instance = terminal::Terminal::instantiate_async(&mut store, &component, &linker).await?;
        let lifecycle = instance.trogonstack_trogonai_terminal_lifecycle();
        let options = terminal::exports::trogonstack::trogonai::terminal_lifecycle::Initialization {
            configuration: Some(configuration.clone()),
            initial_size: None,
        };
        let initialized = store
            .run_concurrent(async |accessor| lifecycle.call_initialize(accessor, options).await)
            .await??;
        assert_eq!(
            initialized,
            Err(expected),
            "configuration {}",
            String::from_utf8_lossy(&configuration)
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
async fn core_component_rejects_duplicate_lifecycle_calls_and_allows_reinitialization() -> anyhow::Result<()> {
    let Some(path) = required_component("trogonai-core.wasm") else {
        return Ok(());
    };
    let engine = engine()?;
    let component = Component::from_file(&engine, &path)?;
    let linker = core_linker(&engine)?;
    let mut store = store(&engine, HostState::in_memory());
    let instance = core::Core::instantiate_async(&mut store, &component, &linker).await?;
    let lifecycle = instance.trogonstack_trogonai_core_lifecycle();
    let options = || Initialization { configuration: None };

    let shutdown_first = store
        .run_concurrent(async |accessor| lifecycle.call_shutdown(accessor).await)
        .await??;
    assert_eq!(shutdown_first, Err(LifecycleError::NotInitialized));

    store
        .run_concurrent(async |accessor| lifecycle.call_initialize(accessor, options()).await)
        .await??
        .map_err(|error| anyhow::anyhow!("first initialize failed: {error:?}"))?;
    let twice = store
        .run_concurrent(async |accessor| lifecycle.call_initialize(accessor, options()).await)
        .await??;
    assert_eq!(twice, Err(LifecycleError::AlreadyInitialized));

    store
        .run_concurrent(async |accessor| lifecycle.call_shutdown(accessor).await)
        .await??
        .map_err(|error| anyhow::anyhow!("shutdown failed: {error:?}"))?;
    let shutdown_twice = store
        .run_concurrent(async |accessor| lifecycle.call_shutdown(accessor).await)
        .await??;
    assert_eq!(shutdown_twice, Err(LifecycleError::NotInitialized));

    store
        .run_concurrent(async |accessor| lifecycle.call_initialize(accessor, options()).await)
        .await??
        .map_err(|error| anyhow::anyhow!("reinitialize after shutdown failed: {error:?}"))?;
    store
        .run_concurrent(async |accessor| lifecycle.call_shutdown(accessor).await)
        .await??
        .map_err(|error| anyhow::anyhow!("final shutdown failed: {error:?}"))
}

#[cfg_attr(
    trogonai_skip_component_tests,
    ignore = "TROGONAI_AGENT_SKIP_COMPONENT_TESTS=1 was set when this test binary was built: the \
              component artifact this test needs was not found. See required_component's \
              own message for what was verified. Rebuild without the variable set to run \
              this test for real."
)]
#[tokio::test]
async fn terminal_component_rejects_run_and_shutdown_before_initialize() -> anyhow::Result<()> {
    let Some(path) = required_component("trogonai-term.wasm") else {
        return Ok(());
    };
    let engine = engine()?;
    let component = Component::from_file(&engine, &path)?;
    let linker = terminal_linker(&engine)?;
    let mut store = store(&engine, HostState::in_memory());
    let instance = terminal::Terminal::instantiate_async(&mut store, &component, &linker).await?;
    let lifecycle = instance.trogonstack_trogonai_terminal_lifecycle();

    let ran = store
        .run_concurrent(async |accessor| lifecycle.call_run(accessor).await)
        .await??;
    assert_eq!(ran, Err(TerminalRunError::NotInitialized));
    let shut_down = store
        .run_concurrent(async |accessor| lifecycle.call_shutdown(accessor).await)
        .await??;
    assert_eq!(shut_down, Err(TerminalRunError::NotInitialized));
    Ok(())
}

/// A stdin that stays open and never says anything, and remembers whether the
/// guest has parked on a pending read.
#[derive(Clone, Default)]
struct SilentStdin {
    parked: Arc<AtomicBool>,
    ready: Arc<Notify>,
}

impl IsTerminal for SilentStdin {
    fn is_terminal(&self) -> bool {
        false
    }
}

impl StdinStream for SilentStdin {
    fn async_stream(&self) -> Box<dyn AsyncRead + Send + Sync> {
        Box::new(NeverReady(self.clone()))
    }
}

struct NeverReady(SilentStdin);

impl AsyncRead for NeverReady {
    fn poll_read(self: Pin<&mut Self>, _: &mut Context<'_>, _: &mut ReadBuf<'_>) -> Poll<std::io::Result<()>> {
        self.0.parked.store(true, Ordering::SeqCst);
        self.0.ready.notify_one();
        Poll::Pending
    }
}

#[tokio::test]
async fn opening_stdin_does_not_claim_that_the_guest_is_parked_on_a_read() {
    let stdin = SilentStdin::default();
    let mut stream = Box::into_pin(stdin.async_stream());
    assert!(!stdin.parked.load(Ordering::SeqCst));
    std::future::poll_fn(|context| {
        let mut bytes = [0; 1];
        let mut buffer = ReadBuf::new(&mut bytes);
        assert!(stream.as_mut().poll_read(context, &mut buffer).is_pending());
        Poll::Ready(())
    })
    .await;
    assert!(stdin.parked.load(Ordering::SeqCst));
}

/// The core guest's `run` serves ACP over stdin until it closes. Given a
/// stdin that never closes and never speaks, `run` parks on the host with no
/// guest code executing, which is exactly the case an epoch check cannot
/// reach. The runner must still bring it down on request, and must still get
/// `shutdown` through afterwards.
#[cfg_attr(
    trogonai_skip_component_tests,
    ignore = "TROGONAI_AGENT_SKIP_COMPONENT_TESTS=1 was set when this test binary was built: the \
              component artifact this test needs was not found. See required_component's \
              own message for what was verified. Rebuild without the variable set to run \
              this test for real."
)]
#[tokio::test]
async fn an_interrupted_core_run_that_waits_on_stdin_comes_down_and_still_shuts_down() -> anyhow::Result<()> {
    let Some(path) = required_component("trogonai-core.wasm") else {
        return Ok(());
    };
    let stdin = SilentStdin::default();
    let wasi = WasiCtx::builder().stdin(stdin.clone()).build();
    let state = HostState::in_memory_with_wasi(wasi);
    let interruption = state.interruption();

    let run = run_core_with_state(&path, state, None);
    tokio::pin!(run);
    tokio::select! {
        outcome = &mut run => anyhow::bail!("core runner exited before parking on stdin: {outcome:?}"),
        () = stdin.ready.notified() => {},
    }
    assert!(stdin.parked.load(Ordering::SeqCst));
    interruption.interrupt();
    let outcome = tokio::time::timeout(Duration::from_secs(120), run)
        .await
        .expect("the interrupted run returns");

    let error = outcome.expect_err("an interrupted run is a failed run");
    let report = format!("{error:#}");
    assert!(report.contains("core run failed"), "{report}");
    assert!(report.contains(INTERRUPTED), "{report}");
    assert!(
        !report.contains("shutdown failed"),
        "shutdown ran clean after the interrupted run: {report}"
    );
    Ok(())
}

async fn initialize_core(path: &Path) -> anyhow::Result<()> {
    let engine = engine()?;
    let component = Component::from_file(&engine, path)?;
    let linker = core_linker(&engine)?;
    let mut store = store(&engine, HostState::in_memory());
    let instance = core::Core::instantiate_async(&mut store, &component, &linker).await?;
    let lifecycle = instance.trogonstack_trogonai_core_lifecycle();
    let options = core::exports::trogonstack::trogonai::core_lifecycle::Initialization { configuration: None };
    store
        .run_concurrent(async |accessor| lifecycle.call_initialize(accessor, options).await)
        .await??
        .map_err(|error| anyhow::anyhow!("core initialize failed: {error:?}"))?;
    store
        .run_concurrent(async |accessor| lifecycle.call_shutdown(accessor).await)
        .await??
        .map_err(|error| anyhow::anyhow!("core shutdown failed: {error:?}"))
}
