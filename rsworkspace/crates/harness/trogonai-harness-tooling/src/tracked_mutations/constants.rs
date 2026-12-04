use trogonai_harness_workspace::PathScope;

/// How far outside the workspace a tracked mutation is followed.
///
/// The scope the tools themselves resolve under. A capture taken under a wider
/// one would read a preimage for a path the tool is about to refuse.
pub(super) const MUTATION_SCOPE: PathScope = PathScope::WorkspaceOnly;
