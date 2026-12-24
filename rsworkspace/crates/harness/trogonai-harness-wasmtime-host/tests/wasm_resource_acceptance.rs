//! Resource ownership and measured baselines through the built guest entrypoints.

#![allow(clippy::expect_used, clippy::panic, clippy::unwrap_used)]

#[path = "support/resource_observers.rs"]
mod resource_observers;
mod support;

use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

use resource_observers::{ANSWER, Capture, Delivery, Lifetimes, Provider};
use trogonai_harness_wasmtime_host::embed::exports::trogonstack::trogonai::agent::{Disposition, TurnOutcome};
use trogonai_harness_wasmtime_host::tool_role::{ToolRoleCall, ToolRoleState, describe_and_call, load_tool_component};
use trogonai_harness_wasmtime_host::workspace_files::WorkspaceFileLimits;
use trogonai_harness_wasmtime_host::{HostState, ResourceBudget, embed, embed_linker, engine, store};
use wasmtime::component::{Component, ResourceAny};
use wasmtime::{Engine, Store};
use wasmtime_wasi::WasiView;

const CYCLES: usize = 24;
const OPEN: &[u8] = br#"{"defaultModel":"rust/test1"}"#;

fn host_resources(store: &mut Store<HostState>) -> usize {
    store.data_mut().ctx().table.iter_mut().count()
}

fn component(engine: &Engine) -> anyhow::Result<Component> {
    Ok(Component::from_file(
        engine,
        support::required_component("trogonai-embed.wasm"),
    )?)
}

async fn open(store: &mut Store<HostState>, instance: &embed::Embed) -> anyhow::Result<ResourceAny> {
    store
        .run_concurrent(async |accessor| {
            instance
                .trogonstack_trogonai_agent()
                .call_open(accessor, Some(OPEN.to_vec()))
                .await
        })
        .await??
        .map_err(|error| anyhow::anyhow!("open: {error:?}"))
}

async fn prompt(
    store: &mut Store<HostState>,
    instance: &embed::Embed,
    session: ResourceAny,
    text: &str,
) -> anyhow::Result<()> {
    let receipt = store
        .run_concurrent(async |accessor| {
            instance
                .trogonstack_trogonai_agent()
                .session()
                .call_prompt(accessor, session, "turn".to_owned(), text.to_owned(), Vec::new())
                .await
        })
        .await??;
    assert_eq!(receipt.disposition, Disposition::Pending, "{receipt:?}");
    Ok(())
}

async fn settled(store: &mut Store<HostState>, instance: &embed::Embed, session: ResourceAny) -> anyhow::Result<()> {
    tokio::time::timeout(
        support::HANG_GUARD,
        store.run_concurrent(async |accessor| {
            loop {
                let status = instance
                    .trogonstack_trogonai_agent()
                    .session()
                    .call_command_status(accessor, session, "turn".to_owned())
                    .await?;
                if status.disposition != Disposition::Pending {
                    anyhow::ensure!(
                        status.disposition == Disposition::Accepted && status.message.is_none(),
                        "turn did not settle successfully: {status:?}"
                    );
                    return Ok::<_, anyhow::Error>(());
                }
                tokio::task::yield_now().await;
            }
        }),
    )
    .await???;
    Ok(())
}

