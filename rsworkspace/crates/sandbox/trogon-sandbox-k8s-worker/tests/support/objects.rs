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
