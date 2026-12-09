use std::net::SocketAddr;

use trogon_std::env::{ReadEnv as _, SystemEnv};
use url::Url;

use super::oauth::{OAUTH_BIND_ENV, OAUTH_CALLBACK_ENV, OAUTH_GUARD_ENV, serve_fixture_process};

#[tokio::test]
#[ignore = "spawned by the native process acceptance harness"]
async fn __trogon_native_acceptance_oauth_fixture_process() {
    let env = SystemEnv;
    if env.var(OAUTH_GUARD_ENV).as_deref() != Ok("1") {
        return;
    }
    let bind: SocketAddr = env
        .var(OAUTH_BIND_ENV)
        .expect("OAuth fixture bind")
        .parse()
        .expect("OAuth fixture bind address");
    assert!(bind.ip().is_loopback(), "the OAuth fixture must bind loopback");
    let callback =
        Url::parse(&env.var(OAUTH_CALLBACK_ENV).expect("OAuth fixture callback")).expect("OAuth fixture callback URL");
    serve_fixture_process(bind, callback).await;
}