async fn released(store: &mut Store<HostState>, streams: &Lifetimes) -> anyhow::Result<()> {
    tokio::time::timeout(
        support::HANG_GUARD,
        store.run_concurrent(async |_| {
            while streams.live.load(Ordering::SeqCst) != 0 {
                tokio::task::yield_now().await;
            }
        }),
    )
    .await??;
    Ok(())
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built trogonai-embed.wasm")]
#[tokio::test]
async fn repeated_built_guest_sessions_release_streams_and_return_to_the_resource_baseline() -> anyhow::Result<()> {
    let engine = engine()?;
    let load_started = Instant::now();
    let component = component(&engine)?;
    let compile = load_started.elapsed();
    let streams = Arc::new(Lifetimes::default());
    let consumers = Arc::new(Lifetimes::default());
    let (parked, _parked_rx) = tokio::sync::mpsc::unbounded_channel();
    let host = HostState::in_memory().with_provider_service(support::host_provider_service(Arc::new(Provider {
        streams: Arc::clone(&streams),
        parked,
    })));
    let mut store = store(&engine, host);
    let instantiate_started = Instant::now();
    let instance = embed::Embed::instantiate_async(&mut store, &component, &embed_linker(&engine)?).await?;
    let instantiate = instantiate_started.elapsed();
    let baseline = host_resources(&mut store);
    let mut peak = baseline;
    eprintln!(
        "RESOURCE_BASELINE compile_us={} instantiate_us={} host_resources={baseline}",
        compile.as_micros(),
        instantiate.as_micros()
    );

    for cycle in 0..CYCLES {
        let opened = Instant::now();
        let session = open(&mut store, &instance).await?;
        let open_time = opened.elapsed();
        peak = peak.max(host_resources(&mut store));
        let started = Instant::now();
        prompt(&mut store, &instance, session, "complete").await?;
        peak = peak.max(host_resources(&mut store));
        let stream = store
            .run_concurrent(async |accessor| {
                instance
                    .trogonstack_trogonai_agent()
                    .session()
                    .call_events(accessor, session, None)
                    .await
            })
            .await??
            .map_err(|error| anyhow::anyhow!("events: {error:?}"))?;
        let (done, received) = tokio::sync::oneshot::channel();
        stream.pipe(
            &mut store,
            Capture {
                delivery: Delivery::default(),
                done: Some(done),
                _lifetime: consumers.acquire(),
            },
        )?;
        let delivery =
            tokio::time::timeout(support::HANG_GUARD, store.run_concurrent(async |_| received.await)).await???;
        let turn = started.elapsed();
        assert_eq!(delivery.text, ANSWER);
        assert_eq!(delivery.finished, vec![TurnOutcome::Completed]);
        let first_text = delivery
            .first_text
            .expect("provider text observed")
            .duration_since(started);
        settled(&mut store, &instance, session).await?;
        peak = peak.max(host_resources(&mut store));
        session.resource_drop_async(&mut store).await?;
        released(&mut store, &streams).await?;
        streams.assert_released(cycle + 1);
        consumers.assert_released(cycle + 1);
        let after = host_resources(&mut store);
        assert_eq!(after, baseline, "live host resources grew after cycle {cycle}");
        eprintln!(
            "RESOURCE_SAMPLE cycle={cycle} open_us={} first_text_us={} stream_us={} events={} host_after={after} sampled_host_peak={peak} provider_peak={} consumer_peak={}",
            open_time.as_micros(),
            first_text.as_micros(),
            turn.as_micros(),
            delivery.events,
            streams.peak.load(Ordering::SeqCst),
            consumers.peak.load(Ordering::SeqCst)
        );
    }
    assert_eq!(streams.peak.load(Ordering::SeqCst), 1);
    assert_eq!(consumers.peak.load(Ordering::SeqCst), 1);
    Ok(())
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built trogonai-embed.wasm")]
#[tokio::test]
async fn repeated_cancel_and_drop_release_parked_provider_streams_before_the_next_session() -> anyhow::Result<()> {
    let engine = engine()?;
    let component = component(&engine)?;
    let streams = Arc::new(Lifetimes::default());
    let consumers = Arc::new(Lifetimes::default());
    let (parked, mut parked_rx) = tokio::sync::mpsc::unbounded_channel();
    let mut store = store(
        &engine,
        HostState::in_memory().with_provider_service(support::host_provider_service(Arc::new(Provider {
            streams: Arc::clone(&streams),
            parked,
        }))),
    );
    let instance = embed::Embed::instantiate_async(&mut store, &component, &embed_linker(&engine)?).await?;
    let baseline = host_resources(&mut store);
    for cycle in 0..CYCLES {
        let session = open(&mut store, &instance).await?;
        prompt(&mut store, &instance, session, "park").await?;
        let parked = tokio::time::timeout(
            support::HANG_GUARD,
            store.run_concurrent(async |_| parked_rx.recv().await),
        )
        .await??;
        assert_eq!(parked, Some(()), "must enter the provider before cancellation");
        assert_eq!(streams.live.load(Ordering::SeqCst), 1);
        let events = store
            .run_concurrent(async |accessor| {
                instance
                    .trogonstack_trogonai_agent()
                    .session()
                    .call_events(accessor, session, None)
                    .await
            })
            .await??
            .map_err(|error| anyhow::anyhow!("events: {error:?}"))?;
        let (done, received) = tokio::sync::oneshot::channel();
        events.pipe(
            &mut store,
            Capture {
                delivery: Delivery::default(),
                done: Some(done),
                _lifetime: consumers.acquire(),
            },
        )?;
        let release_started = Instant::now();
        if cycle % 2 == 0 {
            let receipt = store
                .run_concurrent(async |accessor| {
                    instance
                        .trogonstack_trogonai_agent()
                        .session()
                        .call_cancel(accessor, session, "cancel".to_owned())
                        .await
                })
                .await??;
            assert_eq!(receipt.disposition, Disposition::Accepted, "{receipt:?}");
            settled(&mut store, &instance, session).await?;
            released(&mut store, &streams).await?;
            streams.assert_released(cycle + 1);
        }
        if cycle % 2 == 0 {
            let delivery =
                tokio::time::timeout(support::HANG_GUARD, store.run_concurrent(async |_| received.await)).await???;
            assert_eq!(delivery.finished, vec![TurnOutcome::Interrupted]);
            session.resource_drop_async(&mut store).await?;
        } else {
            session.resource_drop_async(&mut store).await?;
            tokio::time::timeout(support::HANG_GUARD, store.run_concurrent(async |_| received.await)).await???;
        }
        released(&mut store, &streams).await?;
        streams.assert_released(cycle + 1);
        consumers.assert_released(cycle + 1);
        assert_eq!(host_resources(&mut store), baseline, "cycle {cycle}");
        eprintln!(
            "RESOURCE_CANCEL cycle={cycle} cancel={} release_us={} host_after={baseline}",
            cycle % 2 == 0,
            release_started.elapsed().as_micros()
        );
    }
    let recovery = open(&mut store, &instance).await?;
    prompt(&mut store, &instance, recovery, "complete").await?;
    settled(&mut store, &instance, recovery).await?;
    recovery.resource_drop_async(&mut store).await?;
    released(&mut store, &streams).await?;
    streams.assert_released(CYCLES + 1);
    assert_eq!(streams.peak.load(Ordering::SeqCst), 1);
    assert_eq!(host_resources(&mut store), baseline);
    Ok(())
}

#[cfg_attr(
    trogonai_skip_component_tests,
    ignore = "requires built trogonai-workspace-read-tool.wasm"
)]
#[tokio::test]
async fn repeated_built_in_call_traps_drop_the_store_policy_and_preserve_sibling_handles() -> anyhow::Result<()> {
    let root = TrapWorkspace::new()?;
    let engine = engine()?;
    let trapping = load_tool_component(
        &engine,
        support::required_test_component("trogonai-tool-trap-fixture.wasm"),
    )?;
    let normal = load_tool_component(
        &engine,
        support::required_component("trogonai-workspace-read-tool.wasm"),
    )?;
    let policies = Arc::new(Lifetimes::default());
    let mut unrelated = ToolRoleState::new(WorkspaceFileLimits::default());
    unrelated.files.admit("main", &root.0)?;
    let sibling = unrelated.files.open("main", "sibling.txt")?;
    let call = |id: String| ToolRoleCall {
        session: "resource-traps".to_owned(),
        turn: 1,
        call: id,
        workspaces: vec!["main".to_owned()],
        max_input_bytes: 1024,
        max_result_bytes: 1024,
        deadline_after: Some(Duration::from_secs(5)),
        name: "read_file".to_owned(),
        input_json: r#"{"path":"note.txt"}"#.to_owned(),
    };
    for cycle in 0..CYCLES {
        let owner = policies.acquire();
        let mut state = ToolRoleState::new(WorkspaceFileLimits::default()).with_mutation_policy(move |_| {
            std::hint::black_box(&owner);
            false
        });
        state.files.admit("main", &root.0)?;
        let error = match describe_and_call(&engine, &trapping, state, call(format!("trap-{cycle}"))).await {
            Ok(_) => anyhow::bail!("the built in-call trap fixture returned normally"),
            Err(error) => error,
        };
        assert_eq!(
            error.downcast_ref::<wasmtime::Trap>(),
            Some(&wasmtime::Trap::UnreachableCodeReached)
        );
        policies.assert_released(cycle + 1);
        assert!(unrelated.files.opened_metadata(&sibling).is_ok());
        // Retaining the trap error must not retain its store or policy owner.
        let mut fresh = ToolRoleState::new(WorkspaceFileLimits::default());
        fresh.files.admit("main", &root.0)?;
        let recovered = describe_and_call(&engine, &normal, fresh, call(format!("recover-{cycle}"))).await?;
        assert_eq!(
            recovered.outcome.as_ref().expect("fresh read succeeds").content,
            "<path>note.txt</path>\n<content>\n1: admitted payload\n</content>"
        );
        policies.assert_released(cycle + 1);
        drop((error, recovered));
    }
    unrelated.files.drop_file(sibling)?;
    assert_eq!(std::fs::read(root.0.join("note.txt"))?, b"admitted payload");
    assert_eq!(std::fs::read(root.0.join("sibling.txt"))?, b"preserved");
    assert_eq!(std::fs::read_dir(&root.0)?.count(), 2);
    assert_eq!(policies.peak.load(Ordering::SeqCst), 1);
    Ok(())
}

