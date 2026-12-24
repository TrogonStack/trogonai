//! Model search rows use the same ranked projection as selection and completion.

#![allow(clippy::panic, clippy::unwrap_used)]

use trogonai_harness_gateway::Capabilities;
use trogonai_harness_render::facade::RenderTheme;
use trogonai_harness_render::footer_model_menu::{compose_model_menu_row, menu_row_count};
use trogonai_harness_render::footer_render_input::{
    ModelMenuItem, ModelMenuLoadState, ModelMenuSource, model_menu_projection,
};
use trogonai_harness_types::ModelId;

#[test]
fn rendered_model_rows_include_abbreviations_in_rank_order() {
    let ids = [
        "openai/gpt-4.5-preview",
        "openai/gpt-5",
        "acme/gpt5-lite",
        "acme/gpt5-pro",
    ];
    let items: Vec<_> = ids
        .iter()
        .map(|id| ModelMenuItem {
            id: ModelId::new(*id).unwrap(),
            capabilities: Capabilities::for_model(id),
        })
        .collect();
    let projection = model_menu_projection(ModelMenuSource {
        active: true,
        load_state: ModelMenuLoadState::Ready,
        items: &items,
        query: "gpt5",
        selected_index: 2,
        ..ModelMenuSource::default()
    });
    assert_eq!(projection.filtered_item_count(), 4);
    assert_eq!(
        projection.item_at(projection.selected_index).unwrap().id.as_str(),
        "openai/gpt-5"
    );
    let row_count = menu_row_count(projection, 20);
    let rows = (0..row_count)
        .map(|index| compose_model_menu_row(&RenderTheme::default(), projection, index, 100, row_count))
        .collect::<Vec<_>>();
    let rendered = rows.join("\n");
    let expected = [
        "acme/gpt5-lite",
        "acme/gpt5-pro",
        "openai/gpt-5",
        "openai/gpt-4.5-preview",
    ];
    let positions = expected.map(|id| {
        rendered
            .find(id)
            .unwrap_or_else(|| panic!("missing {id} in {rendered:?}"))
    });
    assert!(positions.windows(2).all(|pair| pair[0] < pair[1]), "{rendered:?}");
    for (index, id) in expected.into_iter().enumerate() {
        assert_eq!(projection.item_at(index).unwrap().id.as_str(), id);
    }
}
