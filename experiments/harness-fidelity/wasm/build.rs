use std::{env, fs, path::PathBuf, process::Command};

const EVENTS: &str = r#"
  - directory: proto
    paths:
      - proto/trogonai/session/sessions/v1alpha1/tool_call_requested.proto
      - proto/trogonai/session/sessions/v1alpha1/tool_call_denied.proto
      - proto/trogonai/session/sessions/v1alpha1/tool_call_started.proto
      - proto/trogonai/session/sessions/v1alpha1/tool_call_completed.proto
      - proto/trogonai/session/sessions/v1alpha1/tool_call_failed.proto
      - proto/trogonai/session/sessions/v1alpha1/file_changed.proto
      - proto/trogonai/session/sessions/replay/v1alpha1
"#;

const SETTINGS: &str = "  - directory: experiments/harness-fidelity/wasm/proto";

const PLUGINS: &str = r#"
plugins:
  - local: [.config/mise/lib/proto-plugin, protoc-gen-buffa]
    out: wire
    include_imports: true
    strategy: all
    opt: [json=true, unknown_fields=false, views=false, exclude_package=.buf.validate]
  - local: [.config/mise/lib/proto-plugin, protoc-gen-buffa-packaging]
    out: wire
    include_imports: true
    strategy: all
    opt: [exclude_package=.buf.validate]
"#;

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let root = PathBuf::from(env::var("CARGO_MANIFEST_DIR")?).join("../../..");
    let out = PathBuf::from(env::var("OUT_DIR")?);
    for input in [
        "proto",
        "experiments/harness-fidelity/wasm/proto",
        ".config/mise/config.toml",
        ".config/mise/lib/proto-plugin",
    ] {
        println!("cargo:rerun-if-changed={}", root.join(input).display());
    }
    for (inputs, destination) in [(EVENTS, out.clone()), (SETTINGS, out.join("settings"))] {
        let template = format!("version: v2\ninputs:\n{inputs}\n{PLUGINS}");
        let status = Command::new("buf")
            .current_dir(&root)
            .args(["generate", "--template", &template, "-o"])
            .arg(&destination)
            .status()?;
        if !status.success() {
            return Err("trial protobuf generation failed".into());
        }
        fs::write(destination.join("bindings.rs"), "mod wire;\n")?;
    }
    Ok(())
}
