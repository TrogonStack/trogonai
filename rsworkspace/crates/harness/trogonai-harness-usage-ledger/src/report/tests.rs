use super::*;
use trogonai_harness_types::gateway::GenerationId;

fn at(millis: i64) -> UnixMillis {
    UnixMillis::new(millis)
}

#[test]
fn a_marker_and_an_incident_are_refused_before_the_epoch() {
    let id = GenerationId::parse("gen_01ARZ3NDEKTSV4RRFFQ69G5FAV").expect("an id");
    assert!(
        PendingMarker {
            id: id.clone(),
            observed_at: at(0),
        }
        .is_valid()
    );
    assert!(
        !PendingMarker {
            id,
            observed_at: at(-1),
        }
        .is_valid()
    );
    assert!(
        Incident {
            occurred_at: at(0),
            kind: IncidentKind::Pending,
        }
        .is_valid()
    );
    assert!(
        !Incident {
            occurred_at: at(-1),
            kind: IncidentKind::Incomplete,
        }
        .is_valid()
    );
}
