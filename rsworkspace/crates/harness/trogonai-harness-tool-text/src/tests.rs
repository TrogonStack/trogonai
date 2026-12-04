extern crate std;

use super::*;

const SCHEMAS: [(&str, &str); 6] = [
    ("read_file", READ_FILE_SCHEMA),
    ("list_files", LIST_FILES_SCHEMA),
    ("glob_files", GLOB_FILES_SCHEMA),
    ("web_fetch", WEB_FETCH_SCHEMA),
    ("open_file", OPEN_FILE_SCHEMA),
    ("workspace_execute", WORKSPACE_EXECUTE_SCHEMA),
];

#[test]
fn every_shared_schema_is_a_json_object() {
    for (tool, schema) in SCHEMAS {
        let value: serde_json::Value =
            serde_json::from_str(schema).unwrap_or_else(|error| panic!("{tool} schema is not JSON: {error}"));
        assert_eq!(value["type"], "object", "{tool}");
    }
}

#[test]
fn the_list_path_description_is_the_one_its_schema_carries() {
    let schema: serde_json::Value = serde_json::from_str(LIST_FILES_SCHEMA).expect("JSON");
    assert_eq!(schema["properties"]["path"]["description"], LIST_FILES_PATH_DESCRIPTION);
}
