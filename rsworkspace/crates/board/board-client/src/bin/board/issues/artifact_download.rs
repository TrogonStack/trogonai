use anyhow::{Context, Result, ensure};
use board_client::{BoardClient, trogonai::board::v1alpha1 as api};
use clap::Args;
use serde::Serialize;
use serde_json::Value;
use std::{
    io::Write,
    path::{Path, PathBuf},
};

#[derive(Serialize)]
struct DownloadedFiles {
    files: Vec<PathBuf>,
}

#[derive(Args)]
pub(crate) struct Download {
    issue: String,
    /// Download every artifact if no numbers are specified.
    numbers: Vec<u64>,
    #[arg(long, short = 'D', conflicts_with = "output")]
    dir: Option<PathBuf>,
    /// Use - for stdout. Requires one artifact.
    #[arg(long, short = 'O')]
    output: Option<PathBuf>,
    #[arg(long)]
    version: Option<u64>,
    /// Export the original bytes of a single attachment by its media ID.
    #[arg(long)]
    media: Option<String>,
    #[arg(long, conflicts_with = "skip_existing")]
    clobber: bool,
    #[arg(long)]
    skip_existing: bool,
}

impl Download {
    pub(super) async fn run(&self, rpc: &BoardClient, board: &str) -> Result<Option<Value>> {
        ensure!(
            (self.output.is_none() && self.version.is_none() && self.media.is_none()) || self.numbers.len() == 1,
            "--output, --version and --media require one artifact number"
        );
        ensure!(
            self.version != Some(0) && !self.numbers.contains(&0),
            "artifact and version numbers begin at 1"
        );
        let mut files = Vec::new();
        if self.numbers.is_empty() {
            let mut after = 0;
            loop {
                let page = rpc
                    .list_issue_artifacts(api::ListIssueArtifactsRequest {
                        board_id: board.into(),
                        issue_id: self.issue.clone(),
                        after_number: after,
                        page_size: 30,
                        ..Default::default()
                    })
                    .await?
                    .into_owned();
                for artifact in &page.artifacts {
                    self.save(artifact, &mut files)?;
                }
                let Some(next) = page.next_after_number else {
                    break;
                };
                ensure!(next > after, "artifact list did not advance");
                after = next;
            }
        } else {
            for &number in &self.numbers {
                let artifact = if let Some(revision) = self.version {
                    rpc.get_artifact_version(api::GetArtifactVersionRequest {
                        board_id: board.into(),
                        issue_id: self.issue.clone(),
                        artifact_number: number,
                        revision,
                        ..Default::default()
                    })
                    .await?
                    .into_owned()
                } else {
                    rpc.get_issue_artifact(api::GetIssueArtifactRequest {
                        board_id: board.into(),
                        issue_id: self.issue.clone(),
                        artifact_number: number,
                        ..Default::default()
                    })
                    .await?
                    .into_owned()
                };
                if let Some(id) = &self.media {
                    let media = rpc
                        .get_artifact_media(api::GetArtifactMediaRequest {
                            board_id: board.into(),
                            issue_id: self.issue.clone(),
                            artifact_number: number,
                            revision: artifact.revision,
                            media_id: id.clone(),
                            ..Default::default()
                        })
                        .await?
                        .into_owned();
                    ensure!(
                        self.output.is_some()
                            || (Path::new(&media.name).file_name().and_then(|value| value.to_str())
                                == Some(media.name.as_str())
                                && !media.name.contains(['/', '\\', ':'])),
                        "invalid attachment filename"
                    );
                    self.write(&media.name, &media.content, &mut files)?;
                } else {
                    self.save(&artifact, &mut files)?;
                }
            }
        }
        if self.output.as_deref() == Some(Path::new("-")) {
            return Ok(None);
        }
        Ok(Some(serde_json::to_value(DownloadedFiles { files })?))
    }

    fn save(&self, artifact: &api::IssueArtifact, files: &mut Vec<PathBuf>) -> Result<()> {
        let (ext, content) = match artifact.kind.as_known() {
            Some(api::IssueArtifactKind::EmbeddedHtml) => ("html", artifact.body.clone()),
            Some(api::IssueArtifactKind::Link) => {
                let url: http::Uri = artifact.body.parse().context("invalid Internet Shortcut URL")?;
                ensure!(
                    matches!(url.scheme_str(), Some("http" | "https"))
                        && url
                            .authority()
                            .is_some_and(|a| !a.host().is_empty() && !a.as_str().contains('@'))
                        && !artifact.body.contains('\\'),
                    "expected an HTTP or HTTPS link without credentials"
                );
                ("url", format!("[InternetShortcut]\r\nURL={}\r\n", artifact.body))
            }
            _ => ("md", artifact.body.clone()),
        };
        let name: String = artifact
            .name
            .chars()
            .map(|c| {
                if c.is_alphanumeric() || ['-', '_', ' '].contains(&c) {
                    c
                } else {
                    '_'
                }
            })
            .take_while({
                let mut bytes = 0;
                move |c| {
                    bytes += c.len_utf8();
                    bytes <= 192
                }
            })
            .collect();
        let name = format!("{}-{}.{}", artifact.number, name.trim(), ext);
        self.write(&name, content.as_bytes(), files)
    }

    fn write(&self, name: &str, content: &[u8], files: &mut Vec<PathBuf>) -> Result<()> {
        if self.output.as_deref() == Some(Path::new("-")) {
            std::io::stdout().lock().write_all(content)?;
            return Ok(());
        }
        let path = self
            .output
            .clone()
            .unwrap_or_else(|| self.dir.as_deref().unwrap_or(Path::new(".")).join(name));
        let parent = path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or(Path::new("."));
        std::fs::create_dir_all(parent)?;
        let mut temp = tempfile::NamedTempFile::new_in(parent)?;
        temp.write_all(content)?;
        let result = if self.clobber {
            temp.persist(&path)
        } else {
            temp.persist_noclobber(&path)
        };
        match result {
            Ok(_) => files.push(path),
            Err(e) if self.skip_existing && e.error.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(e.error).with_context(|| format!("write {}", path.display())),
        }
        Ok(())
    }
}
