//! A Daytona v2 named image captures the filesystem of a running sandbox.

use reqwest::Method;
use serde::{Deserialize, Serialize};

use crate::base::{valid_image_name, valid_image_reference};
use crate::safe_id::safe_id;
use crate::{DaytonaApi, DaytonaApiError, DaytonaOrganizationId, SandboxRecord, SnapshotRecord};

#[derive(Serialize)]
struct SnapshotRequest<'a> {
    name: &'a str,
}

#[derive(Deserialize)]
struct ImageOperation {
    id: String,
}

#[derive(Deserialize)]
struct Images {
    images: Vec<SnapshotRecord>,
    next_cursor: Option<String>,
}

#[derive(Deserialize)]
struct ProjectKey {
    project_id: String,
    context: KeyContext,
}

#[derive(Deserialize)]
struct KeyContext {
    org_id: String,
}

#[derive(Debug, Clone, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct DaytonaProject {
    pub(crate) organization: String,
    pub(crate) id: String,
}

fn image_id(id: &str) -> Result<(), DaytonaApiError> {
    if id.starts_with("img_") && valid_image_reference(id) {
        return Ok(());
    }
    Err(DaytonaApiError::Transport(
        "Daytona returned an invalid image id".to_owned(),
    ))
}

impl DaytonaApi {
    /// V2 fixes the project and organization at key issuance. A header cannot switch either.
    pub(crate) async fn current_project(&self) -> Result<DaytonaProject, DaytonaApiError> {
        let bytes = Self::send(self.control(Method::GET, "/api-keys/current")).await?;
        let key: ProjectKey = Self::parse(&bytes)?;
        safe_id(&key.project_id, "project id")?;
        safe_id(&key.context.org_id, "organization id")?;
        if self
            .config()
            .organization()
            .is_some_and(|org| org.as_str() != key.context.org_id)
        {
            return Err(DaytonaApiError::Transport(
                "the API key does not belong to the configured organization".to_owned(),
            ));
        }
        Ok(DaytonaProject {
            organization: key.context.org_id,
            id: key.project_id,
        })
    }

    pub async fn verify_organization(&self, organization: &DaytonaOrganizationId) -> Result<(), DaytonaApiError> {
        if self.current_project().await?.organization != organization.as_str() {
            return Err(DaytonaApiError::Transport(
                "the API key does not belong to the expected organization".to_owned(),
            ));
        }
        Ok(())
    }

    /// The sandbox, or `None` when Daytona answers 404. Any other failure stays an error.
    pub async fn find_sandbox(&self, id: &str) -> Result<Option<SandboxRecord>, DaytonaApiError> {
        match self.get_sandbox(id).await {
            Ok(record) => Ok(Some(record)),
            Err(DaytonaApiError::NotFound(_)) => Ok(None),
            Err(error) => Err(error),
        }
    }

    /// A named image for a lease or a pre-capture name check.
    pub async fn find_snapshot(&self, name_or_id: &str) -> Result<Option<SnapshotRecord>, DaytonaApiError> {
        if !valid_image_reference(name_or_id) {
            return Err(DaytonaApiError::Rejected {
                status: 400,
                message: "invalid image name".to_owned(),
            });
        }
        self.image(name_or_id, false).await
    }

    pub(crate) async fn image_by_id(&self, id: &str) -> Result<Option<SnapshotRecord>, DaytonaApiError> {
        image_id(id)?;
        self.image(id, true).await
    }

    async fn image(&self, name_or_id: &str, id_only: bool) -> Result<Option<SnapshotRecord>, DaytonaApiError> {
        let mut call = self.control(Method::GET, &format!("/images/{name_or_id}"));
        if id_only {
            call = call.query(&[("id_only", true)]);
        }
        match Self::send(call).await {
            Ok(bytes) => Self::parse(&bytes).map(Some),
            Err(DaytonaApiError::NotFound(_)) => Ok(None),
            Err(error) => Err(error),
        }
    }

    /// The image record lacks a source ID. The search index can confirm the source but lags a new capture.
    pub async fn captured_from(&self, image: &SnapshotRecord, source: &str) -> Result<bool, DaytonaApiError> {
        safe_id(source, "sandbox id")?;
        if !image.is_capture() {
            return Ok(false);
        }
        let request = self
            .control(Method::GET, "/images/search")
            .query(&[("sandbox_id", source), ("name", image.name.as_str())]);
        let page: Images = Self::parse(&Self::send(request).await?)?;
        Ok(
            matches!(page.images.as_slice(), [found] if found.id == image.id && found.name == image.name && found.is_capture())
                && page.next_cursor.as_deref().is_none_or(str::is_empty),
        )
    }

    /// The accepted operation identifies the new image, before it is ready to boot a sandbox.
    pub async fn snapshot_sandbox(&self, sandbox_id: &str, name: &str) -> Result<String, DaytonaApiError> {
        safe_id(sandbox_id, "sandbox id")?;
        if !valid_image_name(name) {
            return Err(DaytonaApiError::Rejected {
                status: 400,
                message: "invalid capture name".to_owned(),
            });
        }
        let request = self
            .control(Method::POST, &format!("/sandboxes/{sandbox_id}/images"))
            .json(&SnapshotRequest { name });
        let operation: ImageOperation = Self::parse(&Self::send(request).await?)?;
        image_id(&operation.id)?;
        Ok(operation.id)
    }

    pub async fn delete_snapshot(&self, id: &str) -> Result<(), DaytonaApiError> {
        image_id(id)?;
        let request = self
            .control(Method::DELETE, &format!("/images/{id}"))
            .query(&[("id_only", true)]);
        match Self::send(request).await {
            Ok(_) | Err(DaytonaApiError::NotFound(_)) => Ok(()),
            Err(error) => Err(error),
        }
    }
}
