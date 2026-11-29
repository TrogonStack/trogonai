#![no_main]

use libfuzzer_sys::fuzz_target;
use trogonai_harness_fuzz::command_lex::{Input, check};

fuzz_target!(|input: Input| check(&input));
