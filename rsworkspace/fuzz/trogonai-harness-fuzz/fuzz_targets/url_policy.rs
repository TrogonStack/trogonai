#![no_main]

use libfuzzer_sys::fuzz_target;
use trogonai_harness_fuzz::url_policy::{Input, check};

fuzz_target!(|input: Input| check(&input));
