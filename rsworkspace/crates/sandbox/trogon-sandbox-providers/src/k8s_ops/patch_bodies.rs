use std::collections::BTreeMap;

use k8s_openapi::api::networking::v1::NetworkPolicySpec;
use k8s_openapi::apimachinery::pkg::apis::meta::v1::{ObjectMeta, OwnerReference};
use serde::Serialize;

/// Merge patch body that replaces a Secret's owner references.
#[derive(Debug, Serialize)]
pub(crate) struct OwnerReferencesPatch {
    metadata: OwnerReferencesMeta,
}

#[derive(Debug, Serialize)]
struct OwnerReferencesMeta {
    #[serde(rename = "ownerReferences")]
    owner_references: Vec<OwnerReference>,
}

impl OwnerReferencesPatch {
    pub(crate) fn new(owner: OwnerReference) -> Self {
        Self {
            metadata: OwnerReferencesMeta {
                owner_references: vec![owner],
            },
        }
    }
}

/// Merge patch body that sets labels, fenced on the object's `resourceVersion`.
#[derive(Debug, Serialize)]
pub(crate) struct FencedLabelsPatch<'a> {
    metadata: FencedLabelsMeta<'a>,
}

#[derive(Debug, Serialize)]
struct FencedLabelsMeta<'a> {
    #[serde(rename = "resourceVersion")]
    resource_version: &'a str,
    labels: BTreeMap<String, String>,
}

impl<'a> FencedLabelsPatch<'a> {
    pub(crate) fn new(resource_version: &'a str, labels: BTreeMap<String, String>) -> Self {
        Self {
            metadata: FencedLabelsMeta {
                resource_version,
                labels,
            },
        }
    }
}

/// Merge patch body that replaces a ConfigMap's data.
#[derive(Debug, Serialize)]
pub(crate) struct ConfigMapDataPatch {
    data: BTreeMap<String, String>,
}

impl ConfigMapDataPatch {
    pub(crate) fn new(data: BTreeMap<String, String>) -> Self {
        Self { data }
    }
}

/// Merge patch body that replaces a NetworkPolicy's spec.
#[derive(Debug, Serialize)]
pub(crate) struct NetworkPolicySpecPatch<'a> {
    spec: &'a NetworkPolicySpec,
}

impl<'a> NetworkPolicySpecPatch<'a> {
    pub(crate) fn new(spec: &'a NetworkPolicySpec) -> Self {
        Self { spec }
    }
}

/// Resumes the prepared Job and clears its preparation annotation in one merge patch.
#[derive(Debug, Serialize)]
pub(crate) struct ResumeJobPatch {
    metadata: ResumeJobMetadata,
    spec: JobSuspension,
}

#[derive(Debug, Serialize)]
struct ResumeJobMetadata {
    #[serde(flatten)]
    fence: ObjectMeta,
    // A null map entry removes just this annotation.
    annotations: BTreeMap<&'static str, ()>,
}

#[derive(Debug, Serialize)]
struct JobSuspension {
    suspend: bool,
}

impl ResumeJobPatch {
    pub(crate) fn new(fence: ObjectMeta) -> Self {
        Self {
            metadata: ResumeJobMetadata {
                fence,
                annotations: BTreeMap::from([(super::constants::PREPARING_JOB_ANNOTATION, ())]),
            },
            spec: JobSuspension { suspend: false },
        }
    }
}
