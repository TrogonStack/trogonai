use std::sync::atomic::{AtomicBool, Ordering};

use futures_executor::block_on;
use trogonai_harness_host::memory::{FixedClock, FixedTimer};

use super::*;
use crate::contract::McpTransport;
use crate::server_runtime::catalog::McpServerConfig;
use crate::server_runtime::server::McpServer;

fn server(connecting: bool) -> McpServer {
    let mut server = McpServer::configured(McpServerConfig {
        name: "starting".to_owned(),
        transport: McpTransport::Http,
        ..McpServerConfig::default()
    });
    server.connecting = connecting;
    server
}

#[test]
fn feature_startup_waits_honor_the_caller_deadline_and_cancellation() {
    let timer = FixedTimer::on(FixedClock::new());
    let cancel = AtomicBool::new(false);
    let started = 100;

    assert!(matches!(
        block_on(await_feature_server(
            &server(true),
            false,
            OperationControl::until(10, None),
            &timer,
            started
        )),
        Err(FeatureStartupError::TimedOut)
    ));

    cancel.store(true, Ordering::Release);
    let control = OperationControl::until(1_000, Some(&cancel));
    assert!(matches!(
        block_on(await_feature_server(&server(true), false, control, &timer, started)),
        Err(FeatureStartupError::Cancelled)
    ));

    cancel.store(false, Ordering::Release);
    let control = OperationControl::until(1_000, None);
    block_on(await_feature_server(&server(false), false, control, &timer, started))
        .expect("a published server needs no wait");
}
