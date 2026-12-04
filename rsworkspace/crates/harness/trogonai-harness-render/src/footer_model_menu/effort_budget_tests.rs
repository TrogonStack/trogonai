use super::*;
use crate::footer_render_input::{ModelMenuSource, model_menu_projection};
use trogonai_harness_types::ModelId;

#[test]
fn current_marker_is_independent_of_highlight_and_every_resized_budget_fits() {
    let model = ModelId::new("vendor/current-model-with-a-long-name").unwrap();
    let theme = RenderTheme::default();
    for budget in 0..26 {
        for width in [0, 1, 2, 8, 20, 40, 80] {
            let projection = model_menu_projection(ModelMenuSource {
                active: true,
                options: Some(ModelMenuOptionsProjection {
                    model: &model,
                    stage: ModelPickerStage::Effort,
                    labels: &["default", "high", "future-tier"],
                    selected_index: 2,
                    current: Some("high"),
                }),
                ..ModelMenuSource::default()
            });
            let rows = menu_row_count(projection, budget);
            assert!(rows <= budget);
            for index in 0..rows {
                let row = compose_model_menu_row(&theme, projection, index, width, rows);
                assert!(visible_width_ignoring_ansi(&row) <= usize::from(width));
            }
            if budget >= 5 && width >= 40 {
                let rendered = (0..rows)
                    .map(|index| compose_model_menu_row(&theme, projection, index, width, rows))
                    .collect::<Vec<_>>()
                    .join("\n");
                assert!(rendered.contains("high (current)"));
                assert!(!rendered.contains("future-tier (current)"));
            }
        }
    }
}
