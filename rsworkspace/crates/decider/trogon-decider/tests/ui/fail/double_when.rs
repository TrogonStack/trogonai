#[path = "../common.rs"]
mod common;

use trogon_decider::testing::TestCase;

use common::TestCommand;

fn main() {
    let decided = TestCase::<TestCommand>::new().given_no_history().when(TestCommand);
    decided.when(TestCommand);
}
