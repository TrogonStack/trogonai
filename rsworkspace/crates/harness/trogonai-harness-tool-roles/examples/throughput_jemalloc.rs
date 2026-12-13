//! #2471 throughput driver.
#[global_allocator]
static GLOBAL: tikv_jemallocator::Jemalloc = tikv_jemallocator::Jemalloc;
#[path = "throughput/driver.rs"]
mod driver;
fn main() {
    driver::main();
}
