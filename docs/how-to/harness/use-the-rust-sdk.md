# Run a Harness session from Rust

Use the experimental Rust SDK when your application owns the model provider and
needs to run a turn in-process. This example lets the model read a file called
`proof.txt` from a workspace you choose.

## Build the file tools

From the TrogonAI checkout, build the WebAssembly components that the native
adapter embeds when Cargo compiles your application.

```sh
mise run harness:component-workspace-read-tool
mise run harness:component-search-tool
```

The first task builds `read_file` and `list_files`. The second builds
`glob_files` and `grep_files`. If any of the components are missing at compile
time, the adapter can compile but the read-only session will refuse to open.

## Open a read-only session

For an application next to a checkout named `trogonai`, add the local crates
to your application's `Cargo.toml`.

```toml
[dependencies]
trogonai = { package = "trogonai-harness-sdk", path = "../trogonai/rsworkspace/crates/harness/trogonai-harness-sdk" }
trogonai-native = { package = "trogonai-harness-sdk-native", path = "../trogonai/rsworkspace/crates/harness/trogonai-harness-sdk-native" }
```

Pass the absolute path of an existing workspace containing `proof.txt`, the
model ID served by your provider, and your implementation of `StreamProvider`.

```rust
use std::path::Path;
use std::sync::Arc;
use trogonai::provider::StreamProvider;
use trogonai::{Error, ModelId, Prompt, RequestId, System, TurnOutcome};
use trogonai_native::LocalHost;

async fn read_proof(
    workspace: &Path,
    model: ModelId,
    provider: Arc<dyn StreamProvider>,
) -> Result<TurnOutcome, Error> {
    let system = System::builder()
        .host(LocalHost::read_only(workspace)?.profile()?)
        .model(model)
        .provider(provider)
        .build()?;
    let session = system.open().await?;
    let prompt = Prompt::identified(
        RequestId::new("read-proof")?,
        "Read proof.txt and report its exact contents.",
    );
    session.start(prompt).await?.finish().await
}
```

Drive this future on a local executor. When the provider requests
`read_file("proof.txt")`, the host supplies the file contents to the Wasm tool
and returns its result to the provider. The file tools can read and search the
selected workspace. Their host supplies no write, process, network, or secret
access. Your provider runs with the authority your application gives it and
receives tool results, so choose the workspace with that provider in mind.

## Supply skills from a trusted directory

The SDK starts with no skills. To offer a skill, put its `SKILL.md` in a
direct subdirectory of a trusted, absolute skills root. For example, put
the release skill at `release/SKILL.md` under that root. Give the file
YAML front matter with a `name` and a `description`, followed by the skill
instructions.

Use the following profile in the call to `System::builder().host(...)`.
Pass the existing workspace and the skills root as separate paths.

```rust
use std::path::Path;
use trogonai::HostProfile;
use trogonai::skills::SkillLimits;
use trogonai_native::{LocalHost, LocalSkills};

fn profile_with_skills(
    workspace: &Path,
    skills_root: &Path,
) -> Result<HostProfile, Box<dyn std::error::Error>> {
    let catalog = LocalSkills::load_directory_strict(skills_root, SkillLimits::default())?;
    Ok(LocalHost::read_only(workspace)?.with_skills(catalog).profile()?)
}
```

The strict loader rejects a catalog with diagnostics. To inspect rejected
entries before deciding what to admit, use `LocalSkills::load_directory`
and read `diagnostics()` and `diagnostics_truncated()`. Loading a catalog
does not add the skills root to the workspace. The provider sees skill
descriptions and can receive the contents of requested resources. Keep
private data out of the supplied catalog.

## Check how the turn ended

`finish()` returns a `TurnOutcome`. Inspect `receipt.disposition` to see
whether the runtime accepted the command. Inspect `outcome` and `stop_reason`
before displaying `text` as the answer. For example, a model refusal can
produce an accepted command, `StopReason::Refused`, and empty text.

A turn that the model provider failed returns `Error::Provider` instead. Match
its `ProviderFailure` to see how the provider failed, for example
`HttpError` or `StreamInterrupted`. The session still accepts a new prompt, so
your application can try again under a new request ID. `Error::Runtime` means
the session or its host failed.

To exercise the same path with an offline provider, run the standalone consumer
test from `rsworkspace` after building the file tools.

```sh
cd rsworkspace
mise exec -- cargo test --locked \
  --manifest-path crates/harness/trogonai-harness-sdk/tests/fixtures/consumer/Cargo.toml \
  --test native_session
```

The tests create their own workspaces and check both sides of the boundary.
A successful read delivers the contents of `proof.txt` to the provider.
Requests to read a file outside the workspace through a parent path or a
symlink are refused, as are requests to write a file or launch a shell.
See the [offline provider and consumer tests](https://github.com/TrogonStack/trogonai/blob/main/rsworkspace/crates/harness/trogonai-harness-sdk/tests/fixtures/consumer/tests/native_session.rs).

For an application that hosts the entire session as a Wasm component, follow
[Verify an embedded session](./embed-session.md).
