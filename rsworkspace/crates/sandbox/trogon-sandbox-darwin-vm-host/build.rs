fn main() {
    println!("cargo:rerun-if-changed=native");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("macos")
        || std::env::var("CARGO_CFG_TARGET_ARCH").as_deref() != Ok("aarch64")
    {
        return;
    }
    cc::Build::new()
        .file("native/compute.m")
        .file("native/virtio.m")
        .flag("-fobjc-arc")
        .flag("-fblocks")
        .compile("darwin_compute_device");
    for framework in ["Metal", "Foundation", "Virtualization"] {
        println!("cargo:rustc-link-lib=framework={framework}");
    }
}
