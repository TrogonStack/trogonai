wit_bindgen::generate!({
    path: "../../wit",
    world: "worker",
    generate_all,
});

use durable::nats::workflow::{call, checkpoint, restore_checkpoint};

struct Counter;

const ENTRIES: i64 = 200;

impl Guest for Counter {
    fn run(interval: i64) -> i64 {
        let mut value = restore_checkpoint().unwrap_or_default();
        while value < ENTRIES {
            value = call("advance", value);
            if value < ENTRIES && interval > 0 && value % interval == 0 {
                checkpoint(value);
            }
        }
        value
    }
}

export!(Counter);
