#![cfg_attr(test, allow(clippy::expect_used, clippy::panic, clippy::unwrap_used))]

//! Checks that what instruction and skill files say still matches the workspace.
//!
//! An `AGENTS.md` is written once and then read on every turn by a model that
//! cannot tell a stale sentence from a true one. A renamed crate, a deleted
//! script or a lockfile that changed package manager turns a rule into advice
//! the model follows into a failure. This crate finds those sentences.
//!
//! The work is split so that the checks themselves name no I/O:
//!
//! - [`scan`] reads one markdown document into the references it makes: links,
//!   paths in code spans, task-runner invocations and package-manager claims.
//! - [`facts`] is what the workspace holds that those references are checked
//!   against, parsed from manifest text the caller supplies.
//! - [`check`] compares the two and returns [`check::Finding`]s.
//! - [`gather`] is the one part that reads anything, and it reads only through
//!   the host [`trogonai_harness_host::fs::FileSystem`] and
//!   [`trogonai_harness_host::DirectoryTree`] traits, so the whole crate builds
//!   for `wasm32-unknown-unknown`.
//! - [`render`] turns a [`check::Report`] into the text and JSON a command prints.

#![forbid(unsafe_code)]

pub mod check;
mod constants;
pub mod facts;
pub mod gather;
pub mod render;
pub mod scan;

pub use check::{Code, DocumentSummary, Finding, Options, Report, Severity, lint};
pub use facts::{PackageManager, SkillCatalogCut, Walk, WalkCut, WalkLimit, WorkspaceFacts};
pub use gather::{GatherError, GatherLimits, gather, lint_workspace};
pub use scan::{Document, DocumentKind};
