use super::super::*;

impl Machine {
    pub(super) fn execute_branch(&mut self, decoded: Decoded, pc: u64, op: u32, mut next: u64) -> Result<u64, Fault> {
        let Decoded { dst, src, mask, .. } = decoded;
        let (dst, src) = (usize::from(dst), usize::from(src));
        let bad = || Fault::Instruction { pc, op };
        match op {
            _ if op & 0x7c00_0000 == 0x1400_0000 => {
                if op >> 31 != 0 {
                    self.cpu.regs[30] = next;
                }
                next = pc.wrapping_add(extend(u64::from(op & 0x03ff_ffff) << 2, 28));
            }
            _ if matches!(op & 0xffff_fc1f, 0xd61f_0000 | 0xd63f_0000 | 0xd65f_0000) => {
                let addr = self.cpu.read(src, false);
                if op & 0xffff_fc1f == 0xd63f_0000 {
                    self.cpu.regs[30] = next;
                }
                next = addr;
            }
            _ if op & 0xff00_0010 == 0x5400_0000 => {
                if self.cpu.condition(op & 15) {
                    next = pc.wrapping_add(extend(u64::from((op >> 5) & 0x7ffff) << 2, 21));
                }
            }
            _ if op & 0x7e00_0000 == 0x3400_0000 => {
                if (self.cpu.read(dst, false) & mask != 0) == (op & (1 << 24) != 0) {
                    next = pc.wrapping_add(extend(u64::from((op >> 5) & 0x7ffff) << 2, 21));
                }
            }
            _ if op & 0x7e00_0000 == 0x3600_0000 => {
                let bit = (op >> 31) * 32 + ((op >> 19) & 31);
                if ((self.cpu.read(dst, false) >> bit) & 1 != 0) == (op & (1 << 24) != 0) {
                    next = pc.wrapping_add(extend(u64::from((op >> 5) & 0x3fff) << 2, 16));
                }
            }
            _ => return Err(bad()),
        }
        Ok(next)
    }
}
