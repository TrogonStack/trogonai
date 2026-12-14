use std::path::Path;

use serde_json::json;

use super::*;

#[test]
fn a_relative_path_lands_under_the_root() {
    assert_eq!(
        resolve(Path::new("/w"), "src/lib.rs"),
        Ok(PathBuf::from("/w/src/lib.rs"))
    );
}

#[test]
fn an_absolute_path_inside_the_root_is_kept() {
    assert_eq!(resolve(Path::new("/w"), "/w/a/b.txt"), Ok(PathBuf::from("/w/a/b.txt")));
}

#[test]
fn dots_resolve_by_their_components() {
    assert_eq!(
        resolve(Path::new("/w"), "./a/../b/./c.txt"),
        Ok(PathBuf::from("/w/b/c.txt"))
    );
}

#[test]
fn a_path_that_climbs_out_of_the_root_is_refused() {
    assert_eq!(
        resolve(Path::new("/w"), "../etc/passwd"),
        Err("../etc/passwd is outside the workspace".to_owned())
    );
    assert_eq!(
        resolve(Path::new("/w"), "/etc/passwd"),
        Err("/etc/passwd is outside the workspace".to_owned())
    );
    assert_eq!(
        resolve(Path::new("/w"), "/wx/file"),
        Err("/wx/file is outside the workspace".to_owned())
    );
}

#[test]
fn a_blank_path_is_refused() {
    assert_eq!(
        resolve(Path::new("/w"), " "),
        Err("`path` must not be empty".to_owned())
    );
}

#[test]
fn a_line_count_is_a_whole_number_of_at_least_one() {
    let arguments = json!({"none": null, "one": 1, "zero": 0, "text": "2"});
    let object = object("read", &arguments).expect("an object");

    assert_eq!(optional_line_count(object, "missing"), Ok(None));
    assert_eq!(optional_line_count(object, "none"), Ok(None));
    assert_eq!(optional_line_count(object, "one"), Ok(Some(1)));
    assert!(optional_line_count(object, "zero").is_err());
    assert!(optional_line_count(object, "text").is_err());
}

#[test]
fn arguments_that_are_not_an_object_are_refused() {
    assert_eq!(
        object("read", &json!("a.txt")),
        Err("read arguments must be an object".to_owned())
    );
}

#[test]
fn a_schema_names_its_properties_in_order_and_refuses_others() {
    let schema = object_schema(
        vec![path_property(), ("content", string_property("What to write."))],
        &["path", "content"],
    );

    assert_eq!(schema["required"], json!(["path", "content"]));
    assert_eq!(schema["additionalProperties"], json!(false));
    assert_eq!(schema["properties"]["path"]["type"], json!("string"));
    assert_eq!(schema["properties"]["content"]["description"], json!("What to write."));
}
