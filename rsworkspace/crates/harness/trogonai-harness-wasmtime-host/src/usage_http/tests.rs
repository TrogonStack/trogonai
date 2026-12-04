//! Unit tests.

use trogonai_harness_usage::report::{ModelRow, Totals};

use super::result_json;

#[test]
fn a_result_row_serializes_to_the_bytes_the_json_macro_produced() {
    let row = ModelRow {
        model: "rust/test1".to_owned(),
        totals: Totals {
            request_count: 4,
            input_tokens: 100,
            output_tokens: 50,
            cache_read_tokens: 20,
            cache_write_tokens: 10,
            reasoning_tokens: 5,
            total_cost: 1.5,
            cache_hit_requests: 1.0,
            failed_requests: 2.0,
            ttft_weighted: 600.0,
            ttft_requests: 3,
            tps_weighted: 0.0,
            tps_requests: 0,
        },
    };
    assert_eq!(
        serde_json::to_string(&result_json(row)).expect("a row serializes"),
        concat!(
            r#"{"model":"rust/test1","request_count":4,"input_tokens":100,"output_tokens":50,"#,
            r#""cached_input_tokens":20,"cache_creation_input_tokens":10,"reasoning_tokens":5,"#,
            r#""total_cost":1.5,"cache_hit_pct":25.0,"http_failure_pct":50.0,"p90_ttft_ms":200.0,"#,
            r#""p90_tps":null}"#
        )
    );
}
