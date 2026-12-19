use super::super::{dispatch::is_control_transfer, *};

impl Machine {
    pub(super) fn execute_branch_sys(&mut self, decoded: Decoded, pc: u64, op: u32, next: u64) -> Result<u64, Fault> {
        if is_control_transfer(op) {
            self.execute_branch(decoded, pc, op, next)
        } else {
            self.execute_sys(decoded, pc, op, next)
        }
    }
}
