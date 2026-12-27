# Durable execution research

- [Durable actor capability matrix](DURABLE_ACTOR_MATRIX.md) tracks current guarantees, implementation priorities and the tests for closing each gap.
- [Durable objects and durable execution](DURABLE_OBJECTS_AND_EXECUTION.md) explains which layer supplies recovery in Durable NATS, Cloudflare Workflows and Restate.
- [Lifecycle guarantees](DURABLE_EXECUTION_LIFECYCLE_RESEARCH.md) follows a request from intake to fulfillment, worker replacement and restoration.
- [Execution contract](DURABLE_EXECUTION_SPEC_RESEARCH.md) explains the observed lease and settlement rules, the limits of each fixture and the contracts that still need specification.
- [Findings](DURABLE_EXECUTION_FINDINGS_RESEARCH.md) tracks the evidence and outstanding guarantees behind each lifecycle finding.
- [Design questions](DESIGN_QUESTIONS.md) examines addressable state, cancellation during external work, resumable output and long-running sessions.
- [What a durable agent should survive](DURABLE_ACTORS.md) compares the Restate preview with current capabilities and proposes crash scenarios for agents, workflows and sandboxes.
- [Benchmark gaps](BENCHMARK_GAPS.md) lists what blocks or weakens a run of the public durable execution benchmark and the qualification evidence still required for roadmap closure.
