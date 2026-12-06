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

#[test]
fn composer_stash_view_round_trips_the_runtime_draft() {
    let tracer = tracer();
    let mut runtime = Runtime::new();
    runtime.editor_mut().insert(&tracer, "typed draft", PickerPolicy::Clear);

    runtime.stash_model_picker_draft();

    assert!(runtime.model_picker_draft_is_stashed());
    assert!(runtime.editor().composer().text().is_empty());
    runtime
        .editor_mut()
        .insert(&tracer, "catalog query", PickerPolicy::Clear);

    assert!(runtime.restore_model_picker_draft());
    assert!(!runtime.model_picker_draft_is_stashed());
    assert_eq!(runtime.editor().composer().text(), "typed draft");
}

#[test]
fn a_stranded_stash_is_restored_before_the_composer_is_borrowed_again() {
    let tracer = tracer();
    let mut runtime = Runtime::new();
    runtime
        .editor_mut()
        .insert(&tracer, "original draft", PickerPolicy::Clear);
    runtime.stash_model_picker_draft();
    runtime
        .editor_mut()
        .insert(&tracer, "stranded query", PickerPolicy::Clear);

    runtime.stash_model_picker_draft();
    assert!(runtime.editor().composer().text().is_empty());

    assert!(runtime.restore_model_picker_draft());
    assert_eq!(runtime.editor().composer().text(), "original draft");
}
