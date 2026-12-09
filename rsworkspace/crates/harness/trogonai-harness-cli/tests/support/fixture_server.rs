//! Loopback fixture servers that print their base URL and exit when stdin closes.
#![allow(clippy::unwrap_used)]

use std::io::{BufRead, BufReader};
use std::process::{Child, Command, Stdio};

/// A fixture server that ends with its test: dropping it kills the server on unwind, and the piped
/// stdin it holds closes when the test process dies, which the server takes as its signal to exit.
pub struct FixtureServer {
    child: Child,
    pub base: String,
}

impl FixtureServer {
    pub fn start(mut command: Command) -> Self {
        let mut child = command.stdin(Stdio::piped()).stdout(Stdio::piped()).spawn().unwrap();
        let mut base = String::new();
        BufReader::new(child.stdout.take().unwrap())
            .read_line(&mut base)
            .unwrap();
        Self {
            child,
            base: base.trim().to_owned(),
        }
    }
}

impl Drop for FixtureServer {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}
