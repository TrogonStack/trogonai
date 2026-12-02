# Method and scope

This study asks which Hydro Infinity patterns solve useful trogonai problems
without weakening authority, persistence, portability or observable behavior.
It follows the project-research approach used by the
[TigerBeetle fuzzing comparison](../../architecture/harness/fuzzing-seed-driven-alternative.md): explain
the inspected system, cite an exact source revision, compare the existing
architecture and state the acceptance work needed for adoption.

## Source identity

The requested website was <https://infinity.hydro.run/>. Its repository link
identified <https://github.com/hydro-project/infinity>. The study inspected
commit `e1a3e4b36e5f6143e03a59a7ad86e1abacfd22e8`, dated 2026-11-05,
and captured the comparison on 2026-11-06. Upstream citations use immutable
blob URLs.

Links into this repository locate current files, which can evolve independently of
the research baseline. Historical F-source line labels describe the original
snapshot, not the line positions of today's files.

## Evidence labels

- **Verified source** identifies an observed definition, dependency, branch or
  call sequence. Reading source does not prove runtime behavior.
- **Upstream claim** identifies a statement made by the website or upstream
  documentation. Capacity, performance and operating-cost claims require
  independent measurement.
- **Inference** describes a possible consequence of the observed code. A
  source-derived failure scenario is not a reproduced defect.
- **Proposal** describes recommended trogonai behavior, experiments or roles.
  Conceptual type names do not assert that an API currently exists.
- **Unverified** identifies a behavior, host, deployment or workload that the
  research did not execute.

## Verification boundary

The original research retrieved the website, cloned and pinned the source,
read implementations and manifests, captured comparison evidence and checked
document links, citation ranges and source identities. It did not build or
run Infinity, launch a callback server, contact a model provider, deploy cloud
infrastructure or execute the proposed trogonai experiments. The capacity example
was inspected, not measured on Raspberry Pi hardware.

Subsequent implementation and verification have their own source and artifact
identities. A passing focused test, a built component, a hosted run and release
acceptance establish different scopes. The research requirements retain their
HYD identifiers so an implementation can be compared with the intended
behavior without treating unchecked baseline boxes as a live status report.

## Refreshing the study

When upstream or the local architecture changes materially, record the new
revision and compare the behavior and failure windows with this baseline.
Update citations, adoption decisions and experiments together. Advancing the
SHA alone does not establish that the conclusions still hold. Preserve the
difference between source observations, reproduced failures and verified
implementation behavior.
