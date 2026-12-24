//! The precompiled embed component a test parent hands to the worker it re-execs.
//!
//! The parent compiles the verified built artifact once and writes the result
//! into the per-run disk root it already owns. The worker loads only those
//! bytes, after checking the digest the parent passed separately, so its
//! readiness window does not include a compile and it never trusts a shared
//! cache or an arbitrary artifact path.

use std::io::Write as _;
use std::path::{Path, PathBuf};

use trogonai_harness_types::ContentHash;
use wasmtime::component::Component;
use wasmtime::{Engine, Precompiled};

/// Environment variable carrying the digest of the parent's precompiled artifact.
pub const WORKER_COMPONENT_DIGEST_ENV: &str = "TROGONAI_AGENT_WORKER_COMPONENT_DIGEST";

/// The fixed file name inside the per-run disk root. The worker derives the
/// path from its own root rather than accepting a path from its environment.
const WORKER_COMPONENT_FILE: &str = "trogonai-embed.precompiled";

/// Precompiles the verified built embed component into `root`, the per-run
/// directory owned by the test that spawns a worker, and returns its digest.
///
/// The file is created exclusively with owner-only permissions so an artifact
/// from an earlier run is neither reused nor overwritten.
pub fn precompile_embed_for_worker(root: &Path) -> anyhow::Result<String> {
    let wasm = std::fs::read(super::required_component("trogonai-embed.wasm"))?;
    let precompiled = trogonai_harness_tool_roles::precompile_component(&wasm, None)?;
    let path = worker_component_path(root);
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt as _;
        options.mode(0o600);
    }
    let mut file = options.open(&path)?;
    file.write_all(&precompiled)?;
    file.flush()?;
    Ok(digest(&precompiled))
}

/// Loads the precompiled embed component the parent wrote into this run's
/// `root`, refusing bytes that do not match the parent's `expected_digest`.
pub fn load_embed_for_worker(engine: &Engine, root: &Path, expected_digest: &str) -> anyhow::Result<Component> {
    let path = worker_component_path(root);
    let precompiled = std::fs::read(&path)?;
    anyhow::ensure!(
        digest(&precompiled) == expected_digest,
        "precompiled worker component at {} does not match the digest from its parent",
        path.display()
    );
    deserialize_precompiled(engine, &precompiled)
}

fn worker_component_path(root: &Path) -> PathBuf {
    root.join(WORKER_COMPONENT_FILE)
}

fn digest(bytes: &[u8]) -> String {
    ContentHash::of(bytes)
        .as_bytes()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

fn deserialize_precompiled(engine: &Engine, precompiled: &[u8]) -> anyhow::Result<Component> {
    anyhow::ensure!(
        Engine::detect_precompiled(precompiled) == Some(Precompiled::Component),
        "worker component artifact is not a precompiled component"
    );
    #[allow(unsafe_code, reason = "Wasmtime loads precompiled code only through an unsafe call")]
    // SAFETY: the bytes were precompiled by the test parent from the verified
    // built embed component and written into this run's private root; the
    // worker has checked them against the digest the parent passed separately.
    // Wasmtime still refuses code made by another version, engine settings,
    // target or CPU features.
    let component = unsafe { Component::deserialize(engine, precompiled) }?;
    Ok(component)
}
