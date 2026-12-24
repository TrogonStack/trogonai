#[cfg_attr(
    dylint_lib = "trogon_dylint_lints",
    allow(debug_remnants, reason = "the coverage test reads this line from the child's stdout")
)]
fn main() {
    println!("child exercised");
}
