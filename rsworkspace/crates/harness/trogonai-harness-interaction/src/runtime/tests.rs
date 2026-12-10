use trogonai_harness_host::Tracer;
use trogonai_harness_host::trace::ScopeFilter;
use trogonai_harness_input::PickerPolicy;

use super::*;

fn tracer() -> Tracer {
    Tracer::disabled().with_scopes(ScopeFilter::configured(None))
}

#[test]
fn a_new_runtime_has_nothing_typed_and_no_menu_open() {
    let runtime = Runtime::new();

    assert!(runtime.editor().composer().text().is_empty());
    assert!(runtime.slash_menu_categories());
    assert!(!runtime.help_menu().is_active());
}

#[test]
fn what_is_typed_reaches_the_composer_through_the_runtime() {
    let tracer = tracer();
    let mut runtime = Runtime::new();

    runtime.editor_mut().insert(&tracer, "draft", PickerPolicy::Clear);

    assert_eq!(runtime.editor().composer().text(), "draft");
}

#[test]
fn a_clear_reaches_the_composer_and_leaves_an_open_menu_alone() {
    let tracer = tracer();
    let mut runtime = Runtime::new();
    runtime.editor_mut().insert(&tracer, "draft", PickerPolicy::Clear);
    runtime.help_menu_mut().open();

    runtime.resetting().clear_current(&tracer);

    assert!(runtime.editor().composer().text().is_empty());
    assert!(runtime.help_menu().is_active());
}

#[test]
fn a_boundary_stops_undo_from_walking_past_it() {
    let tracer = tracer();
    let mut runtime = Runtime::new();
    runtime.editor_mut().insert(&tracer, "draft", PickerPolicy::Clear);

    runtime.history_boundary();

    assert!(!runtime.editor_mut().undo(&tracer));
    assert_eq!(runtime.editor().composer().text(), "draft");
}
