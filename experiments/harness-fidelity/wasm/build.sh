#!/bin/sh
set -eu
cd "$(dirname "$0")"
cargo build --locked --target wasm32-unknown-unknown --workspace
out=target/wasm32-unknown-unknown/debug
for name in composition_trial trial_provider composition_utility; do
    wasm-tools component new "$out/$name.wasm" -o "$out/$name.component.wasm"
done
wac plug "$out/composition_trial.component.wasm" --plug "$out/trial_provider.component.wasm" --plug "$out/composition_utility.component.wasm" -o "$out/linked.wasm"
wasm-tools validate "$out/linked.wasm"
wasm-tools component wit "$out/linked.wasm"

cargo build --locked --target wasm32-unknown-unknown -p composition-trial --features hosted
wasm-tools component new "$out/composition_trial.wasm" -o "$out/hosted.component.wasm"
wac plug "$out/hosted.component.wasm" --plug "$out/trial_provider.component.wasm" --plug "$out/composition_utility.component.wasm" -o "$out/hosted.wasm"
wasm-tools validate "$out/hosted.wasm"
wasm-tools component wit "$out/hosted.wasm"
