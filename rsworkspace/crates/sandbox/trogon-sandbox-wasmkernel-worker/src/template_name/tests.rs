use super::*;

#[test]
fn a_name_a_lease_can_give_is_taken() {
    for name in ["alpine", "alpine:3.24", "registry.example/team/alpine:3.24"] {
        assert_eq!(
            name.parse::<TemplateName>().map(|name| name.to_string()),
            Ok(name.to_owned())
        );
    }
}

#[test]
fn a_name_no_lease_can_give_is_refused() {
    for name in ["", ":3.24", "al pine", "alpine\n", "registry.example/"] {
        assert_eq!(name.parse::<TemplateName>(), Err(TemplateNameError), "{name:?}");
    }
}
