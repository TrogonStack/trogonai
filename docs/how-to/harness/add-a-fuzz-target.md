# Add a fuzz target

A target is a property checked on generated input, run by the fuzzer and
replayed from committed seeds by `harness:fuzz-check`. The `CI Harness` workflow
runs that task on pull requests that touch the fuzz crate. For the model behind it, see [How fuzzing works](/architecture/harness/fuzzing). `url_policy` is a
compact example to copy from.

## Write the property

Create `rsworkspace/fuzz/trogonai-harness-fuzz/src/<target>.rs` with an input type, the property, and a `check`
that runs the property on one input:

```rust
use arbitrary::Arbitrary;

#[derive(Debug, Clone, Arbitrary)]
pub struct Input {
    // fields the property needs
}

pub fn check(input: &Input) {
    // build the value under test from `input` and assert the property
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn seeds_pass_every_property() {
        crate::seeds::replay("<target>", check);
    }
}
```

Declare it in `rsworkspace/fuzz/trogonai-harness-fuzz/src/lib.rs`:

```rust
pub mod <target>;
```

## Add the fuzzer entry point

Create `rsworkspace/fuzz/trogonai-harness-fuzz/fuzz_targets/<target>.rs`:

```rust
#![no_main]

use trogonai_harness_fuzz::<target>::{Input, check};
use libfuzzer_sys::fuzz_target;

fuzz_target!(|input: Input| check(&input));
```

Register it in `rsworkspace/fuzz/trogonai-harness-fuzz/Cargo.toml`:

```toml
[[bin]]
name = "<target>"
path = "fuzz_targets/<target>.rs"
test = false
doc = false
bench = false
```

## Add starting seeds

`seeds_pass_every_property` fails until `rsworkspace/fuzz/trogonai-harness-fuzz/seeds/<target>/` holds at least
one file. Let the fuzzer find a starting set, then keep a few small ones:

```sh
FUZZ_TARGET=<target> FUZZ_SECONDS=60 mise run harness:fuzz-run
FUZZ_TARGET=<target> mise run harness:fuzz-minimize
mkdir -p rsworkspace/fuzz/trogonai-harness-fuzz/seeds/<target>
ls -S -r rsworkspace/fuzz/trogonai-harness-fuzz/corpus/<target>
```

Copy a handful of the listed files into `rsworkspace/fuzz/trogonai-harness-fuzz/seeds/<target>/`, choosing ones
that reach different parts of the code. Then replay them:

```sh
mise exec -- cargo test --manifest-path rsworkspace/fuzz/trogonai-harness-fuzz/Cargo.toml <target>::tests::seeds_pass_every_property
```

## Include it in the task runs

Add `<target>` to the target list in `.config/mise/tasks/harness/fuzz`. Add a
row for it to the
[fuzzing reference](/reference/harness/fuzzing#targets).

Runs use `-max_len=4096`. A target whose inputs need more room, as the Markdown
targets do, gets its own value in the `case` on the target in
`.config/mise/tasks/harness/fuzz-run`.
