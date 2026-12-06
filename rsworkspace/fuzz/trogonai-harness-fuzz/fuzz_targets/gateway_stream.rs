#![no_main]

use libfuzzer_sys::fuzz_target;
use trogonai_harness_fuzz::gateway_stream::{Input, check};

fuzz_target!(|input: Input| check(&input));
