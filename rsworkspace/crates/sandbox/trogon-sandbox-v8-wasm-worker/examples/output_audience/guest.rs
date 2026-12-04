//! Compile for wasm32-wasip2. The host supplies one read-only report directory.
use std::error::Error;
use std::fs;

fn main() -> Result<(), Box<dyn Error>> {
    let report = fs::read_to_string("/input/amounts.txt")?;
    let mut total = 0_u64;
    for line in report.lines() {
        total = total.checked_add(line.parse()?).ok_or("report total overflow")?;
    }
    println!("Total: {total}");
    Ok(())
}
