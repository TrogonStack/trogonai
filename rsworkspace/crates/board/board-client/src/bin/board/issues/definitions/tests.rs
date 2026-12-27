use super::*;
use serde_json::json;

#[test]
fn create_allocates_canonical_catalog_ids_and_preserves_supplied_options() -> Result<()> {
    for kind in ["singleSelect", "multiSelect"] {
        let existing = new_tenant_option_id();
        let request = create_request(serde_json::from_value(json!({
            "name": "Platforms",
            "field": { (kind): {"options": [{"name": "Web"}, {"id": existing, "name": "Mobile"}]} }
        }))?);
        let body = serde_json::to_value(&request)?;
        let options = &body["definition"]["field"][kind]["options"];
        assert_eq!(request.if_revision, 0);
        assert_eq!(body["definition"]["id"], request.id);
        assert_eq!(options[1]["id"], existing);
        let option = options[0]["id"].as_str().unwrap();
        assert_ne!(option, existing);
        for (id, prefix) in [(request.id.as_str(), "def_"), (option, "opt_")] {
            let suffix = id.strip_prefix(prefix).unwrap();
            assert_eq!(suffix.parse::<ulid::Ulid>()?.to_string().to_ascii_lowercase(), suffix);
        }
    }
    Ok(())
}
