//! Store only the layers the source container added to its original image. Reassemble
//! them with the local, pinned parent image so defaults and lower layers come from Docker.
//! A container restored from a checkpoint runs on a temporary rebuilt image, so its own
//! checkpoint names that image's original parent and carries every layer on top of it.
use std::fs::File;
use std::io::{Read, Seek};
use std::path::Path;

use anyhow::{Context, ensure};
use bollard::Docker;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::io::{AsyncSeekExt, AsyncWriteExt};
use tokio_util::io::ReaderStream;
use trogon_sandbox_contract::Digest;
use trogon_sandbox_providers::BoundedDocker;
use trogon_sandbox_providers::next_within_idle;

use super::images::{ImageLoads, LoadedImage};

use super::constants::{CHECKPOINT_PARENT_LABEL, FILESYSTEM_METADATA};

#[derive(Deserialize, Serialize)]
struct Filesystem {
    parent: Digest,
    /// Diff IDs of the layers above `parent`, lowest first.
    layers: Vec<Digest>,
}

/// One image history entry for a checkpoint layer.
#[derive(Serialize)]
struct History {
    created_by: &'static str,
}

fn layer_file(index: usize) -> String {
    format!("writable-{index}.tar")
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "PascalCase")]
struct Manifest {
    config: String,
    layers: Vec<String>,
    repo_tags: Option<Vec<String>>,
}

async fn load_image(docker: &Docker, image: File) -> anyhow::Result<()> {
    let stream = ReaderStream::new(tokio::fs::File::from_std(image));
    let options = bollard::query_parameters::ImportImageOptions::default();
    let mut response = std::pin::pin!(docker.import_image_stream(options, stream, None));
    while let Some(progress) = next_within_idle(&mut response, "import_image_stream", docker.timeout()).await? {
        progress?;
    }
    Ok(())
}

async fn save_image(docker: &Docker, image: &str) -> anyhow::Result<File> {
    let mut file = tokio::fs::File::from_std(tempfile::tempfile()?);
    let mut chunks = std::pin::pin!(docker.export_image(image));
    while let Some(chunk) = next_within_idle(&mut chunks, "export_image", docker.timeout()).await? {
        file.write_all(&chunk?).await?;
    }
    file.rewind().await?;
    Ok(file.into_std().await)
}

fn visit<T>(file: &mut File, name: &str, read: impl FnOnce(&mut dyn Read) -> anyhow::Result<T>) -> anyhow::Result<T> {
    file.rewind()?;
    for entry in tar::Archive::new(file).entries_with_seek()? {
        let mut entry = entry?;
        if entry.path()?.as_ref() == Path::new(name) {
            ensure!(
                entry.header().entry_type().is_file(),
                "expected a regular Docker archive member"
            );
            return read(&mut entry);
        }
    }
    anyhow::bail!("missing Docker image archive member {name}")
}

fn manifest(file: &mut File) -> anyhow::Result<Manifest> {
    let [manifest]: [Manifest; 1] = visit(file, "manifest.json", |r| Ok(serde_json::from_reader(r)?))?;
    Ok(manifest)
}

/// The image a checkpoint of a container running `image` must name as its parent.
pub(crate) async fn checkpoint_parent(docker: &Docker, image: &str) -> anyhow::Result<Digest> {
    let inspected = docker.bounded_inspect_image(image).await?;
    let rebuilt_from = inspected
        .config
        .and_then(|config| config.labels)
        .and_then(|mut labels| labels.remove(CHECKPOINT_PARENT_LABEL));
    let id = match rebuilt_from {
        Some(parent) => docker.bounded_inspect_image(&parent).await?.id,
        None => inspected.id,
    };
    Ok(Digest::new(id.context("source image ID")?)?)
}

pub(crate) async fn capture(docker: &Docker, parent: Digest, commit: &str, dir: &Path) -> anyhow::Result<()> {
    let original = docker
        .bounded_inspect_image(parent.as_str())
        .await?
        .root_fs
        .and_then(|fs| fs.layers)
        .context("parent layers")?;
    let committed = docker
        .bounded_inspect_image(commit)
        .await?
        .root_fs
        .and_then(|fs| fs.layers)
        .context("committed layers")?;
    let delta = committed
        .strip_prefix(original.as_slice())
        .context("committed layer chain does not extend the source image")?;
    let layers = delta.iter().cloned().map(Digest::new).collect::<Result<Vec<_>, _>>()?;
    if !layers.is_empty() {
        let mut image = save_image(docker, commit).await?;
        let dir = dir.to_owned();
        let count = layers.len();
        tokio::task::spawn_blocking(move || {
            let archived = manifest(&mut image)?.layers;
            let start = archived
                .len()
                .checked_sub(count)
                .context("commit archive lists fewer layers than its image")?;
            for (index, layer) in archived[start..].iter().enumerate() {
                visit(&mut image, layer, |r| {
                    std::io::copy(r, &mut File::create_new(dir.join(layer_file(index)))?)?;
                    Ok(())
                })?;
            }
            anyhow::Ok(())
        })
        .await??;
    }
    std::fs::write(
        dir.join(FILESYSTEM_METADATA),
        serde_json::to_vec(&Filesystem { parent, layers })?,
    )?;
    Ok(())
}

