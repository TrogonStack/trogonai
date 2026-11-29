//! Share an image load among concurrent restores, then release the temporary tag.
//! Docker keeps the image content referenced by any containers created from it.
use std::collections::HashMap;
use std::sync::{Arc, Mutex, Weak};

use bollard::Docker;
use bollard::query_parameters::RemoveImageOptionsBuilder;
use tokio::sync::OnceCell;
use trogon_sandbox_contract::Digest;

#[derive(Default)]
pub(crate) struct ImageLoads(Mutex<HashMap<Digest, Weak<OnceCell<LoadedImage>>>>);

impl ImageLoads {
    pub(crate) fn acquire(&self, digest: &Digest) -> Arc<OnceCell<LoadedImage>> {
        let mut loads = self.0.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        loads.retain(|_, entry| entry.strong_count() > 0);
        if let Some(cell) = loads.get(digest).and_then(Weak::upgrade) {
            return cell;
        }
        let cell = Arc::new(OnceCell::new());
        loads.insert(digest.clone(), Arc::downgrade(&cell));
        cell
    }
}

pub(crate) struct LoadedImage {
    pub(crate) image: String,
    pub(crate) tag: Option<TemporaryTag>,
}

pub(crate) struct TemporaryTag {
    pub(crate) name: String,
    docker: Option<Docker>,
}

impl TemporaryTag {
    pub(crate) fn new(docker: Docker) -> Self {
        Self {
            name: format!("trogon-sandbox-live:{}", uuid::Uuid::new_v4()),
            docker: Some(docker),
        }
    }

    async fn remove(docker: Docker, tag: String) {
        let options = RemoveImageOptionsBuilder::new().force(true).noprune(true).build();
        match docker.remove_image(&tag, Some(options), None).await {
            Ok(_) | Err(bollard::errors::Error::DockerResponseServerError { status_code: 404, .. }) => {}
            Err(error) => tracing::warn!(%tag, %error, "could not release checkpoint image"),
        }
    }

    pub(crate) async fn release(mut self) {
        if let Some(docker) = self.docker.take() {
            // A cancelled lease must not cancel the image removal.
            let _ = tokio::spawn(Self::remove(docker, self.name.clone())).await;
        }
    }
}

impl Drop for TemporaryTag {
    fn drop(&mut self) {
        if let Some(docker) = self.docker.take()
            && let Ok(runtime) = tokio::runtime::Handle::try_current()
        {
            runtime.spawn(Self::remove(docker, self.name.clone()));
        }
    }
}
