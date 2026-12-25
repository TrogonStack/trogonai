//! A real OpenBao for tests that must prove an adapter against the server, not
//! a script. The container is a dev-mode server tied to the test process
//! (ADR 0010), so it goes away however the run ends.

// A test fixture: a container that fails to start fails the test.
#![allow(clippy::expect_used)]

use testcontainers_modules::testcontainers::{
    ContainerAsync, GenericImage, ImageExt,
    core::{IntoContainerPort, WaitFor},
};
use trogon_nats::test_support::{published_port, start_tied};

use crate::constants::{LIVE_OPENBAO_DEV_ROOT_TOKEN, LIVE_OPENBAO_IMAGE, LIVE_OPENBAO_IMAGE_TAG, LIVE_OPENBAO_PORT};
use crate::{OpenBaoSecretStore, OpenBaoTransport};

/// A running dev-mode OpenBao with the default `secret/` KV v2 mount.
pub struct LiveOpenBao {
    _container: ContainerAsync<GenericImage>,
    address: String,
}

impl LiveOpenBao {
    /// Starts the container and waits until it answers.
    pub async fn start() -> Self {
        let container = start_tied(|| {
            GenericImage::new(LIVE_OPENBAO_IMAGE, LIVE_OPENBAO_IMAGE_TAG)
                .with_wait_for(WaitFor::message_on_stdout(
                    "Development mode should NOT be used in production",
                ))
                .with_exposed_port(LIVE_OPENBAO_PORT.tcp())
                .with_cmd(vec![
                    "server".to_string(),
                    "-dev".to_string(),
                    format!("-dev-root-token-id={LIVE_OPENBAO_DEV_ROOT_TOKEN}"),
                    "-dev-listen-address=0.0.0.0:8200".to_string(),
                ])
        })
        .await
        .expect("start OpenBao testcontainer");
        let host = container.get_host().await.expect("get OpenBao testcontainer host");
        let port = published_port(&container, LIVE_OPENBAO_PORT).await;
        Self {
            _container: container,
            address: format!("http://{host}:{port}"),
        }
    }

    /// The `http://host:port` address the container is published on.
    pub fn address(&self) -> &str {
        &self.address
    }

    /// The root token of the throwaway dev server.
    pub fn root_token(&self) -> &'static str {
        LIVE_OPENBAO_DEV_ROOT_TOKEN
    }

    /// A store over the container, authenticated as the dev root.
    pub fn store(&self) -> OpenBaoSecretStore {
        OpenBaoSecretStore::new(
            &self.address,
            LIVE_OPENBAO_DEV_ROOT_TOKEN,
            OpenBaoTransport::PlaintextAllowed,
        )
        .expect("build the OpenBao store")
    }
}
