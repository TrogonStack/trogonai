//! Export one retained Wasm run without dispatching workflow requests.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use anyhow::{anyhow, ensure, Result};
use base64::{
    engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD},
    Engine,
};
use clap::Args as ClapArgs;
use serde::{Deserialize, Serialize};

use durable_nats::constants::{KV_BUCKET, TAG_BRANCH, TAG_ORIGIN, TAG_PARENT};
use durable_nats::journal::{ERROR_HEADER, TAG_FN, TAG_VERSION};
use durable_nats::protocol::Value;
use durable_nats::state_blob::{load_at_key, BlobKv, NatsBlobKv};
use durable_nats::store::{resolve_origin_key_bounded, OriginState, PayloadLimit, StoredPromise};

const MODULE: &str = "workflow:module";
const WAIT: &str = "workflow:wasm-wait";
const FLUSH: &str = "durable-nats:flush";

#[derive(ClapArgs, Debug)]
#[command(about = "Capture a retained Wasm run from read-only JetStream KV for offline replay")]
pub struct Args {
    /// NATS server URL
    #[arg(long, default_value = "nats://127.0.0.1:4222")]
    nats_url: String,

    /// Origin that owns the run
    #[arg(long)]
    origin: String,

    /// Wasm root promise ID
    #[arg(long)]
    run: String,

    /// Export sealed values for offline authentication. Requires an entirely protected run.
    #[arg(long)]
    include_protected: bool,

    /// New private JSON file, including workflow inputs and results
    #[arg(long)]
    output: PathBuf,
}

#[derive(Serialize)]
struct Capture<'a> {
    version: u8,
    origin: &'a str,
    revision: u64,
    root: &'a StoredPromise,
    children: Vec<&'a StoredPromise>,
    references: Vec<&'a StoredPromise>,
}

#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum WaitKind {
    AwaitChild,
    External,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Wait {
    kind: WaitKind,
    target: String,
    sequence: u32,
}

pub async fn run(args: Args) -> Result<()> {
    ensure!(
        !args.origin.is_empty() && !args.run.is_empty(),
        "origin and run are required"
    );
    let nc = async_nats::connect(&args.nats_url)
        .await
        .map_err(|_| anyhow!("cannot connect to NATS"))?;
    durable_nats::server::validate_broker_version(&nc)?;
    let limit = PayloadLimit::from_max_payload(nc.server_info().max_payload);
    let kv = async_nats::jetstream::new(nc)
        .get_key_value(KV_BUCKET)
        .await
        .map_err(|_| anyhow!("cannot open retained state for reading"))?;
    let bytes = snapshot(
        &NatsBlobKv { kv: &kv },
        &args.origin,
        &args.run,
        limit,
        args.include_protected,
    )
    .await?;
    write_private(&args.output, &bytes)
}

async fn snapshot(
    io: &(impl BlobKv + Sync),
    origin: &str,
    run: &str,
    limit: PayloadLimit,
    include_protected: bool,
) -> Result<Vec<u8>> {
    let key = resolve_origin_key_bounded(io, origin, limit)
        .await
        .map_err(|_| anyhow!("cannot identify a unique origin head"))?;
    let (mut state, revision) = load_at_key(io, &key, Some(origin), limit)
        .await
        .map_err(|_| anyhow!("cannot read a consistent origin snapshot"))?
        .ok_or_else(|| anyhow!("origin not found"))?;
    durable_nats::archive::restore(io, &mut state, run).await?;
    restore_wait_targets(io, &mut state, run).await?;
    let capture = project(&state, run, revision, include_protected)?;
    let bytes = serde_json::to_vec(&capture)?;

    // Revalidate after projection, including for unchunked records and legacy origin keys.
    let current_key = resolve_origin_key_bounded(io, origin, limit)
        .await
        .map_err(|_| anyhow!("cannot revalidate origin identity"))?;
    let current = io
        .authoritative_entry_bounded(&key, limit)
        .await
        .map_err(|_| anyhow!("cannot revalidate origin revision"))?;
    ensure!(
        current_key == key
            && current.is_some_and(|entry| !entry.deleted && entry.revision == revision),
        "origin changed during capture, retry"
    );
    Ok(bytes)
}

