use super::{ConnectError, ErrorCode, TenantAuthority};
use serde::Deserialize;
use std::collections::BTreeSet;

#[derive(Deserialize)]
struct Frame {
    result: Entry,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Entry {
    relationship: Relationship,
    after_result_cursor: Token,
}
#[derive(Deserialize)]
struct Relationship {
    subject: Subject,
}
#[derive(Deserialize)]
struct Subject {
    object: Object,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Object {
    object_id: String,
    object_type: String,
}
#[derive(Deserialize)]
struct Token {
    token: String,
}

impl TenantAuthority {
    pub(super) async fn read_assignment_ids(&self) -> Result<BTreeSet<String>, ConnectError> {
        let unavailable = || ConnectError::new(ErrorCode::Unavailable, "membership directory unavailable");
        let url = self
            .check_url
            .join("/v1/relationships/read")
            .map_err(|_| unavailable())?;
        let mut ids = BTreeSet::new();
        for relation in ["person", "workload"] {
            let mut cursor = String::new();
            loop {
                let mut request = serde_json::json!({
                    "consistency":{"fullyConsistent":true},
                    "relationshipFilter":{"resourceType":"board_tenant","optionalResourceId":self.account.as_str(),"optionalRelation":relation, "optionalSubjectFilter":{"subjectType":"board_identity"}},
                    "optionalLimit":100
                });
                if !cursor.is_empty() {
                    request["optionalCursor"] = serde_json::json!({"token":cursor});
                }
                let lines = self
                    .graph
                    .post(url.clone())
                    .bearer_auth(&self.graph_token)
                    .json(&request)
                    .send()
                    .await
                    .map_err(|_| unavailable())?
                    .error_for_status()
                    .map_err(|_| unavailable())?
                    .text()
                    .await
                    .map_err(|_| unavailable())?;
                let mut count = 0;
                let before = cursor.clone();
                for frame in serde_json::Deserializer::from_str(&lines).into_iter::<Frame>() {
                    let entry = frame.map_err(|_| unavailable())?.result;
                    let object = entry.relationship.subject.object;
                    if object.object_type != "board_identity" || object.object_id.is_empty() || object.object_id == "*"
                    {
                        return Err(unavailable());
                    }
                    ids.insert(object.object_id);
                    cursor = entry.after_result_cursor.token;
                    count += 1;
                }
                if count < 100 {
                    break;
                }
                if cursor.is_empty() || cursor == before {
                    return Err(unavailable());
                }
            }
        }
        Ok(ids)
    }
}
