//! The agent definition the harness ships, served as a component.
//!
//! An agent component imports `trogonstack:trogonai/definitions`. Composing
//! this component into it answers that import with the shipped text, so the
//! composed component runs the shipped prompt with no host source at all.

/// A name outside the shape the `definitions` interface allows.
#[cfg(any(target_arch = "wasm32", test))]
#[derive(Debug, PartialEq, Eq)]
struct InvalidName;

/// What `definitions.get` answers for `name`: the interface refuses a
/// malformed name rather than calling it absent.
#[cfg(any(target_arch = "wasm32", test))]
fn served(name: &str) -> Result<Option<&'static str>, InvalidName> {
    if !trogonai_harness_agent_definition::is_definition_name(name) {
        return Err(InvalidName);
    }
    Ok(trogonai_harness_agent_definition::builtin_text(name))
}

#[cfg(test)]
mod tests;

#[cfg(target_arch = "wasm32")]
#[allow(unsafe_code, reason = "wit-bindgen generates the component's export glue")]
mod guest {
    wit_bindgen::generate!({
        path: "../../../wit",
        world: "trogonstack:trogonai/builtin-definitions",
        generate_all,
    });

    use exports::trogonstack::trogonai::definitions::{DefinitionError, Guest};

    struct Component;

    impl Guest for Component {
        async fn get(name: String) -> Result<Option<String>, DefinitionError> {
            super::served(&name)
                .map(|text| text.map(str::to_owned))
                .map_err(|super::InvalidName| DefinitionError::InvalidName)
        }
    }

    export!(Component);
}
