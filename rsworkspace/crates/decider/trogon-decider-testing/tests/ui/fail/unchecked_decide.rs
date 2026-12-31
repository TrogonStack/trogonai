#[path = "../common.rs"]
mod common;

use common::{TestCommand, TestState};
use trogon_decider::Decider;

fn main() {
    let _ = TestCommand::decide(&TestState::Present, &TestCommand);
}
