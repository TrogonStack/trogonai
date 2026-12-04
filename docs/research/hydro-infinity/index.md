# Hydro Infinity research

Hydro Infinity separates durable conversation identity from active execution.
Its useful ideas for trogonai are delayed results entering as durable input,
short execution slices, active-work scheduling, reconnectable observation and
reviewable child output. Adopt those patterns through the existing journal,
worker claims and host capabilities.

The source study was captured on 2026-11-06 against
[Infinity commit `e1a3e4b3`](https://github.com/hydro-project/infinity/tree/e1a3e4b36e5f6143e03a59a7ad86e1abacfd22e8).
It is an architectural comparison and adoption baseline. Subsequent HYD
implementation work does not turn the original proposals or source observations
into runtime acceptance results.

## Read the study

| Document | Purpose |
| --- | --- |
| [Infinity findings](infinity-findings.md) | Runtime slices, RAP, persistence, subscriptions, observers, scheduling, embedding and coding workspaces |
| [Fit and adoption decisions](trogonai-fit-and-decisions.md) | What to reuse, adapt or defer while preserving the trogonai architecture |
| [Direct Rust package usage](direct-rust-embedding.md) | An Infinity-inspired facade for calling trogonai from another Rust package |
| [Proposed adoption design](adoption-design.md) | Durable input, dispatch uncertainty, authority, subscription and scheduling contracts |
| [Failure and security analysis](failure-and-security.md) | Failure windows and the controls needed before adoption |
| [Verification experiments](verification-experiments.md) | Public acceptance scenarios, fault injection and comparable measurement workloads |
| [Durable provider authority](durable-provider-authority.md) | Proposed identity and fresh host authority for model continuation after restart |
| [Adoption requirements](adoption-backlog.md) | HYD work identifiers, dependencies and implementation and verification criteria |
| [Source registry](source-registry.md) | Pinned upstream citations and the index of trogonai sources |
| [Method and scope](method.md) | Evidence labels, temporal boundaries and what the research did not prove |

Start with the fit and adoption decisions when selecting work. Use the
requirements and experiments together when assessing an implementation.

## Recommendation

Prioritize durable external input and dispatch reconciliation, then measure the
resources retained by idle and externally waiting sessions. An authenticated,
read-only RAP adapter can provide interoperability through a platform host.
Preserve host-owned credentials, current worker authority, existing MCP
capabilities and explicit parent integration for child changes.

For relocation, start with portable host adapters and local conformance under
fresh destination authority. Cloud provisioning is a separate deployment
choice. The study does not justify replacing the engine, introducing a runtime
into portable core crates, assuming queue order grants authority or treating
callback delivery as proof of exactly-once external effects.
