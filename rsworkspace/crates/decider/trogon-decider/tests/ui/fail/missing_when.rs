#[path = "../common.rs"]
mod common;

use trogon_decider::testing::TestCase;

use common::{TestCommand, TestDecisionError};

fn main() {
    let given = TestCase::<TestCommand>::new().given_no_history();
    given.then_error(TestDecisionError::AlreadyRegistered);
}
