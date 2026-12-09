//! What a confirmed answer about one file mutation is remembered under.
//!
//! An answer is given about a change, not about a path: saying yes to replacing
//! a file's contents says nothing about replacing them with something else
//! later. So the key covers the tool, the arguments, the path, the operation,
//! what was in the file, what would be in it, and every directory the write
//! passes through. Change any of those and the question is a different one, and
//! the person is asked again.
//!
//! Every field is written with its length in front of it, so two different
//! sequences of fields cannot produce the same bytes by running into each other.

use std::fmt::Write as _;

use trogonai_harness_contracts::mutation::{Preimage, is_mutation_tool};
use trogonai_harness_permissions::target::CallTargets;
use trogonai_harness_permissions::{DisplayIdentity, IdentityError, RuleIdentity, RuleKey, RuleKind};
use trogonai_harness_types::{ContentHash, ToolCall};

use crate::command_admission::CommandContext;
use crate::mutation::PreparedFileMutation;

mod constants;
use constants::{CALL_IDENTITY_VERSION, DISPLAYED_DIGEST_BYTES, IDENTITY_VERSION, WRITE_CANNOT_FAIL};

/// The key a confirmed answer about this mutation is stored under.
///
/// # Errors
///
/// Returns [`IdentityError::TooLong`] when the fields do not fit what a rule may
/// be keyed by, which a deep enough path with enough directories to create can
/// reach.
pub fn file_mutation_rule_key(prepared: &PreparedFileMutation<'_>) -> Result<RuleKey, IdentityError> {
    let mut canonical = Vec::new();
    field(&mut canonical, IDENTITY_VERSION);
    field(&mut canonical, prepared.tool_name().as_bytes());
    field(&mut canonical, prepared.binding().arguments_hash().as_bytes());
    field(&mut canonical, prepared.target_path().as_bytes());
    field(&mut canonical, prepared.operation().tag_name().as_bytes());
    match prepared.preimage() {
        Preimage::Absent => field(&mut canonical, b"preimage-absent"),
        Preimage::Present { content_hash, .. } => {
            field(&mut canonical, b"preimage-present");
            field(&mut canonical, content_hash.as_bytes());
        }
    }
    field(
        &mut canonical,
        ContentHash::of(prepared.after_content().as_bytes()).as_bytes(),
    );

    let targets = prepared.policy_targets();
    for target in targets.items() {
        field(&mut canonical, targets.permission_path(target).as_bytes());
        field(&mut canonical, target.kind.tag_name().as_bytes());
        field(&mut canonical, target.disposition.tag_name().as_bytes());
        match target.expected_identity {
            Some(identity) => {
                number(&mut canonical, identity.device);
                number(&mut canonical, identity.inode);
                field(&mut canonical, identity.kind.tag_name().as_bytes());
            }
            None => field(&mut canonical, b"identity-absent"),
        }
    }

    Ok(RuleKey::new(RuleKind::FileMutation, RuleIdentity::new(canonical)?))
}

/// The exact mutation identity for native content or a host-retained digest projection.
///
/// # Errors
/// Returns an identity bound error or absence when the mutation was never prepared.
pub fn authorization_file_mutation_rule_key(
    authorization: &crate::mutation::FileExecutionAuthorization<'_>,
) -> Result<Option<RuleKey>, IdentityError> {
    if let Some(prepared) = authorization.prepared() {
        return file_mutation_rule_key(prepared).map(Some);
    }
    let Some(retained) = authorization.retained() else {
        return Ok(None);
    };
    let mutation = &retained.0;
    let call = mutation.call();
    let mut canonical = Vec::new();
    field(&mut canonical, IDENTITY_VERSION);
    field(&mut canonical, call.name.as_str().as_bytes());
    field(
        &mut canonical,
        ContentHash::of(call.arguments_json.as_bytes()).as_bytes(),
    );
    field(&mut canonical, mutation.proof().canonical_target_path().as_bytes());
    field(&mut canonical, authorization.input().operation().tag_name().as_bytes());
    match mutation.before_hash() {
        None => field(&mut canonical, b"preimage-absent"),
        Some(hash) => {
            field(&mut canonical, b"preimage-present");
            field(&mut canonical, hash.as_bytes());
        }
    }
    field(&mut canonical, mutation.after_hash().as_bytes());
    let targets = authorization.policy_targets();
    for target in targets.items() {
        field(&mut canonical, targets.permission_path(target).as_bytes());
        field(&mut canonical, target.kind.tag_name().as_bytes());
        field(&mut canonical, target.disposition.tag_name().as_bytes());
        match target.expected_identity {
            Some(identity) => {
                number(&mut canonical, identity.device);
                number(&mut canonical, identity.inode);
                field(&mut canonical, identity.kind.tag_name().as_bytes());
            }
            None => field(&mut canonical, b"identity-absent"),
        }
    }
    Ok(Some(RuleKey::new(
        RuleKind::FileMutation,
        RuleIdentity::new(canonical)?,
    )))
}