async fn restore_wait_targets<IO: BlobKv + Sync>(
    io: &IO,
    state: &mut OriginState,
    run: &str,
) -> Result<()> {
    let prefix = format!("{run}/");
    let targets: Vec<String> = state
        .promises
        .values()
        .filter(|promise| {
            promise.id.strip_prefix(&prefix).is_some_and(|suffix| {
                !suffix.is_empty() && suffix.bytes().all(|byte| byte.is_ascii_digit())
            })
        })
        .filter_map(|promise| {
            let raw = promise.param.headers.as_ref()?.get(WAIT)?;
            let wait = serde_json::from_str::<Wait>(raw).ok()?;
            (!wait.target.is_empty() && wait.target != run).then_some(wait.target)
        })
        .collect();
    for target in targets {
        if !state.promises.contains_key(&target) {
            durable_nats::archive::restore_any(io, state, &target).await?;
        }
    }
    Ok(())
}

fn project<'a>(
    state: &'a OriginState,
    run: &str,
    revision: u64,
    include_protected: bool,
) -> Result<Capture<'a>> {
    let root = state
        .promises
        .get(run)
        .ok_or_else(|| anyhow!("run not found"))?;
    ensure!(
        root.id == run
            && revision > 0
            && root.tags.get(TAG_FN).is_some_and(|name| !name.is_empty()),
        "invalid retained run"
    );
    ensure!(
        root.tags
            .get(MODULE)
            .and_then(|pin| pin.strip_prefix("sha256:"))
            .is_some_and(|digest| {
                digest.len() == 64
                    && digest
                        .bytes()
                        .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
            }),
        "missing or invalid Wasm module pin"
    );

    let prefix = format!("{run}/");
    let mut children = BTreeMap::new();
    let mut references = BTreeMap::new();
    for (id, promise) in &state.promises {
        let Some(suffix) = id.strip_prefix(&prefix) else {
            continue;
        };
        if let Some(change) = suffix.strip_prefix("version/") {
            ensure!(
                !change.is_empty()
                    && promise.id == *id
                    && promise.tags.get(TAG_VERSION).is_some_and(|v| v == change),
                "invalid version marker"
            );
            references.insert(id.as_str(), promise);
        } else if !suffix.is_empty() && suffix.bytes().all(|b| b.is_ascii_digit()) {
            let index = suffix
                .parse::<u32>()
                .map_err(|_| anyhow!("invalid journal index"))?;
            ensure!(
                index.to_string() == suffix
                    && promise.id == *id
                    && promise
                        .tags
                        .get(TAG_BRANCH)
                        .is_some_and(|branch| branch == run)
                    && promise.tags.get("workflow:run").is_none_or(|id| id == run)
                    && promise
                        .tags
                        .get(TAG_PARENT)
                        .is_none_or(|parent| parent == run),
                "invalid journal child"
            );
            children.insert(index, promise);
        }
    }
    for (position, (&index, child)) in children.iter().enumerate() {
        ensure!(position == index as usize, "gap in retained journal");
        let Some(raw) = child
            .param
            .headers
            .as_ref()
            .and_then(|headers| headers.get(WAIT))
        else {
            continue;
        };
        let wait: Wait = serde_json::from_str(raw).map_err(|_| anyhow!("malformed wait marker"))?;
        ensure!(
            wait.sequence == index
                && child.tags.get(TAG_FN).is_some_and(|f| f == FLUSH)
                && !wait.target.is_empty()
                && wait.target != run,
            "invalid wait marker"
        );
        let target = state
            .promises
            .get(&wait.target)
            .ok_or_else(|| anyhow!("wait target missing"))?;
        ensure!(
            target.id == wait.target
                && (!matches!(wait.kind, WaitKind::External) || target.is_external()),
            "invalid wait target"
        );
        if let Some(seq) = target
            .id
            .strip_prefix(&prefix)
            .and_then(|id| id.parse::<u32>().ok())
        {
            ensure!(
                children
                    .get(&seq)
                    .is_some_and(|child| child.id == target.id),
                "invalid wait target"
            );
        } else {
            references.insert(target.id.as_str(), target);
        }
    }
    let capture = Capture {
        version: 1,
        origin: &state.origin,
        revision,
        root,
        children: children.into_values().collect(),
        references: references.into_values().collect(),
    };
    for promise in
        std::iter::once(root).chain(capture.children.iter().chain(&capture.references).copied())
    {
        ensure!(
            promise
                .tags
                .get(TAG_ORIGIN)
                .is_none_or(|origin| origin == &state.origin),
            "record origin mismatch"
        );
        if include_protected {
            ensure!(
                sealed_record(promise),
                "protected export requires sealed payloads throughout"
            );
        } else {
            ensure!(
                !protected(promise),
                "protected payloads cannot be exported for Wasm replay"
            );
        }
    }
    Ok(capture)
}

