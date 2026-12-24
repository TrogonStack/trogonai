#![no_main]

use libfuzzer_sys::fuzz_target;
use trogonai_harness_fuzz::markdown_inline::check;

fuzz_target!(|data: &str| check(data));