/// The same answer, in the words a person reviewing their rules reads.
///
/// The two digests are the change: the same tool and the same path with a
/// different preimage is a different rule, and this is what tells the two apart
/// on a screen. Shortened to eight bytes because it is read, not matched on.
///
/// # Errors
///
/// Returns [`IdentityError::TooLong`] when the path is longer than a rule may be
/// shown as.
#[expect(clippy::expect_used, reason = "writing to a String cannot fail")]
pub fn file_mutation_display_identity(prepared: &PreparedFileMutation<'_>) -> Result<DisplayIdentity, IdentityError> {
    let after = ContentHash::of(prepared.after_content().as_bytes());
    let before = match prepared.preimage() {
        Preimage::Absent => "absent".to_owned(),
        Preimage::Present { content_hash, .. } => short_digest(content_hash),
    };
    let mut shown = String::new();
    write!(
        &mut shown,
        "{} {} preimage={before} after={}",
        prepared.tool_name(),
        prepared.display_path(),
        short_digest(&after),
    )
    .expect(WRITE_CANNOT_FAIL);
    DisplayIdentity::new(shown.into_bytes())
}

/// Writes one field, its length first.
///
/// A slice that long cannot exist on any host the runtime runs on, and in Rust the cast is lossless on
/// every target that has a 64 bit pointer and impossible to fail on the smaller ones, so the
/// refusal has nowhere to live here.
fn field(canonical: &mut Vec<u8>, value: &[u8]) {
    canonical.extend_from_slice(&(value.len() as u64).to_be_bytes());
    canonical.extend_from_slice(value);
}

/// Writes a number as the eight bytes it is, then as a field.
fn number(canonical: &mut Vec<u8>, value: u64) {
    field(canonical, &value.to_be_bytes());
}

/// The first bytes of a digest, as lowercase hex.
fn short_digest(hash: &ContentHash) -> String {
    trogonai_harness_types::hex::encode(&hash.as_bytes()[..DISPLAYED_DIGEST_BYTES])
}

/// Why a call could not be keyed.
#[derive(Debug, thiserror::Error)]
pub enum CallIdentityError {
    /// A change to a file is keyed by the change, not by the call.
    ///
    /// An answer about a write covers what was in the file and what would be, and neither is
    /// knowable from the call alone, so keying one here would remember the answer under a
    /// question nobody was asked.
    #[error("a file mutation is keyed by its prepared change, not by its call")]
    PreparedFileMutationRequired,
    /// The fields do not fit what a rule may be keyed by.
    #[error(transparent)]
    Identity(#[from] IdentityError),
}

/// What a call is judged as, and so what its answer is remembered under.
#[derive(Debug, Clone, Copy)]
pub enum CallSubject<'a> {
    /// A command line, keyed by everything that changes what running it does.
    Command(&'a CommandContext),
    /// A call with structured arguments, keyed by them and by what they name.
    Structured(&'a CallTargets),
}

/// The key a confirmed answer about this call is stored under.
///
/// Here they are handed in, because deriving either needs a registry, a shell and a sandbox the
/// identity has no business reaching for.
///
/// # Errors
///
/// Returns [`CallIdentityError::PreparedFileMutationRequired`] for a change to a
/// file, and [`CallIdentityError::Identity`] when the fields do not fit what a
/// rule may be keyed by.
pub fn call_rule_key(call: &ToolCall, subject: CallSubject<'_>) -> Result<RuleKey, CallIdentityError> {
    if is_mutation_tool(call.name.as_str()) {
        return Err(CallIdentityError::PreparedFileMutationRequired);
    }
    let mut canonical = Vec::new();
    field(&mut canonical, CALL_IDENTITY_VERSION);
    let kind = match subject {
        CallSubject::Command(context) => {
            field(&mut canonical, context.command.as_bytes());
            field(&mut canonical, context.resolved_cwd.as_bytes());
            field(
                &mut canonical,
                if context.background {
                    b"background".as_slice()
                } else {
                    b"foreground".as_slice()
                },
            );
            field(&mut canonical, context.target_os.as_str().as_bytes());
            RuleKind::Command
        }
        CallSubject::Structured(targets) => {
            field(&mut canonical, call.name.as_str().as_bytes());
            field(&mut canonical, call.arguments_json.as_bytes());
            for target in targets.iter() {
                field(&mut canonical, target.role.as_str().as_bytes());
                field(&mut canonical, target.target.as_str().as_bytes());
            }
            RuleKind::StructuredTool
        }
    };
    Ok(RuleKey::new(kind, RuleIdentity::new(canonical)?))
}
