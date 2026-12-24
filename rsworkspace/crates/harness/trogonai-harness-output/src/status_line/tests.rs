use super::*;

fn line(model: &str, effort: &ReasoningEffort, items: StatuslineItems<'_>, width: u16) -> String {
    build_session_status_line(model, effort, true, items, width, 512)
}

#[test]
fn a_session_line_names_the_model_compactly_and_skips_what_it_was_not_told() {
    assert_eq!(
        line(
            "gateway/claude-opus-4-7",
            &ReasoningEffort::Auto,
            StatuslineItems::default(),
            80
        ),
        "opus 4-7"
    );
    assert_eq!(compact_model_label("openai/gpt-5"), "gpt-5");
}

#[test]
fn a_session_line_carries_effort_title_sandbox_context_plan_and_workspace_in_order() {
    let effort: ReasoningEffort = "high".parse().expect("a named effort");
    let items = StatuslineItems {
        workspace_label: "~/src/trogonai",
        git_branch: Some("main"),
        sandbox_label: Some("docker"),
        context_used: 12_000,
        context_total: Some(200_000),
        session_title: Some("Fix the parser"),
        plan_limit: Some("Go 5h 30%, resets in 2h"),
    };
    assert_eq!(
        line("m", &effort, items, 200),
        "m · high · Fix the parser · sandbox:docker · 12k/200k 6% · \
             Go 5h 30%, resets in 2h · ~/src/trogonai (main)"
    );
}

#[test]
fn a_session_line_never_exceeds_its_width_and_has_nothing_at_zero() {
    let items = StatuslineItems {
        workspace_label: "~/a/very/long/workspace/path/that/does/not/fit",
        session_title: Some("A title long enough to be clipped at thirty-two cells"),
        ..StatuslineItems::default()
    };
    for width in [1_u16, 10, 24, 40] {
        let built = line("model", &ReasoningEffort::Auto, items, width);
        assert!(visible_width(&built) <= usize::from(width), "{width}: {built}");
    }
    assert_eq!(line("model", &ReasoningEffort::Auto, items, 0), "");
}

#[test]
fn a_segment_that_would_overflow_the_byte_budget_is_left_out_whole() {
    // "model · fits" is 13 bytes: the separator's middle dot is two.
    let mut output = String::from("model");
    append_status_segment(&mut output, "fits", 13);
    append_status_segment(&mut output, "does not", 13);
    assert_eq!(output, "model · fits");
}
