#[path = "../common.rs"]
mod common;

use trogon_decider::testing::TestCase;

use common::{TestCommand, TestDecisionError};

fn main() {
    let initial = TestCase::<TestCommand>::new();
    initial.then_error(TestDecisionError::AlreadyRegistered);
}
