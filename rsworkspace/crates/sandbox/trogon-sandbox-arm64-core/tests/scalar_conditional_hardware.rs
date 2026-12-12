use trogon_std::env::{ReadEnv, SystemEnv};

use std::error::Error;

use trogon_sandbox_arm64_core::Machine;

#[test]
#[ignore = "requires operator-provided batched firmware and hardware result records"]
fn scalar_conditional_full_hardware_corpus_matches_architectural_results() -> Result<(), Box<dyn Error>> {
    let image = std::fs::read(
        SystemEnv
            .var_os("SANDBOX_FP_CONDITIONAL_FIRMWARE")
            .ok_or("missing FP_CONDITIONAL firmware")?,
    )?;
    let expected = std::fs::read(
        SystemEnv
            .var_os("SANDBOX_FP_CONDITIONAL_EXPECTED")
            .ok_or("missing FP_CONDITIONAL hardware records")?,
    )?;
    assert_eq!(expected.len(), 540_672 * 32);
    let mut machine = Machine::boot(&image, 32).map_err(|error| format!("boot: {error:?}"))?;
    let mut output = Vec::new();
    let mut instructions = 0_u64;
    for batch in 0..32_000 {
        for _ in 0..4_096 {
            machine
                .instruction()
                .map_err(|error| format!("batch {batch}: {error:?}"))?;
            instructions += 1;
        }
        output.extend(machine.take_console());
        if output.len() >= expected.len() {
            break;
        }
    }
    assert_eq!(
        output.len(),
        expected.len(),
        "incomplete or excess architectural results"
    );
    if let Some(path) = SystemEnv.var_os("SANDBOX_FP_CONDITIONAL_ACTUAL") {
        std::fs::write(path, &output)?;
    }
    for (index, (actual, expected)) in output
        .as_chunks::<32>()
        .0
        .iter()
        .zip(expected.as_chunks::<32>().0.iter())
        .enumerate()
    {
        assert_eq!(actual, expected, "FP_CONDITIONAL hardware case {index}");
    }
    eprintln!(
        "FP_CONDITIONAL native core: 540672 architectural result/FPSR records, 0 skips, 0 mismatches, {instructions} instructions"
    );
    Ok(())
}
