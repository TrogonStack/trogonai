mod branch;
mod branch_sys;
mod dp_imm;
mod dp_reg;
mod load_store;
mod simd_fp;
mod sys;

use super::{dispatch::PrimaryClass, *};

impl Machine {
    pub(super) fn execute_fallback(&mut self, decoded: Decoded, pc: u64, op: u32, next: u64) -> Result<u64, Fault> {
        match PrimaryClass::from_opcode(op) {
            PrimaryClass::DpImm => self.execute_dp_imm(decoded, pc, op, next),
            PrimaryClass::BranchSys => self.execute_branch_sys(decoded, pc, op, next),
            PrimaryClass::LoadStore => self.execute_load_store(decoded, pc, op, next),
            PrimaryClass::DpReg => self.execute_dp_reg(decoded, pc, op, next),
            PrimaryClass::SimdFp => self.execute_simd_fp(decoded, pc, op, next),
            PrimaryClass::Other => Err(Fault::Instruction { pc, op }),
        }
    }
}
