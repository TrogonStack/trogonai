use std::convert::Infallible;
use trogon_decider::{Evolve, Terminal};

#[derive(Default)]
struct State;

impl Evolve<()> for State {
    type Error = Infallible;

    fn evolve(self, _: &()) -> Result<Self, Self::Error> {
        Ok(self)
    }
}

impl Terminal for State {
    type Outcome = Infallible;
}

fn main() {}
