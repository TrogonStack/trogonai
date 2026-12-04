//! Every metric, span and attribute name the exporter writes.
//!
//! The names come from the Weaver registry in `otel/semconv/harness/registry`,
//! generated into [`crate::semconv`]: the `gen_ai.*` names mirror the
//! OpenTelemetry generative-AI conventions, which are still in Development
//! and rename things between releases, and the `trogonai.*` names are the
//! harness's own. Change a name in the registry, never here. This module also
//! re-exports the two values the registry does not generate.

pub use crate::constants::{SCHEMA_URL, SCOPE_NAME};
pub use crate::semconv::*;

#[cfg(test)]
#[path = "conventions_tests.rs"]
mod tests;
