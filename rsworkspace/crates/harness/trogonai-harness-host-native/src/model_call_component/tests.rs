use futures_executor::block_on;
use trogonai_harness_host::model_call_plugin::{ConversationShape, Excerpt, MAX_EXCERPT_BYTES, MAX_EXCERPTS, fixture};
use trogonai_harness_types::{ModelId, ProviderUsage, StepId};

use super::*;

const CLOCKED: &str =
    r#"(component (import "wasi:clocks/monotonic-clock@0.3.0" (instance (export "now" (func (result u64))))))"#;

fn fixture() -> ModelCallComponent {
    ModelCallComponent::from_bytes(fixture::component()).expect("it loads")
}

fn index(call: u64) -> CallIndex {
    CallIndex {
        turn: 1,
        step: StepId::new(call),
        call,
        attempt: 1,
    }
}

fn before(call: u64) -> BeforeCall {
    BeforeCall {
        call: index(call),
        shape: ConversationShape::default(),
        excerpts: Vec::new(),
    }
}

fn after(call: u64, replaced: bool) -> AfterCall {
    AfterCall {
        call: index(call),
        model: ModelId::from_static("offline/model"),
        usage: ProviderUsage {
            input_tokens: Some(10),
            ..ProviderUsage::default()
        },
        replaced,
        reply_tool_calls: 0,
    }
}

#[test]
fn the_component_decides_each_call_in_a_fresh_instance() {
    let component = fixture();
    assert_eq!(block_on(component.before_call(before(12))), Ok(CallDecision::Keep));
    for _ in 0..2 {
        assert_eq!(
            block_on(component.before_call(before(2))),
            Ok(CallDecision::Append("plugin note".to_owned()))
        );
    }
    assert_eq!(block_on(component.before_call(before(3))), Ok(CallDecision::Abort));
}

#[test]
fn the_component_reads_the_shape_and_excerpts_it_is_given() {
    let component = fixture();
    let mut shaped = before(10);
    shaped.shape.messages = 4;
    shaped.shape.text_bytes = 20;
    assert_eq!(
        block_on(component.before_call(shaped)),
        Ok(CallDecision::Append("plugin note".to_owned()))
    );
    let mut excerpted = before(12);
    excerpted.excerpts.push(Excerpt {
        role: ExcerptRole::User,
        text: "hello".to_owned(),
    });
    assert_eq!(
        block_on(component.before_call(excerpted)),
        Ok(CallDecision::Append("saw excerpt".to_owned()))
    );
}

#[test]
fn invalid_answers_traps_and_exhausted_budgets_are_errors() {
    let component = fixture();
    assert_eq!(
        block_on(component.before_call(before(4))),
        Err(ModelCallPluginError::Output("too long"))
    );
    assert_eq!(
        block_on(component.before_call(before(7))),
        Err(ModelCallPluginError::Output("blank"))
    );
    assert_eq!(
        block_on(component.before_call(before(8))),
        Err(ModelCallPluginError::Output("control character"))
    );
    for call in [5, 6, 9] {
        assert!(matches!(
            block_on(component.before_call(before(call))),
            Err(ModelCallPluginError::Failed(_))
        ));
    }
    assert_eq!(block_on(component.before_call(before(12))), Ok(CallDecision::Keep));
}

#[test]
fn notices_after_a_call_are_validated() {
    let component = fixture();
    assert_eq!(
        block_on(component.after_call(after(1, false))),
        Ok(Some("observed".to_owned()))
    );
    assert_eq!(
        block_on(component.after_call(after(2, true))),
        Ok(Some("replaced".to_owned()))
    );
    assert_eq!(block_on(component.after_call(after(11, false))), Ok(None));
    assert_eq!(
        block_on(component.after_call(after(8, false))),
        Err(ModelCallPluginError::Output("control character"))
    );
    assert!(matches!(
        block_on(component.after_call(after(5, false))),
        Err(ModelCallPluginError::Failed(_))
    ));
}

#[test]
fn input_outside_the_bounds_never_reaches_the_guest() {
    let component = fixture();
    let excerpt = |role, length| Excerpt {
        role,
        text: "a".repeat(length),
    };
    for excerpts in [
        vec![excerpt(ExcerptRole::User, MAX_EXCERPT_BYTES + 1)],
        vec![excerpt(ExcerptRole::User, 1); MAX_EXCERPTS + 1],
    ] {
        let input = BeforeCall { excerpts, ..before(1) };
        assert!(matches!(
            block_on(component.before_call(input)),
            Err(ModelCallPluginError::Input(_))
        ));
    }
}

#[test]
fn a_component_that_asks_for_a_capability_is_refused() {
    let refused = ModelCallComponent::from_bytes(&wat::parse_str(CLOCKED).expect("valid component text"));
    assert!(matches!(refused, Err(ModelCallLoadError::Import(name)) if name.starts_with("wasi:clocks")));
}

#[test]
fn bytes_that_are_not_a_plugin_component_are_refused() {
    assert!(matches!(
        ModelCallComponent::from_bytes(CLOCKED.as_bytes()),
        Err(ModelCallLoadError::NotBinary)
    ));
    assert!(matches!(
        ModelCallComponent::from_bytes(&vec![0; COMPONENT_BYTES + 1]),
        Err(ModelCallLoadError::TooLarge)
    ));
    let empty = wat::parse_str("(component)").expect("valid component text");
    assert!(matches!(
        ModelCallComponent::from_bytes(&empty),
        Err(ModelCallLoadError::Component(_))
    ));
}

#[test]
fn a_component_file_loads() {
    let directory = tempfile::tempdir().expect("temporary directory");
    let path = directory.path().join("plugin.wasm");
    std::fs::write(&path, fixture::component()).expect("written");
    let component = ModelCallComponent::from_file(&path).expect("it loads");
    assert_eq!(block_on(component.before_call(before(3))), Ok(CallDecision::Abort));
}
