use std::sync::Mutex;

use super::*;

#[derive(Default)]
struct Attempts(Mutex<Vec<u32>>);

impl ReviewCallJournal for Attempts {
    fn record(&self, call: ReviewCall<'_>) {
        self.0.lock().expect("attempts").push(call.attempt.get());
    }
}

fn call(model: &ModelId) -> ReviewCall<'_> {
    ReviewCall {
        model,
        attempt: NonZeroU32::MIN,
        started_at: SystemTime::UNIX_EPOCH,
        outcome: ReviewCallOutcome::Abandoned,
    }
}

#[test]
fn an_unrecorded_review_writes_nowhere_and_a_recorded_one_reaches_its_journal() {
    let model = ModelId::new("openai/gpt-5").expect("a model id");
    ReviewCalls::unrecorded().record(call(&model));

    let journal = Attempts::default();
    ReviewCalls::recorded_in(&journal).record(call(&model));

    assert_eq!(*journal.0.lock().expect("attempts"), vec![1]);
}

#[test]
fn two_handles_are_equal_only_when_they_name_the_same_journal() {
    let one = Attempts::default();
    let other = Attempts::default();

    assert_eq!(ReviewCalls::recorded_in(&one), ReviewCalls::recorded_in(&one));
    assert_ne!(ReviewCalls::recorded_in(&one), ReviewCalls::recorded_in(&other));
    assert_ne!(ReviewCalls::recorded_in(&one), ReviewCalls::unrecorded());
}
