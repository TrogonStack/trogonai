mod exec;
#[cfg(all(test, unix))]
mod tests;

use std::path::PathBuf;
use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;

use serde::Deserialize;
use tokio::io::AsyncReadExt;
use tokio::process::Command;
use tokio::time::timeout;

const CONTROL_TIMEOUT: Duration = Duration::from_secs(25);
const READY_TIMEOUT: Duration = Duration::from_secs(90);
const MAX_REPLY: u64 = 64 * 1024;

#[derive(Clone, Debug, thiserror::Error)]
pub(crate) enum VxError {
    #[error("could not start vx")]
    Spawn,
    #[error("vx failed with exit status {0}")]
    Failed(i32),
    #[error("vx did not confirm the operation")]
    Unconfirmed,
    #[error("vx exceeded the operation deadline")]
    Deadline,
}

impl VxError {
    pub(crate) fn definitely_refused_create(&self) -> bool {
        matches!(self, Self::Spawn | Self::Failed(2..=6))
    }
}

#[derive(Clone)]
pub(crate) struct Vx {
    path: PathBuf,
    api: String,
    key: Arc<str>,
}

#[derive(Deserialize)]
struct Created {
    id: String,
}

fn checked_id<'a>(id: &'a str, prefix: &str) -> Result<&'a str, VxError> {
    id.strip_prefix(prefix)
        .filter(|suffix| (1..=64).contains(&suffix.len()) && suffix.bytes().all(|byte| byte.is_ascii_hexdigit()))
        .map(|_| id)
        .ok_or(VxError::Unconfirmed)
}

impl Vx {
    pub(crate) fn new(path: PathBuf, api: String, key: String) -> anyhow::Result<Self> {
        anyhow::ensure!(path.is_absolute() && path.is_file(), "vx must be an absolute file path");
        let endpoint = url::Url::parse(&api).map_err(|_| anyhow::anyhow!("invalid Virtax endpoint"))?;
        anyhow::ensure!(
            endpoint.domain().is_some_and(|domain| {
                api.strip_suffix('/').unwrap_or(&api) == format!("https://{domain}")
                    && domain.len() <= 253
                    && domain.trim_end_matches('.').split('.').all(|label| {
                        (1..=63).contains(&label.len())
                            && !label.starts_with('-')
                            && !label.ends_with('-')
                            && label.bytes().all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
                    })
            }),
            "VIRTAX_API must be https:// followed by a DNS name"
        );
        anyhow::ensure!(!key.trim().is_empty(), "VIRTAX_API_KEY is required");
        Ok(Self {
            path,
            api,
            key: key.into(),
        })
    }

    fn command(&self) -> Command {
        let mut command = Command::new(&self.path);
        command
            .env_clear()
            .env("VIRTAX_API", &self.api)
            .env("VIRTAX_API_KEY", self.key.as_ref())
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .kill_on_drop(true);
        command
    }

    async fn control(&self, args: &[&str], limit: Duration) -> Result<Vec<u8>, VxError> {
        let mut child = self
            .command()
            .args(args)
            .arg("--json")
            .spawn()
            .map_err(|_| VxError::Spawn)?;
        timeout(limit, async {
            let mut reply = Vec::new();
            let mut reader = child.stdout.take().ok_or(VxError::Unconfirmed)?.take(MAX_REPLY + 1);
            let (count, status) =
                tokio::try_join!(reader.read_to_end(&mut reply), child.wait()).map_err(|_| VxError::Unconfirmed)?;
            if count as u64 > MAX_REPLY {
                return Err(VxError::Unconfirmed);
            }
            match status.code() {
                Some(0) => Ok(reply),
                Some(code) => Err(VxError::Failed(code)),
                None => Err(VxError::Unconfirmed),
            }
        })
        .await
        .map_err(|_| VxError::Deadline)?
    }

    async fn create(&self, args: &[&str], prefix: &str) -> Result<String, VxError> {
        let bytes = self.control(args, CONTROL_TIMEOUT).await?;
        let created: Created = serde_json::from_slice(&bytes).map_err(|_| VxError::Unconfirmed)?;
        checked_id(&created.id, prefix)?;
        Ok(created.id)
    }

    pub(crate) async fn create_disk(&self, image: &str, attempt: &str) -> Result<String, VxError> {
        self.create(
            &[
                "disk",
                "from-image",
                image,
                "--label",
                &format!("trogon-attempt={attempt}"),
            ],
            "dsk_",
        )
        .await
    }

    pub(crate) async fn wait_disk(&self, disk: &str) -> Result<(), VxError> {
        self.control(&["disk", "wait", checked_id(disk, "dsk_")?], READY_TIMEOUT)
            .await?;
        Ok(())
    }

    pub(crate) async fn create_machine(
        &self,
        disk: &str,
        attempt: &str,
        cpus: u32,
        memory_mib: u32,
    ) -> Result<String, VxError> {
        self.create(
            &[
                "machine",
                "create",
                checked_id(disk, "dsk_")?,
                "--cpus",
                &cpus.to_string(),
                "--memory",
                &format!("{memory_mib}MiB"),
                "--label",
                &format!("trogon-attempt={attempt}"),
            ],
            "mch_",
        )
        .await
    }

    pub(crate) async fn wait_machine(&self, machine: &str) -> Result<(), VxError> {
        self.control(
            &["machine", "wait", checked_id(machine, "mch_")?, "running"],
            READY_TIMEOUT,
        )
        .await?;
        Ok(())
    }

    pub(crate) async fn verify_absence(&self, attempt: &str, disk: Option<&str>) -> Result<(), VxError> {
        let label = format!("trogon-attempt={attempt}");
        for (kind, field) in [("machine", "machines"), ("disk", "disks")] {
            let bytes = self
                .control(&[kind, "list", "--label", &label], CONTROL_TIMEOUT)
                .await?;
            let response: serde_json::Value = serde_json::from_slice(&bytes).map_err(|_| VxError::Unconfirmed)?;
            if !response[field].as_array().is_some_and(Vec::is_empty) {
                return Err(VxError::Unconfirmed);
            }
        }
        if let Some(id) = disk {
            let result = self
                .control(&["disk", "get", checked_id(id, "dsk_")?], CONTROL_TIMEOUT)
                .await;
            if !matches!(result, Err(VxError::Failed(3))) {
                return Err(VxError::Unconfirmed);
            }
        }
        Ok(())
    }

    async fn remove(&self, resource: &str, id: &str) -> Result<(), VxError> {
        match self.control(&[resource, "remove", id], CONTROL_TIMEOUT).await {
            Ok(_) | Err(VxError::Failed(3)) => Ok(()),
            Err(error) => Err(error),
        }
    }

    pub(crate) async fn remove_machine(&self, machine: &str) -> Result<(), VxError> {
        let id = checked_id(machine, "mch_")?;
        // A retry may find the machine already stopped. Only remove can confirm absence.
        match self
            .control(&["machine", "stop", id, "--force", "--wait"], CONTROL_TIMEOUT)
            .await
        {
            Ok(_) | Err(VxError::Failed(3 | 4)) => self.remove("machine", id).await,
            Err(error) => Err(error),
        }
    }

    pub(crate) async fn remove_disk(&self, disk: &str) -> Result<(), VxError> {
        self.remove("disk", checked_id(disk, "dsk_")?).await
    }
}
