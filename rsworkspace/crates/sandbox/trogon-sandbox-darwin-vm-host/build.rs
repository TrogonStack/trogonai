use std::io::{self, Write};

#[cfg_attr(
    dylint_lib = "trogon_dylint_lints",
    allow(
        std_env_access,
        reason = "A build script reads the target environment Cargo and Bazel hand it; there is no injected environment to read through."
    )
)]
fn main() -> io::Result<()> {
    let mut directives = io::stdout().lock();
    writeln!(directives, "cargo:rerun-if-changed=native")?;
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("macos")
        || std::env::var("CARGO_CFG_TARGET_ARCH").as_deref() != Ok("aarch64")
    {
        return Ok(());
    }
    cc::Build::new()
        .file("native/compute.m")
        .file("native/virtio.m")
        .flag("-fobjc-arc")
        .flag("-fblocks")
        .compile("darwin_compute_device");
    for framework in ["Metal", "Foundation", "Virtualization"] {
        writeln!(directives, "cargo:rustc-link-lib=framework={framework}")?;
    }
    Ok(())
}
