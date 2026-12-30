#[path = "../common.rs"]
mod common;

use trogon_decider::testing::TestCase;

use common::TestCommand;

fn main() {
    let given = TestCase::<TestCommand>::new().given_no_history();
    given.given([]);
}
