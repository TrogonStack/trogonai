use trogonai_harness_host::Tracer;
use trogonai_harness_input::PickerPolicy;

use super::*;

fn runtime_with_draft(text: &str) -> Runtime {
    let mut runtime = Runtime::new();
    runtime
        .editor_mut()
        .insert(&Tracer::disabled(), text, PickerPolicy::Clear);
    runtime
}

#[test]
fn project_mcp_prompt_waits_for_every_existing_modal_owner() {
    let base = ProjectMcpPromptInputState {
        active: true,
        ..ProjectMcpPromptInputState::default()
    };
    assert!(project_mcp_prompt_may_own_input(base));

    for blocked in [
        ProjectMcpPromptInputState {
            question_active: true,
            ..base
        },
        ProjectMcpPromptInputState {
            approval_active: true,
            ..base
        },
        ProjectMcpPromptInputState {
            subagent_active: true,
            ..base
        },
        ProjectMcpPromptInputState {
            menu_active: true,
            ..base
        },
        ProjectMcpPromptInputState {
            authentication_active: true,
            ..base
        },
        ProjectMcpPromptInputState { active: false, ..base },
    ] {
        assert!(!project_mcp_prompt_may_own_input(blocked));
    }
}

#[test]
fn ctrl_p_opens_on_an_empty_borrow_and_escape_restores_the_draft() {
    let mut runtime = runtime_with_draft("keep this draft");
    let mut opened = false;

    let outcome = toggle_model_picker_shortcut(
        &mut runtime,
        false,
        ModelPickerShortcutBlockers::default(),
        || {
            opened = true;
            Ok::<_, ()>(())
        },
        || {},
    )
    .expect("catalog opens");

    assert_eq!(outcome, ModelPickerShortcutOutcome::Opened);
    assert!(opened);
    assert_eq!(runtime.editor().composer().text(), "");
    assert!(exit_borrowed_model_picker(&mut runtime, || {}));
    assert_eq!(runtime.editor().composer().text(), "keep this draft");
}

#[test]
fn ctrl_p_toggles_an_open_catalog_closed_and_restores_the_draft() {
    let mut runtime = runtime_with_draft("toggle draft");
    runtime.stash_model_picker_draft();
    let mut closed = false;

    let outcome = toggle_model_picker_shortcut(
        &mut runtime,
        true,
        ModelPickerShortcutBlockers::default(),
        || Ok::<_, ()>(()),
        || closed = true,
    )
    .expect("catalog closes");

    assert_eq!(outcome, ModelPickerShortcutOutcome::Closed);
    assert!(closed);
    assert_eq!(runtime.editor().composer().text(), "toggle draft");
}

#[test]
fn every_modal_owner_blocks_ctrl_p_without_touching_the_draft() {
    let blockers = [
        ModelPickerShortcutBlockers {
            menu_active: true,
            ..ModelPickerShortcutBlockers::default()
        },
        ModelPickerShortcutBlockers {
            skills_active: true,
            ..ModelPickerShortcutBlockers::default()
        },
        ModelPickerShortcutBlockers {
            session_active: true,
            ..ModelPickerShortcutBlockers::default()
        },
        ModelPickerShortcutBlockers {
            mcp_active: true,
            ..ModelPickerShortcutBlockers::default()
        },
        ModelPickerShortcutBlockers {
            authentication_active: true,
            ..ModelPickerShortcutBlockers::default()
        },
        ModelPickerShortcutBlockers {
            full_transcript_active: true,
            ..ModelPickerShortcutBlockers::default()
        },
        ModelPickerShortcutBlockers {
            decision_active: true,
            ..ModelPickerShortcutBlockers::default()
        },
    ];

    for blocker in blockers {
        let mut runtime = runtime_with_draft("undisturbed");
        let outcome = toggle_model_picker_shortcut(
            &mut runtime,
            false,
            blocker,
            || -> Result<(), ()> { panic!("blocked shortcut must not open") },
            || panic!("blocked shortcut must not close"),
        )
        .expect("blocking is not an error");
        assert_eq!(outcome, ModelPickerShortcutOutcome::Blocked);
        assert_eq!(runtime.editor().composer().text(), "undisturbed");
        assert!(!runtime.model_picker_draft_is_stashed());
    }
}

#[test]
fn open_failure_closes_the_borrow_and_restores_the_draft() {
    let mut runtime = runtime_with_draft("fragile draft");

    assert_eq!(
        toggle_model_picker_shortcut(
            &mut runtime,
            false,
            ModelPickerShortcutBlockers::default(),
            || Err("open failed"),
            || {},
        ),
        Err("open failed")
    );
    assert_eq!(runtime.editor().composer().text(), "fragile draft");
    assert!(!runtime.model_picker_draft_is_stashed());
}

#[test]
fn selection_failure_still_closes_and_restores_the_draft() {
    let mut runtime = runtime_with_draft("fragile draft");
    runtime.stash_model_picker_draft();
    let mut closed = false;

    assert_eq!(
        submit_borrowed_model_picker(&mut runtime, "model", |_| Err("apply failed"), || closed = true,),
        Err("apply failed")
    );
    assert!(closed);
    assert_eq!(runtime.editor().composer().text(), "fragile draft");
    assert!(!runtime.model_picker_draft_is_stashed());
}

#[test]
fn model_catalog_query_rejects_image_attachment() {
    assert!(!model_catalog_allows_image_attachment(true));
    assert!(model_catalog_allows_image_attachment(false));
}
