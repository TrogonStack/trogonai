use super::super::*;

impl Machine {
    pub(super) fn execute_dp_imm(&mut self, decoded: Decoded, pc: u64, op: u32, next: u64) -> Result<u64, Fault> {
        let Decoded { dst, width, mask, .. } = decoded;
        let (dst, width) = (usize::from(dst), u32::from(width));
        let bad = || Fault::Instruction { pc, op };
        match op {
            _ if op & 0x1f00_0000 == 0x1000_0000 => {
                let imm = extend(u64::from(((op >> 5) & 0x7ffff) << 2 | ((op >> 29) & 3)), 21);
                let addr = if op >> 31 == 0 {
                    pc.wrapping_add(imm)
                } else {
                    (pc & !4095).wrapping_add(imm << 12)
                };
                self.cpu.write(dst, false, addr);
            }
            _ if op & 0x1f80_0000 == 0x1280_0000 => {
                let shift = ((op >> 21) & 3) * 16;
                if shift >= width {
                    return Err(bad());
                }
                let imm = u64::from((op >> 5) & 0xffff) << shift;
                let result = match (op >> 29) & 3 {
                    0 => !imm,
                    2 => imm,
                    3 => (self.cpu.read(dst, false) & !(0xffffu64 << shift)) | imm,
                    _ => return Err(bad()),
                };
                self.cpu.write(dst, false, result & mask);
            }
            _ => return Err(bad()),
        }
        Ok(next)
    }
}
