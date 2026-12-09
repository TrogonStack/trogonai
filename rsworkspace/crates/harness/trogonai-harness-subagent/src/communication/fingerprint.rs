//! The digests this boundary decides identity by.
//!
//! The crate already has hash helpers in [`crate::fingerprint`], and these are
//! deliberately not them: that module writes an optional's presence as the ASCII
//! byte `1` or `0`, and this one writes the raw byte, because that is what the
//! reference does at each of the two places. Sharing them would change one of
//! the two digests.

use trogonai_harness_permissions::{FileApprovalRequest, PermissionRequest, SessionGrant};
use trogonai_harness_types::hash::{ContentHash, ContentHasher};

use crate::command::RelationshipAction;
use crate::name::OperationId;

use super::delivery::ToolActivityPhase;

/// The digest of the request an approval stands for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct PreparedFingerprint(ContentHash);

impl PreparedFingerprint {
    /// The digest of one prepared permission request.
    #[must_use]
    pub fn of_request(request: &PermissionRequest) -> Self {
        let mut hasher = ContentHasher::new();
        hasher.update(b"trogonai.subagent.prepared-permission.v1\0");
        hash_string(&mut hasher, request.label());
        hash_optional_string(&mut hasher, request.explanation());
        if let Some(preview) = request.tool_arguments_preview() {
            hasher.update(b"tool-arguments-preview\0");
            hash_string(&mut hasher, preview);
        }
        hash_optional_string(&mut hasher, request.command());
        if let Some(programs) = request.repository_git_programs_text() {
            hasher.update(b"repository-git-programs\0");
            hash_string(&mut hasher, &programs);
        }
        hash_bool(&mut hasher, request.amendment_allowed());
        match request.file() {
            Some(file) => hash_file(&mut hasher, file),
            None => hasher.update(b"no-file\0"),
        }
        Self(hasher.finish())
    }

    /// The digest of one proposed change to who a child's parent is.
    #[must_use]
    pub fn of_relationship(
        action: RelationshipAction,
        child_id: &str,
        prospective_parent_id: &str,
        operation_id: &str,
    ) -> Self {
        let mut hasher = ContentHasher::new();
        hasher.update(b"trogonai.subagent.relationship-approval.v1\0");
        hash_string(&mut hasher, action.label());
        hash_string(&mut hasher, child_id);
        hash_string(&mut hasher, prospective_parent_id);
        hash_string(&mut hasher, operation_id);
        Self(hasher.finish())
    }

    /// The digest of the request an approval's file review stands for.
    ///
    /// Built here rather than through [`PermissionRequest`]'s builder because that builder
    /// checks a footprint and can refuse, and a fingerprint of something already stored cannot.
    pub(super) fn of_file_projection(label: &str, explanation: Option<&str>, file: &FileApprovalRequest) -> Self {
        let mut hasher = ContentHasher::new();
        hasher.update(b"trogonai.subagent.prepared-permission.v1\0");
        hash_string(&mut hasher, label);
        hash_optional_string(&mut hasher, explanation);
        hash_optional_string(&mut hasher, None);
        hash_bool(&mut hasher, false);
        hash_file(&mut hasher, file);
        Self(hasher.finish())
    }

    /// Reads a digest that was written down.
    #[must_use]
    pub const fn from_hash(hash: ContentHash) -> Self {
        Self(hash)
    }

    /// The digest.
    #[must_use]
    pub const fn hash(self) -> ContentHash {
        self.0
    }

    /// The digest's bytes.
    #[must_use]
    pub fn as_bytes(&self) -> &[u8; 32] {
        self.0.as_bytes()
    }
}

/// The digest an approval is the same approval by.
///
/// Distinct from [`PreparedFingerprint`] because the two answer different
/// questions: that one asks whether this is the same *request*, and this one
/// asks whether this is the same *approval of* it, which also covers who is
/// asking, on whose behalf, and what they would be granted.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct IdentityFingerprint(ContentHash);

impl IdentityFingerprint {
    /// Reads a digest that was written down.
    #[must_use]
    pub const fn from_hash(hash: ContentHash) -> Self {
        Self(hash)
    }

    /// The digest.
    #[must_use]
    pub const fn hash(self) -> ContentHash {
        self.0
    }

    /// The digest's bytes.
    #[must_use]
    pub fn as_bytes(&self) -> &[u8; 32] {
        self.0.as_bytes()
    }
}

impl From<ContentHash> for IdentityFingerprint {
    fn from(hash: ContentHash) -> Self {
        Self(hash)
    }
}

/// What a delivery produced once for one unit of work is called.
///
/// Stable across retries so a delivery sent twice lands under one id, which is
/// what lets the record answer "already there" rather than storing it twice.
#[must_use]
pub fn stable_delivery_id(source_id: &str, work_id: &str, kind: &str) -> OperationId {
    let mut hasher = ContentHasher::new();
    hasher.update(b"trogonai.subagent.delivery.v1\0");
    hash_string(&mut hasher, source_id);
    hash_string(&mut hasher, work_id);
    hash_string(&mut hasher, kind);
    hashed_id(hasher)
}

