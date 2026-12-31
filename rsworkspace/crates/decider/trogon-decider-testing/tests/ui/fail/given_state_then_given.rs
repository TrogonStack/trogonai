#[path = "../common.rs"]
mod common;

use trogon_decider_testing::TestCase;

use common::{TestCommand, TestEvent, TestState};

fn main() {
    let given = TestCase::<TestCommand>::new().given_state(TestState::Missing);
    given.given([TestEvent::Registered]);
}