fn sealed_record(promise: &StoredPromise) -> bool {
    fn error_kind(value: &Value) -> Option<&str> {
        value
            .headers
            .as_ref()?
            .get(ERROR_HEADER)
            .map(String::as_str)
    }

    if !sealed(&promise.param) || error_kind(&promise.param).is_some() {
        return false;
    }
    let value = &promise.value;
    match promise.state.as_str() {
        "pending" => value.data.is_none() && value.headers.as_ref().is_none_or(|h| h.is_empty()),
        "resolved" => sealed(value) && error_kind(value).is_none(),
        // Keep in sync with the SDK's protection::ERROR_KINDS.
        "rejected" => {
            sealed(value)
                && matches!(
                    error_kind(value),
                    Some(
                        "application"
                            | "interrupted"
                            | "invalid_input"
                            | "payload_too_large"
                            | "retry_policy_mismatch"
                            | "decode_failed"
                            | "protection_failed"
                    )
                )
        }
        _ => false,
    }
}

// Only check envelope structure here. Authentication belongs to the offline reader.
fn sealed(value: &Value) -> bool {
    let Some(headers) = &value.headers else {
        return false;
    };
    if !headers
        .get("durable-nats:key-alias")
        .is_some_and(|alias| !alias.is_empty())
        || headers
            .keys()
            .any(|k| !matches!(k.as_str(), "durable-nats:key-alias" | ERROR_HEADER))
    {
        return false;
    }
    value
        .data
        .as_deref()
        .and_then(|s| URL_SAFE_NO_PAD.decode(s).ok())
        .and_then(|bytes| serde_json::from_slice::<serde_json::Value>(&bytes).ok())
        .is_some_and(|e| {
            e["v"] == 1
                && e["alg"] == "A256GCM"
                && e.as_object().is_some_and(|fields| fields.len() == 5)
                && ["nonce", "ciphertext", "tag"]
                    .iter()
                    .all(|k| e[k].as_str().is_some_and(|s| !s.is_empty()))
        })
}

fn protected(promise: &StoredPromise) -> bool {
    promise.tags.get("workflow:args").is_some_and(|digest| digest.starts_with("v1."))
        || protected_value(&promise.param)
        || protected_value(&promise.value)
        // SDK child params wrap a list of individually encoded argument Values.
        || promise.param.data.as_deref()
            .and_then(|data| STANDARD.decode(data).ok())
            .and_then(|bytes| serde_json::from_slice::<Vec<Value>>(&bytes).ok())
            .is_some_and(|args| args.iter().any(protected_value))
}

fn protected_value(value: &Value) -> bool {
    value
        .headers
        .as_ref()
        .is_some_and(|headers| headers.contains_key("durable-nats:key-alias"))
        || value
            .data
            .as_deref()
            .and_then(|data| URL_SAFE_NO_PAD.decode(data).ok())
            .is_some_and(|bytes| {
                bytes.starts_with(br#"{"v":1,"alg":"A256GCM""#)
                    || serde_json::from_slice::<serde_json::Value>(&bytes)
                        .is_ok_and(|body| body["alg"] == "A256GCM")
            })
}

#[cfg(unix)]
fn write_private(path: &Path, bytes: &[u8]) -> Result<()> {
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;

    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)?;
    if let Err(error) = file.write_all(bytes).and_then(|()| file.sync_all()) {
        let _ = std::fs::remove_file(path);
        return Err(error.into());
    }
    Ok(())
}

#[cfg(not(unix))]
fn write_private(_: &Path, _: &[u8]) -> Result<()> {
    anyhow::bail!("Wasm capture requires Unix private file permissions")
}

#[cfg(test)]
mod tests;
