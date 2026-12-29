use std::convert::Infallible;
use trogon_decider::{DeciderState, Evolve};

#[derive(Default)]
struct State;

impl Evolve<()> for State {
    type Error = Infallible;

    fn evolve(self, _: &()) -> Result<Self, Self::Error> {
        Ok(self)
    }
}

impl DeciderState<()> for State {}

fn main() {}
