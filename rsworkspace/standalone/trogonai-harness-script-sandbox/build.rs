//! Rebuilds the guest when its WIT changes.

fn main() {
    println!("cargo:rerun-if-changed=../../wit/deps/trogonstack-trogonai-script-0.3.0");
}
