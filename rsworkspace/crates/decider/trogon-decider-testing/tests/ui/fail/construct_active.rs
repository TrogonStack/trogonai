#[path = "../common.rs"]
mod common;

use common::TestState;
use trogon_decider::Active;

fn main() {
    let _ = Active::try_new(&TestState::Missing);
}
