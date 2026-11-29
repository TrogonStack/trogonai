//! Share an image load among concurrent restores and keep its temporary tag
//! until every lease restored from it has been torn down.
//!
//! Removing the tag while containers still use the image only untags it, and
//! Docker never deletes the untagged image when those containers go away. Each
//! restored lease therefore holds a [`CheckpointImage`], and the tag is removed
//! (deleting the image) only after the last holder's container is confirmed gone.
use std::collections::HashMap;
use std::sync::{Arc, Mutex, Weak};

use bollard::Docker;
use bollard::query_parameters::RemoveImageOptionsBuilder;
use tokio::sync::OnceCell;
use trogon_sandbox_contract::Digest;

/// A restored lease's hold on the image its container was created from.
pub(crate) type CheckpointImage = Arc<OnceCell<LoadedImage>>;

#[derive(Default)]
pub(crate) struct ImageLoads(Mutex<HashMap<Digest, Weak<OnceCell<LoadedImage>>>>);

impl ImageLoads {
    pub(crate) fn acquire(&self, digest: &Digest) -> CheckpointImage {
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

    /// Without `force`, Docker deletes the image once this was its last tag
    /// and refuses while any container still uses it, leaving the tag in
    /// place and visible rather than leaving an untagged image behind.
    async fn remove(docker: Docker, tag: String) {
        let options = RemoveImageOptionsBuilder::new().build();
        match docker.remove_image(&tag, Some(options), None).await {
            Ok(_) | Err(bollard::errors::Error::DockerResponseServerError { status_code: 404, .. }) => {}
            Err(error) => tracing::warn!(%tag, %error, "could not remove checkpoint image"),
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
