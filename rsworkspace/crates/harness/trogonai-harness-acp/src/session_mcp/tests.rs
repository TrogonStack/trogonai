use futures_executor::block_on;

use trogonai_harness_mcp::contract::ServerConfig;
use trogonai_harness_mcp::server_runtime::server::McpServer;

use super::*;

fn runtime_with(names: &[&str]) -> McpRuntime {
    let mut runtime = McpRuntime::new(Capabilities::default());
    runtime.servers = names
        .iter()
        .map(|name| {
            McpServer::configured(ServerConfig {
                name: (*name).to_owned(),
                ..ServerConfig::default()
            })
        })
        .collect();
    runtime
}

#[test]
fn a_session_that_opened_nothing_answers_without_a_runtime() {
    let mcp = SessionMcp::empty();

    assert!(!mcp.is_live());
    assert_eq!(mcp.facts().at.generation, 0);
    assert!(mcp.facts().catalog.is_none());
    assert!(block_on(mcp.lock()).live().is_none());
}

#[test]
fn a_clone_is_a_handle_on_the_same_mcp() {
    let mcp = SessionMcp::empty();
    let handle = mcp.clone();

    assert!(mcp.is_same(&handle));
    assert!(!mcp.is_same(&SessionMcp::empty()));
}

#[test]
fn installing_a_runtime_publishes_its_catalogs_to_a_reader_that_cannot_wait() {
    let mcp = SessionMcp::empty();
    let runtime = runtime_with(&["docs"]);
    let generation = runtime.generation().get();

    let previous = block_on(mcp.install(Some(LiveMcp::unwatched(runtime))));

    assert!(previous.is_none());
    assert!(mcp.is_live());
    assert_eq!(mcp.facts().at.generation, generation);
    let facts = mcp.facts();
    let catalog = facts.catalog.as_ref().expect("a live runtime has catalogs");
    assert_eq!(catalog.servers().len(), 1);
}

#[test]
fn installing_a_runtime_publishes_the_elicitation_modes_it_was_opened_with() {
    let mcp = SessionMcp::empty();
    let runtime = McpRuntime::new(Capabilities { form: true, url: true });

    block_on(mcp.install(Some(LiveMcp::unwatched(runtime))));

    assert_eq!(
        mcp.facts().at.elicitation,
        Capabilities { form: true, url: true },
        "a reader that cannot wait still has to see the modes discovery opened with"
    );
}

#[test]
fn a_lease_gives_the_servers_back_before_the_facts_are_rebuilt() {
    let mcp = SessionMcp::empty();
    block_on(mcp.install(Some(LiveMcp::unwatched(runtime_with(&["docs", "wiki"])))));

    block_on(async {
        let mut guard = mcp.lock().await;
        let mut watched = guard.watched().expect("the session has a runtime");
        assert_eq!(watched.len(), 2);
        watched[0].server.config.name = "renamed".to_owned();
    });

    let facts = mcp.facts();
    let catalog = facts.catalog.as_ref().expect("a live runtime has catalogs");
    assert_eq!(catalog.servers().len(), 2);
    assert_eq!(catalog.servers()[0].identity.name, "renamed");
}

#[test]
fn retirement_is_signalled_without_waiting_on_the_call_holding_the_runtime() {
    let mcp = SessionMcp::empty();
    block_on(mcp.install(Some(LiveMcp::unwatched(runtime_with(&[])))));
    let retiring = mcp
        .facts()
        .retiring
        .clone()
        .expect("a live runtime has a retirement flag");

    assert!(!retiring.load(Ordering::Acquire));
    mcp.signal_retiring();
    assert!(retiring.load(Ordering::Acquire));
}

#[test]
fn taking_the_runtime_leaves_the_session_answering_as_it_did_before_it_opened_one() {
    let mcp = SessionMcp::empty();
    block_on(mcp.install(Some(LiveMcp::unwatched(runtime_with(&["docs"])))));

    block_on(async {
        let mut guard = mcp.lock().await;
        let live = guard.take().expect("the session has a runtime");
        assert_eq!(live.runtime.servers.len(), 1);
    });

    assert!(!mcp.is_live());
    assert!(mcp.facts().catalog.is_none());
    assert_eq!(mcp.facts().at.generation, 0);
}

#[test]
fn discovery_subscriptions_stay_aligned_through_catalog_reads_and_retirement() {
    let mcp = SessionMcp::empty();
    let runtime = runtime_with(&["docs", "wiki"]);
    let subscriptions = vec![None, None];

    block_on(mcp.install(Some(LiveMcp::new(runtime, subscriptions))));
    assert!(mcp.is_live());
    {
        let facts = mcp.facts();
        let catalog = facts.catalog.as_ref().expect("installed catalogs");
        assert_eq!(catalog.servers().len(), 2);
        assert_eq!(catalog.servers()[0].identity.name, "docs");
        assert_eq!(catalog.servers()[1].identity.name, "wiki");
    }

    block_on(async {
        let mut guard = mcp.lock().await;
        let watched = guard.watched().expect("the session has a runtime");
        assert_eq!(watched.len(), 2);
        assert_eq!(watched[0].server.config.name, "docs");
        assert_eq!(watched[1].server.config.name, "wiki");
        assert!(watched[0].subscription.is_none());
        assert!(watched[1].subscription.is_none());
    });

    mcp.signal_retiring();
    assert!(
        mcp.facts()
            .retiring
            .as_ref()
            .expect("a live runtime caches retirement")
            .load(Ordering::Acquire)
    );

    block_on(async {
        let mut guard = mcp.lock().await;
        let live = guard.take().expect("the session still has a runtime");
        assert_eq!(live.runtime.servers.len(), 2);
        assert_eq!(live.subscriptions.len(), 2);
    });

    assert!(!mcp.is_live());
    assert!(mcp.facts().catalog.is_none());
}
