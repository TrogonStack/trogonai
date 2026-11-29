//! The standalone context gate follows the same trusted-note contract as Registry.

use trogonai_harness_agent::context_contract::{DeliveryState, ProviderContext};
use trogonai_harness_agent::context_gate::commit_selected_context;
use trogonai_harness_types::Message;
use trogonai_harness_types::context_note::ContextSourceStamp;
use trogonai_harness_types::hash::ContentHash;

#[test]
fn the_standalone_gate_preserves_initial_instructions_and_retains_a_typed_note_once() {
    let initial = vec![Message::system("initial instructions")];
    let mut prefix = initial.clone();
    let stamp = ContextSourceStamp {
        source: "/workspace/src/AGENTS.md".into(),
        revision: ContentHash::of(b"admitted rules"),
    };
    let mut selected = ProviderContext {
        content: Some("admitted rules".into()),
        source_stamps: vec![stamp.clone()],
        delivered_sources: vec![stamp.source.clone()],
        ..ProviderContext::default()
    };
    let mut delivery = DeliveryState::default();
    commit_selected_context(&mut prefix, &mut delivery, &mut selected);
    commit_selected_context(&mut prefix, &mut delivery, &mut selected);
    assert_eq!(prefix, initial);
    assert_eq!(delivery.pending_notes.len(), 1);
    assert_eq!(delivery.pending_notes[0].sources, [stamp]);
    assert_eq!(delivery.pending_notes[0].text, "admitted rules");
}
