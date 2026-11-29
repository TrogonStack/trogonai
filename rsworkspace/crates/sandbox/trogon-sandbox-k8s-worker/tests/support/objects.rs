use super::*;

impl State {
    pub(super) fn insert(&mut self, collection: &str, mut object: Value) -> Value {
        self.next_uid += 1;
        object["metadata"]["uid"] = json!(format!("uid-{collection}-{}", self.next_uid));
        object["metadata"]["namespace"] = json!(NAMESPACE);
        object["metadata"]["resourceVersion"] = json!(self.next_uid.to_string());
        if collection == "pods" {
            object["metadata"]["creationTimestamp"] = json!(CREATED_AT);
        }
        let name = object["metadata"]["name"].as_str().unwrap_or_default().to_string();
        self.objects.insert((collection.into(), name), object.clone());
        object
    }

    /// Removes an object. A removed Job takes the Pods it owns with it, as background garbage collection does
    /// whether the Job goes on DELETE or once a PATCH clears its last finalizer.
    pub(super) fn remove_object(&mut self, key: &(String, String)) -> Option<Value> {
        let removed = self.objects.remove(key)?;
        if key.0 == "jobs" {
            let uid = &removed["metadata"]["uid"];
            self.objects.retain(|(kind, _), object| {
                kind != "pods"
                    || !object["metadata"]["ownerReferences"]
                        .as_array()
                        .is_some_and(|owners| owners.iter().any(|owner| owner["uid"] == *uid))
            });
        }
        Some(removed)
    }
}

/// Applies a JSON merge patch as the API does, including deleting individual annotation keys.
pub(super) fn merge_patch(target: &mut Value, patch: Value) {
    if let Value::Object(fields) = patch {
        if !target.is_object() {
            *target = json!({});
        }
        for (key, value) in fields {
            if value.is_null() {
                if let Some(object) = target.as_object_mut() {
                    object.remove(&key);
                }
            } else {
                merge_patch(&mut target[key], value);
            }
        }
    } else {
        *target = patch;
    }
}

fn selected(object: &Value, selector: &str) -> bool {
    selector.split(',').filter(|term| !term.is_empty()).all(|term| {
        let labels = &object["metadata"]["labels"];
        if let Some((key, value)) = term.split_once("!=") {
            return labels[key].as_str() != Some(value);
        }
        if let Some((key, value)) = term.split_once('=') {
            return labels[key].as_str() == Some(value.trim_start_matches('='));
        }
        if let Some(key) = term.strip_prefix('!') {
            return labels.get(key).is_none();
        }
        labels.get(term).is_some()
    })
}

impl State {
    pub(super) fn list(&self, collection: &str, query: &str) -> Vec<Value> {
        let all = params(query);
        let label = all
            .iter()
            .find(|(name, _)| name == "labelSelector")
            .map(|(_, value)| value.clone())
            .unwrap_or_default();
        let field = all
            .iter()
            .find(|(name, _)| name == "fieldSelector")
            .map(|(_, value)| value.clone())
            .unwrap_or_default();
        self.objects
            .iter()
            .filter(|((kind, _), _)| kind == collection)
            .filter(|(_, object)| selected(object, &label))
            .filter(|((_, name), _)| field.strip_prefix("metadata.name=").is_none_or(|wanted| wanted == name))
            .map(|(_, object)| object.clone())
            .collect()
    }
}