struct TrapWorkspace(std::path::PathBuf);

impl TrapWorkspace {
    fn new() -> std::io::Result<Self> {
        let path = std::env::temp_dir().join(format!(
            "trogonai-resource-traps-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .expect("clock")
                .as_nanos()
        ));
        std::fs::create_dir(&path)?;
        let root = Self(path);
        std::fs::write(root.0.join("note.txt"), b"admitted payload")?;
        std::fs::write(root.0.join("sibling.txt"), b"preserved")?;
        Ok(root)
    }
}

impl Drop for TrapWorkspace {
    fn drop(&mut self) {
        std::fs::remove_dir_all(&self.0).expect("remove trap fixture workspace");
    }
}

#[cfg_attr(trogonai_skip_component_tests, ignore = "requires built trogonai-embed.wasm")]
#[tokio::test]
async fn built_guest_initial_tables_are_refused_below_their_measured_requirement() -> anyhow::Result<()> {
    let engine = engine()?;
    let component = component(&engine)?;
    let resources = component.resources_required().expect("closed component resources");
    let required = resources.max_initial_table_size.expect("guest has a function table");
    assert!(required > 0);
    let required = usize::try_from(required)?;
    eprintln!(
        "RESOURCE_REQUIREMENT memories={} max_initial_memory_pages={:?} tables={} max_initial_table_elements={required}",
        resources.num_memories, resources.max_initial_memory_size, resources.num_tables
    );
    let linker = embed_linker(&engine)?;
    let mut denied = store(
        &engine,
        HostState::in_memory().with_budget(ResourceBudget {
            table_elements: required - 1,
            ..ResourceBudget::default()
        }),
    );
    assert!(
        embed::Embed::instantiate_async(&mut denied, &component, &linker)
            .await
            .is_err(),
        "host table-element ceiling must reject the actual built artifact"
    );
    let mut admitted = store(
        &engine,
        HostState::in_memory().with_budget(ResourceBudget {
            table_elements: required,
            ..ResourceBudget::default()
        }),
    );
    embed::Embed::instantiate_async(&mut admitted, &component, &linker).await?;
    Ok(())
}

#[tokio::test]
async fn guest_table_growth_stops_at_host_policy_and_remains_usable_after_refusal() -> anyhow::Result<()> {
    let engine = engine()?;
    let module = wasmtime::Module::new(
        &engine,
        r#"(module
        (table (export "table") 1 funcref)
        (func (export "grow") (param i32) (result i32)
            ref.null func local.get 0 table.grow)
    )"#,
    )?;
    let mut store = store(
        &engine,
        HostState::denied().with_budget(ResourceBudget {
            table_elements: 4,
            ..ResourceBudget::default()
        }),
    );
    let instance = wasmtime::Instance::new_async(&mut store, &module, &[]).await?;
    let grow = instance.get_typed_func::<i32, i32>(&mut store, "grow")?;
    let table = instance.get_table(&mut store, "table").expect("guest table");
    assert_eq!(grow.call_async(&mut store, 3).await?, 1);
    assert_eq!(table.size(&store), 4);
    assert_eq!(grow.call_async(&mut store, 1).await?, -1);
    assert_eq!(table.size(&store), 4);
    assert_eq!(grow.call_async(&mut store, 0).await?, 4);
    Ok(())
}
