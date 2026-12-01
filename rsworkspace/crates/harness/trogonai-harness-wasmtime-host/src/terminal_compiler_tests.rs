//! Unit tests.

use std::io::Write as _;

use super::*;

const SIMPLE_COMPONENT: &str = r#"
        (component
          (core module $m
            (func (export "run") (result i32) (i32.const 7)))
          (core instance $i (instantiate $m))
          (func (export "run") (result u32)
            (canon lift (core func $i "run"))))
    "#;

const SIMD_COMPONENT: &str = r#"
        (component
          (core module $m
            (func (export "run") (result i32)
              (drop (v128.const i32x4 0 0 0 0))
              (i32.const 11)))
          (core instance $i (instantiate $m))
          (func (export "run") (result u32)
            (canon lift (core func $i "run"))))
    "#;

async fn run(engine: &Engine, component: &Component) -> anyhow::Result<u32> {
    let linker = Linker::new(engine);
    let mut store = store(engine, HostState::denied());
    let instance = linker.instantiate_async(&mut store, component).await?;
    let run = instance.get_typed_func::<(), (u32,)>(&mut store, "run")?;
    Ok(run.call_async(&mut store, ()).await?.0)
}

#[cfg(any(target_arch = "x86_64", target_arch = "aarch64"))]
#[tokio::test]
async fn a_supported_component_uses_winch_and_runs() -> anyhow::Result<()> {
    let bytes = wat::parse_str(SIMPLE_COMPONENT)?;
    let compiler = terminal_compiler_for(&bytes);
    assert_eq!(compiler, TerminalCompiler::Winch);
    let engine = compiler.engine()?;
    let component = load_terminal_component(&engine, &bytes, Path::new("supported.wasm"))?;
    assert_eq!(run(&engine, &component).await?, 7);
    Ok(())
}

#[cfg(any(target_arch = "x86_64", target_arch = "aarch64"))]
#[tokio::test]
async fn a_simd_component_falls_back_to_cranelift_and_runs() -> anyhow::Result<()> {
    let bytes = wat::parse_str(SIMD_COMPONENT)?;
    let compiler = terminal_compiler_for(&bytes);
    assert_eq!(compiler, TerminalCompiler::Cranelift);
    let engine = compiler.engine()?;
    let component = load_terminal_component(&engine, &bytes, Path::new("fallback.wasm"))?;
    assert_eq!(run(&engine, &component).await?, 11);
    Ok(())
}

#[tokio::test]
async fn replacing_the_file_after_selection_does_not_replace_the_compiled_input() -> anyhow::Result<()> {
    let mut input = tempfile::NamedTempFile::new()?;
    input.write_all(&wat::parse_str(SIMPLE_COMPONENT)?)?;
    let selected_bytes = std::fs::read(input.path())?;
    let compiler = terminal_compiler_for(&selected_bytes);
    let replacement = SIMPLE_COMPONENT.replace("i32.const 7", "i32.const 11");
    std::fs::write(input.path(), wat::parse_str(replacement)?)?;
    let engine = compiler.engine()?;
    let component = load_terminal_component(&engine, &selected_bytes, input.path())?;
    assert_eq!(run(&engine, &component).await?, 7);
    Ok(())
}
#[tokio::test]
async fn the_terminal_loader_still_refuses_forbidden_imports_on_fallback() -> anyhow::Result<()> {
    let input = SIMD_COMPONENT.replace(
        "(component",
        "(component (import \"wasi:filesystem/types@0.2.0\" (instance))",
    );
    let bytes = wat::parse_str(input)?;
    let compiler = terminal_compiler_for(&bytes);
    assert_eq!(compiler, TerminalCompiler::Cranelift);
    let engine = compiler.engine()?;
    let error = load_terminal_component(&engine, &bytes, Path::new("forbidden.wasm"))
        .expect_err("filesystem imports remain denied");
    assert!(format!("{error:#}").contains("imports forbidden interfaces: wasi:filesystem/"));
    Ok(())
}

#[cfg(any(target_arch = "x86_64", target_arch = "aarch64"))]
#[tokio::test]
async fn winch_interrupts_a_component_that_never_calls_the_host() -> anyhow::Result<()> {
    let bytes = wat::parse_str(
        r#"(component
              (core module $m
                (func (export "run") (loop br 0)))
              (core instance $i (instantiate $m))
              (func (export "run") (canon lift (core func $i "run"))))"#,
    )?;
    let compiler = terminal_compiler_for(&bytes);
    assert_eq!(compiler, TerminalCompiler::Winch);
    let engine = compiler.engine()?;
    let component = load_terminal_component(&engine, &bytes, Path::new("spinning.wasm"))?;
    let linker = Linker::new(&engine);
    let state = HostState::denied();
    let interruption = state.interruption();
    let mut store = store(&engine, state);
    let instance = linker.instantiate_async(&mut store, &component).await?;
    let run = instance.get_typed_func::<(), ()>(&mut store, "run")?;
    let _ticker = EpochTicker::start(&engine, Duration::from_millis(1));
    let stopper = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(30));
        interruption.interrupt();
    });
    let error = run
        .call_async(&mut store, ())
        .await
        .expect_err("the loop is interrupted");
    stopper.join().expect("the stopper finishes");
    assert!(format!("{error:#}").contains(INTERRUPTED), "{error:#}");
    Ok(())
}
