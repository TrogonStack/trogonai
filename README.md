<div align="center">
  <img src="./brand/logo-full@500x500.png" alt="Logo" width="300">
</div>

<div align="center">

# TrogonAi

</div>

**TrogonAi is a platform for running AI agents across services and runtimes.** It gives agents tools with explicit permissions, a place to run code, a shared board for handing work between people and agents, and custody of the credentials they use. Services talk over [NATS](https://nats.io/) and keep durable state in JetStream.

It is for teams that need to control what an agent can reach and see what it did. The project is pre-release, and areas differ in maturity.

Licensed under [Apache 2.0](LICENSE).

---

## Use cases

- **Run a coding agent on your repository.** The `trogonai-agent` command line reads, searches and edits files, runs commands under permission rules, and resumes a conversation by session ID. Start with [your first turn](docs/get-started/harness/first-turn.md).
- **Embed an agent in your own application.** Use the experimental [Rust SDK](docs/how-to/harness/use-the-rust-sdk.md) or load the agent as a [WebAssembly component](docs/how-to/harness/embed-session.md), and choose which tools, storage and model provider it gets.
- **Hand an issue to an agent and review the result.** A worker claims a task on Board through the CLI, MCP or API, and posts what it found on the issue. Try [the worker handoff](docs/get-started/board/first-worker-handoff.md).

## Architecture

| Area | What it does | Status | Code |
| --- | --- | --- | --- |
| [Harness](docs/architecture/harness.md) | The agent loop: model turns, tools and permissions. | Preview | [`crates/harness`](rsworkspace/crates/harness/) |
| [Board](docs/architecture/board.md) | Issues, threads and tasks for people and agents. | Preview | [`crates/board`](rsworkspace/crates/board/) |
| [Sandbox](docs/product/sandbox.md) | A broker leases workspaces from container, VM and Wasm providers to run code. | In progress | [`crates/sandbox`](rsworkspace/crates/sandbox/) |
| [Sessions](docs/product/sessions.md) | A replayable record of agent work. The contracts exist; the service is still being built. The Harness saves its own sessions meanwhile. | In progress | [`crates/session`](rsworkspace/crates/session/) |
| [Credential broker](docs/product/credential-broker.md) | Lets an agent use a connected account while a trusted relay holds the token. | In progress | [`crates/credential`](rsworkspace/crates/credential/) |

Around these, agents and clients connect over [ACP, A2A and MCP](docs/architecture/agent-protocols.md), chat bridges cover apps such as Slack, Discord and Telegram, and a gateway turns incoming webhooks into JetStream events. Event-sourced services share the [decider runtime](docs/architecture/decider.md).

## WebAssembly components

A [WebAssembly component](https://component-model.bytecodealliance.org/) can only call what its typed interface ([WIT](rsworkspace/wit/README.md)) imports and its host provides. TrogonAi uses that to limit what code can touch:

- **File tools.** The command line's read, list, search, write, edit, copy, rename and delete tools each run as a component. So does `run_check`, which runs the checks you declare.
- **The agent itself.** The same Harness core builds as a component for applications that embed it. The command line runs it natively.
- **Extensions.** Task-contract checks and telemetry export ship as components too.
- **Deciders.** Event-sourced decision logic can compile to a component with no imports and run in a Wasm host, with the same behaviour as the native build.
- **Sandbox guests.** Some [sandbox providers](docs/reference/sandbox-providers.md) run a Wasm component as the workload.

Harness components get no direct filesystem access: they ask the host, which scopes file operations to the workspace. Each tool call runs in a fresh instance with a resource budget.

Wasm does not isolate everything. The command line runs shell commands and network requests in native code, under permission rules. By default a shell command is not contained. Headless `ask` runs can select the [Docker backend](docs/how-to/harness/docker-execution.md) to run each one in a container. See [who can authorize a tool call](docs/architecture/harness/security-boundaries.md).

## Project layout

- [`docs/`](docs/) - Documentation website and contribution workflow.
- [`rsworkspace/`](rsworkspace/) - Rust components and crate documentation.
- [`tsworkspace/`](tsworkspace/) - TypeScript workspace, including the console webapp.

See [CONTRIBUTING.md](CONTRIBUTING.md) to get involved.

## License

[Apache License 2.0](LICENSE).
