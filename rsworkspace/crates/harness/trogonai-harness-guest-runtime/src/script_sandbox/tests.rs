use std::time::Duration;

use super::*;

#[test]
fn every_wit_stop_reads_as_the_same_script_stop() {
    let pairs = [
        (wit::ScriptStop::Threw("x".into()), ScriptStopError::Threw("x".into())),
        (wit::ScriptStop::OutOfFuel, ScriptStopError::OutOfFuel),
        (wit::ScriptStop::OutOfMemory, ScriptStopError::OutOfMemory),
        (wit::ScriptStop::DeadlineExceeded, ScriptStopError::DeadlineExceeded),
        (wit::ScriptStop::Cancelled, ScriptStopError::Cancelled),
        (wit::ScriptStop::InvalidResult, ScriptStopError::InvalidResult),
        (wit::ScriptStop::Engine("y".into()), ScriptStopError::Engine("y".into())),
    ];
    for (wit, expected) in pairs {
        assert_eq!(stop_from_wit(wit), expected);
    }
}

#[test]
fn a_search_request_keeps_every_field_the_program_set() {
    let read = request_from_wit(wit::ScriptRequest::SearchTools(wit::ToolSearch {
        query: "issues".to_owned(),
        server: Some("tracker".to_owned()),
        limit: 3,
        detail: wit::SearchDetail::Schema,
    }));

    assert_eq!(
        read,
        ScriptRequest::SearchTools(ToolSearch {
            query: "issues".to_owned(),
            server: Some("tracker".to_owned()),
            limit: 3,
            detail: SearchDetail::Schema,
        })
    );
}

#[test]
fn limits_cross_to_the_host_in_its_units() {
    let limits = ScriptLimits::new(Duration::from_secs(2), 7, 1 << 20).expect("non-zero limits");

    let crossed = limits_to_wit(limits);

    assert_eq!(
        (crossed.deadline_ms, crossed.fuel, crossed.memory_bytes),
        (2_000, 7, 1 << 20)
    );
}
