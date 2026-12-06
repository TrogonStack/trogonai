//! The agent definition the harness ships, served as a component.
//!
//! An agent component imports `trogonstack:trogonai/definitions`. Composing
//! this component into it answers that import with the shipped text, so the
//! composed component runs the shipped prompt with no host source at all.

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
            Ok(trogonai_harness_agent_definition::builtin_text(&name).map(str::to_owned))
        }
    }

    export!(Component);
}
