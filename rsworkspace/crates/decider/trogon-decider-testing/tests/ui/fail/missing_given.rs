#[path = "../common.rs"]
mod common;

use trogon_decider_testing::TestCase;

use common::TestCommand;

fn main() {
    TestCase::<TestCommand>::new().when(TestCommand);
}
