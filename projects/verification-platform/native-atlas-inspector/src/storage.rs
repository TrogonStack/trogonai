use serde::Serialize;
use serde_json::{Value, json};
use trogon_atlas_proto as pb;
use trogon_atlas_store::key::{entity_key, parse_entity_key};

use crate::Failure;

#[derive(Serialize)]
pub(super) struct StorageKeys {
    execution: &'static str,
    input_scope: &'static str,
    entries_examined: usize,
    subjects: Vec<Subject>,
}

#[derive(Serialize)]
struct Subject {
    source_role: &'static str,
    entity_index: usize,
    key: String,
    canonical_key: String,
    entity: Value,
}

impl StorageKeys {
    pub(super) fn new() -> Self {
        Self {
            execution: "executed",
            input_scope: "exported-entries-only",
            entries_examined: 0,
            subjects: Vec::new(),
        }
    }

    pub(super) fn check(
        &mut self,
        source_role: &'static str,
        entity_index: usize,
        entry: &pb::SnapshotEntry,
    ) -> Result<(), Failure> {
        let (kind, id) = parse_entity_key(&entry.key).ok_or(Failure::StorageKey)?;
        let reference = entry.entity.as_ref().ok_or(Failure::StorageKey)?;
        let canonical_key = entity_key(kind, &id);
        if reference.kind != kind as i32
            || reference.id.as_ref() != Some(&id)
            || entry.key != canonical_key
        {
            return Err(Failure::StorageKey);
        }
        self.subjects.push(Subject {
            source_role,
            entity_index,
            key: entry.key.clone(),
            canonical_key,
            entity: json!({
                "kind": kind.as_str_name(),
                "id": {
                    "namespace": id.namespace,
                    "slug": id.slug,
                    "version": id.version.to_string()
                }
            }),
        });
        self.entries_examined = self.subjects.len();
        Ok(())
    }
}
