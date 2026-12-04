use std::cell::RefCell;

use super::*;

#[derive(Default)]
struct Capture(RefCell<Vec<(Option<WorkId>, Event)>>);

impl Observer for Capture {
    fn emit(&self, work: Option<&WorkId>, event: Event) {
        self.0.borrow_mut().push((work.cloned(), event));
    }
}

#[test]
fn a_call_dropped_unfinished_ends_once_as_cancelled() {
    let capture = Rc::new(Capture::default());
    let observation = Observation::new(capture.clone());

    drop(observation.begin_model(ModelPurpose::Agent, "m"));

    let events = capture.0.borrow();
    assert_eq!(events.len(), 2);
    assert!(matches!(
        events[1].1,
        Event::ModelEnd {
            end: ModelEnd::Cancelled,
            ..
        }
    ));
}

#[test]
fn retries_and_children_are_numbered_independently() {
    let capture = Rc::new(Capture::default());
    let observation = Observation::new(capture.clone());
    let first = observation.begin_model(ModelPurpose::Agent, "m");
    let second = observation.begin_model(ModelPurpose::Agent, "m");
    let child = observation.child(WorkId::new("r-work").expect("valid work id"));
    let child_call = child.begin_model(ModelPurpose::Agent, "m");

    assert_ne!(first.id, second.id);
    assert_eq!(child_call.id.get(), 1);
    assert_eq!(
        capture.0.borrow().last().and_then(|(work, _)| work.clone()),
        Some(WorkId::new("r-work").expect("valid work id"))
    );
}
