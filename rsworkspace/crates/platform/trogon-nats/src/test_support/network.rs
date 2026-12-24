//! Test networks created outside testcontainers, so they carry the process lifeline label.
//!
//! testcontainers creates a requested network itself and removes it when the last container that owns it drops. A
//! killed test process never drops it, so on a shared host orphaned cluster networks hold the daemon's address
//! pools. Creating the network here with [`TEST_LIFELINE_LABEL`] lets [`super::lifeline::reclaim`] remove it once
//! the lifeline that made it has ended.

use std::collections::HashMap;
use std::future::Future;
use std::sync::{Arc, Mutex, OnceLock, Weak};

use testcontainers_modules::testcontainers::{
    TestcontainersError,
    bollard::{
        Docker, errors::Error as BollardError, models::NetworkCreateRequest,
        query_parameters::ListContainersOptionsBuilder,
    },
    core::client::{ClientError, docker_client_instance},
};
use trogon_std::docker::TEST_LIFELINE_LABEL;

use super::lifeline::process_lifeline;

type Registry = Mutex<HashMap<String, Weak<TestNetwork>>>;

fn networks() -> &'static Registry {
    static NETWORKS: OnceLock<Registry> = OnceLock::new();
    NETWORKS.get_or_init(|| Mutex::new(HashMap::new()))
}

/// Serializes creating a network with another task in this process, so two starts on the same name share one
/// handle instead of both trying to create it.
fn creating() -> &'static tokio::sync::Mutex<()> {
    static CREATING: OnceLock<tokio::sync::Mutex<()>> = OnceLock::new();
    CREATING.get_or_init(|| tokio::sync::Mutex::new(()))
}

/// A network this process created for its test containers. The last handle drops it, after the containers on it.
pub(super) struct TestNetwork {
    name: String,
}

/// Creates `name` with this process's lifeline label unless it already exists, and returns the shared handle when
/// this process created it. A network that was already there is someone else's and is neither labelled nor removed.
pub(super) async fn ensure(name: &str) -> Result<Option<Arc<TestNetwork>>, TestcontainersError> {
    let lifeline = process_lifeline().await.to_owned();
    if let Some(network) = networks().lock().unwrap().get(name).and_then(Weak::upgrade) {
        return Ok(Some(network));
    }
    let _creating = creating().lock().await;
    if let Some(network) = networks().lock().unwrap().get(name).and_then(Weak::upgrade) {
        return Ok(Some(network));
    }
    let docker = docker_client_instance().await.map_err(TestcontainersError::Client)?;
    match docker.inspect_network(name, None).await {
        Ok(_) => return Ok(None),
        Err(BollardError::DockerResponseServerError { status_code: 404, .. }) => {}
        Err(error) => return Err(TestcontainersError::Client(ClientError::InspectNetwork(error))),
    }
    let request = NetworkCreateRequest {
        name: name.to_owned(),
        labels: Some(HashMap::from([(TEST_LIFELINE_LABEL.to_owned(), lifeline)])),
        ..Default::default()
    };
    match docker.create_network(request).await {
        Ok(_) => {
            let network = Arc::new(TestNetwork { name: name.to_owned() });
            networks()
                .lock()
                .unwrap()
                .insert(name.to_owned(), Arc::downgrade(&network));
            Ok(Some(network))
        }
        Err(BollardError::DockerResponseServerError { status_code: 409, .. }) => Ok(None),
        Err(BollardError::DockerResponseServerError { message, .. }) if message.contains("already exists") => Ok(None),
        Err(error) => Err(TestcontainersError::Client(ClientError::CreateNetwork(error))),
    }
}

impl Drop for TestNetwork {
    fn drop(&mut self) {
        let name = self.name.clone();
        run_blocking(async move {
            match docker_client_instance().await {
                Ok(docker) => {
                    if let Err(error) = remove_if_unused(&docker, &name).await {
                        eprintln!("failed to remove test network {name}: {error}");
                    }
                }
                Err(error) => eprintln!("cannot connect to remove test network {name}: {error}"),
            }
            let mut registry = networks().lock().unwrap();
            if registry.get(&name).is_some_and(|network| network.strong_count() == 0) {
                registry.remove(&name);
            }
        });
    }
}

/// Removes `network` unless a container is still on it. Another start may have joined it, and Docker removes a
/// network from under a container that has not started yet.
pub(super) async fn remove_if_unused(docker: &Docker, network: &str) -> Result<(), BollardError> {
    if !containers_where(docker, "network", network).await?.is_empty() {
        return Ok(());
    }
    match docker.remove_network(network).await {
        // testcontainers or another process may have removed it already.
        Err(BollardError::DockerResponseServerError { status_code: 404, .. }) => Ok(()),
        removed => removed,
    }
}

/// The ids of every container matching one list filter, running or not.
pub(super) async fn containers_where(docker: &Docker, filter: &str, value: &str) -> Result<Vec<String>, BollardError> {
    let filters = HashMap::from([(filter, vec![value.to_owned()])]);
    let list = ListContainersOptionsBuilder::new().all(true).filters(&filters).build();
    let containers = docker.list_containers(Some(list)).await?;
    Ok(containers.into_iter().filter_map(|container| container.id).collect())
}

fn run_blocking(future: impl Future<Output = ()> + Send + 'static) {
    if let Ok(handle) = tokio::runtime::Handle::try_current()
        && matches!(handle.runtime_flavor(), tokio::runtime::RuntimeFlavor::MultiThread)
    {
        tokio::task::block_in_place(|| handle.block_on(future));
        return;
    }
    let _ = std::thread::spawn(
        move || match tokio::runtime::Builder::new_current_thread().enable_all().build() {
            Ok(runtime) => runtime.block_on(future),
            Err(error) => eprintln!("cannot start a runtime to remove a test network: {error}"),
        },
    )
    .join();
}