/// What the report due at one moment is called.
#[must_use]
pub fn stable_interval_delivery_id(source_id: &str, work_id: &str, due_ms: i64) -> OperationId {
    let mut hasher = ContentHasher::new();
    hasher.update(b"trogonai.subagent.interval-delivery.v1\0");
    hash_string(&mut hasher, source_id);
    hash_string(&mut hasher, work_id);
    hash_u64(&mut hasher, due_ms as u64);
    hashed_id(hasher)
}

/// What the report of one tool call reaching one phase is called.
#[must_use]
pub fn stable_tool_activity_id(source_id: &str, work_id: &str, call_id: &str, phase: ToolActivityPhase) -> OperationId {
    let mut hasher = ContentHasher::new();
    hasher.update(b"trogonai.subagent.tool-activity.v1\0");
    hash_string(&mut hasher, source_id);
    hash_string(&mut hasher, work_id);
    hash_string(&mut hasher, call_id);
    hash_string(&mut hasher, phase.label());
    hashed_id(hasher)
}

/// What the approval of one prepared request is called.
#[must_use]
pub fn stable_approval_id(child_id: &str, work_id: &str, prepared_fingerprint: PreparedFingerprint) -> OperationId {
    let mut hasher = ContentHasher::new();
    hasher.update(b"trogonai.subagent.approval.v1\0");
    hash_string(&mut hasher, child_id);
    hash_string(&mut hasher, work_id);
    hasher.update(prepared_fingerprint.as_bytes());
    hashed_id(hasher)
}

fn hashed_id(hasher: ContentHasher) -> OperationId {
    OperationId::new(hasher.finish().to_string()).expect("sixty-four hex characters name an operation")
}

/// Hashes a set of grants in an order the caller cannot influence.
///
/// That is a stable sort by tool name then target, written out longhand, so this sorts.
pub(super) fn hash_normalized_grants(hasher: &mut ContentHasher, grants: &[SessionGrant]) {
    hash_u64(hasher, grants.len() as u64);
    let mut ordered: Vec<&SessionGrant> = grants.iter().collect();
    ordered.sort_by(|left, right| {
        left.permission
            .as_str()
            .cmp(right.permission.as_str())
            .then_with(|| left.pattern.as_str().cmp(right.pattern.as_str()))
            .then_with(|| left.target_matching.cmp(&right.target_matching))
    });
    for grant in &ordered {
        hash_string(hasher, grant.permission.as_str());
        hash_string(hasher, grant.pattern.as_str());
    }
    // Keep persisted legacy approval identities stable.
    if ordered.iter().any(|grant| !grant.target_matching.is_pattern()) {
        hasher.update(b"trogonai.session-grant.literal-targets.v1\0");
        for (index, grant) in ordered.iter().enumerate() {
            if !grant.target_matching.is_pattern() {
                hash_u64(hasher, index as u64);
            }
        }
    }
}

fn hash_file(hasher: &mut ContentHasher, file: &FileApprovalRequest) {
    hasher.update(b"file\0");
    hash_string(hasher, file.operation().tag_name());
    hash_string(hasher, file.intent().tag_name());
    let preview = file.preview();
    let summary = preview.summary();
    hash_string(hasher, preview.path().as_str());
    hash_u64(hasher, preview.path().basename_start() as u64);
    hash_bool(hasher, preview.path().source_truncated());
    hash_u64(hasher, summary.additions as u64);
    hash_u64(hasher, summary.deletions as u64);
    hash_bool(hasher, summary.truncated);
    hash_string(hasher, file.scope().tag_name());
    for line in preview.lines() {
        hash_string(hasher, line.op().as_str());
        hash_optional_u32(hasher, line.old_line());
        hash_optional_u32(hasher, line.new_line());
        hash_string(hasher, line.text());
    }
}

pub(super) fn hash_string(hasher: &mut ContentHasher, value: &str) {
    hash_u64(hasher, value.len() as u64);
    hasher.update(value.as_bytes());
}

pub(super) fn hash_optional_string(hasher: &mut ContentHasher, value: Option<&str>) {
    hash_bool(hasher, value.is_some());
    if let Some(value) = value {
        hash_string(hasher, value);
    }
}

pub(super) fn hash_bool(hasher: &mut ContentHasher, value: bool) {
    hasher.update(&[u8::from(value)]);
}

fn hash_optional_u32(hasher: &mut ContentHasher, value: Option<u32>) {
    hash_bool(hasher, value.is_some());
    if let Some(value) = value {
        hash_u64(hasher, u64::from(value));
    }
}

pub(super) fn hash_u64(hasher: &mut ContentHasher, value: u64) {
    hasher.update(&value.to_le_bytes());
}