fn append(builder: &mut tar::Builder<File>, name: &str, size: u64, contents: impl Read) -> anyhow::Result<()> {
    let mut header = tar::Header::new_gnu();
    header.set_size(size);
    header.set_mode(0o600);
    builder.append_data(&mut header, name, contents)?;
    Ok(())
}

fn rebuild(mut base: File, dir: &Path, fs: &Filesystem, tag: String) -> anyhow::Result<File> {
    let mut image = manifest(&mut base)?;
    let mut config: Value = visit(&mut base, &image.config, |r| Ok(serde_json::from_reader(r)?))?;
    config["rootfs"]["diff_ids"]
        .as_array_mut()
        .context("invalid parent diff_ids")?
        .extend(fs.layers.iter().map(|digest| Value::String(digest.as_str().to_owned())));
    if let Some(history) = config["history"].as_array_mut() {
        let entry = serde_json::to_value(History {
            created_by: "TrogonAI live checkpoint",
        })?;
        history.extend(fs.layers.iter().map(|_| entry.clone()));
    }
    let labels = &mut config["config"]["Labels"];
    if !labels.is_object() {
        *labels = Value::Object(serde_json::Map::new());
    }
    labels[CHECKPOINT_PARENT_LABEL] = Value::String(fs.parent.as_str().to_owned());
    let mut builder = tar::Builder::new(tempfile::tempfile()?);
    // Copy only the layers listed by the trusted local base. Names in the incoming
    // checkpoint never become paths or image tags in the daemon's load archive.
    base.rewind()?;
    for entry in tar::Archive::new(&mut base).entries_with_seek()? {
        let entry = entry?;
        let name = entry.path()?.into_owned();
        if image.layers.iter().any(|layer| Path::new(layer) == name) {
            let header = entry.header().clone();
            builder.append(&header, entry)?;
        }
    }
    let config = serde_json::to_vec(&config)?;
    image.config = "checkpoint-config.json".into();
    append(&mut builder, &image.config, config.len() as u64, config.as_slice())?;
    for index in 0..fs.layers.len() {
        let name = layer_file(index);
        let delta = File::open(dir.join(&name))?;
        append(&mut builder, &name, delta.metadata()?.len(), delta)?;
        image.layers.push(name);
    }
    image.repo_tags = Some(vec![tag]);
    let manifest = serde_json::to_vec(&[image])?;
    append(
        &mut builder,
        "manifest.json",
        manifest.len() as u64,
        manifest.as_slice(),
    )?;
    let mut result = builder.into_inner()?;
    result.rewind()?;
    Ok(result)
}

pub(crate) async fn restore(
    docker: &Docker,
    dir: &Path,
    parent: &str,
    loads: &ImageLoads,
    cell: &tokio::sync::OnceCell<LoadedImage>,
) -> anyhow::Result<String> {
    let fs: Filesystem = serde_json::from_reader(File::open(dir.join(FILESYSTEM_METADATA))?)?;
    let base = docker
        .bounded_inspect_image(parent)
        .await?
        .id
        .context("parent image ID")?;
    ensure!(base == fs.parent.as_str(), "checkpoint parent image has changed");
    let loaded = cell
        .get_or_try_init(|| async {
            if fs.layers.is_empty() {
                return anyhow::Ok(LoadedImage { image: base, tag: None });
            }
            let archive = save_image(docker, &base).await?;
            let tag = loads.temporary_tag(docker.clone());
            let name = tag.name.clone();
            let dir = dir.to_owned();
            let image = tokio::task::spawn_blocking(move || rebuild(archive, &dir, &fs, name)).await??;
            load_image(docker, image).await?;
            let image = docker
                .bounded_inspect_image(&tag.name)
                .await?
                .id
                .context("loaded checkpoint image ID")?;
            Ok(LoadedImage { image, tag: Some(tag) })
        })
        .await?;
    Ok(loaded.image.clone())
}

#[cfg(test)]
mod tests;
