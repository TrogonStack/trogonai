mod descriptor;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    connectrpc_build::Config::new()
        .files(&[descriptor::CONTRACT])
        .descriptor_set(descriptor::board_descriptor()?)
        .include_file("_connectrpc.rs")
        .compile()?;
    Ok(())
}
