//! Share an image load among concurrent restores and keep its temporary tag
//! until every lease restored from it has been torn down.
//!
//! Removing the tag while containers still use the image only untags it, and
//! Docker never deletes the untagged image when those containers go away. Each
//! restored lease therefore holds a [`CheckpointImage`], and the tag is removed
//! (deleting the image) only after the last holder's container is confirmed gone.
//!
//! A worker that crashes never drops its tags. Tags carry the worker's owner
//! scope, so its next run can remove them once its old containers are gone
//! without touching images that other workers on the same daemon still need.
use std::collections::HashMap;
use std::sync::{Arc, Mutex, Weak};

use bollard::Docker;
use bollard::query_parameters::{ListImagesOptionsBuilder, RemoveImageOptionsBuilder};
use tokio::sync::OnceCell;
use trogon_sandbox_contract::Digest;
use trogon_sandbox_providers::BoundedDocker;

use super::constants::{DOCKER_HUB_LIBRARY_PREFIX, TEMPORARY_REPOSITORY};

/// A restored lease's hold on the image its container was created from.
pub(crate) type CheckpointImage = Arc<OnceCell<LoadedImage>>;

#[derive(Default)]
pub(crate) struct ImageLoads {
    loads: Mutex<HashMap<Digest, Weak<OnceCell<LoadedImage>>>>,
    /// Prefix of this worker's tags. Unscoped tags are never swept.
    scope: Option<String>,
}

impl ImageLoads {
    pub(crate) fn scoped(scope: String) -> Self {
        Self {
            loads: Mutex::default(),
            scope: Some(scope),
        }
    }

    pub(crate) fn temporary_tag(&self, docker: Docker) -> TemporaryTag {
        let id = uuid::Uuid::new_v4();
        let name = match &self.scope {
            Some(scope) => format!("{TEMPORARY_REPOSITORY}:{scope}-{id}"),
            None => format!("{TEMPORARY_REPOSITORY}:{id}"),
        };
        TemporaryTag {
            name,
            docker: Some(docker),
        }
    }

    /// Removes the tags a previous run of this worker left behind. Run it only
    /// after that run's containers are gone: without `force`, Docker keeps any
    /// image a container still uses.
    pub(crate) async fn sweep(&self, docker: &Docker) -> anyhow::Result<usize> {
        let Some(scope) = &self.scope else {
            return Ok(0);
        };
        let prefix = format!("{TEMPORARY_REPOSITORY}:{scope}-");
        let filters = HashMap::from([("reference".to_owned(), vec![format!("{prefix}*")])]);
        let images = docker
            .bounded_list_images(Some(ListImagesOptionsBuilder::new().filters(&filters).build()))
            .await?;
        let mut removed = 0;
        for tag in images
            .into_iter()
            .flat_map(|image| image.repo_tags)
            .filter(|tag| has_scope_prefix(tag, &prefix))
        {
            let options = RemoveImageOptionsBuilder::new().build();
            match docker.bounded_remove_image(&tag, Some(options), None).await {
                Ok(_) => removed += 1,
                Err(bollard::errors::Error::DockerResponseServerError { status_code: 404, .. }) => {}
                Err(error) => tracing::warn!(%tag, %error, "could not remove leftover checkpoint image"),
            }
        }
        Ok(removed)
    }

    pub(crate) fn acquire(&self, digest: &Digest) -> CheckpointImage {
        let mut loads = self.loads.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        loads.retain(|_, entry| entry.strong_count() > 0);
        if let Some(cell) = loads.get(digest).and_then(Weak::upgrade) {
            return cell;
        }
        let cell = Arc::new(OnceCell::new());
        loads.insert(digest.clone(), Arc::downgrade(&cell));
        cell
    }
}

/// Docker lists a tag as it was given, while Podman's Docker API qualifies it.
/// Only that qualification is undone: the same name under any other registry or
/// repository is someone else's image, even when the engine's filter returns it.
fn has_scope_prefix(reference: &str, prefix: &str) -> bool {
    reference
        .strip_prefix(DOCKER_HUB_LIBRARY_PREFIX)
        .unwrap_or(reference)
        .starts_with(prefix)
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
    /// Without `force`, Docker deletes the image once this was its last tag
    /// and refuses while any container still uses it, leaving the tag in
    /// place and visible rather than leaving an untagged image behind.
    async fn remove(docker: Docker, tag: String) {
        let options = RemoveImageOptionsBuilder::new().build();
        match docker.bounded_remove_image(&tag, Some(options), None).await {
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

#[cfg(test)]
mod tests;
