use super::super::*;

impl Machine {
    pub(super) fn execute_load_store(&mut self, decoded: Decoded, pc: u64, op: u32, next: u64) -> Result<u64, Fault> {
        let Decoded { dst, src, other, .. } = decoded;
        let (dst, src, other) = (usize::from(dst), usize::from(src), usize::from(other));
        let bad = || Fault::Instruction { pc, op };
        if op & 0x3b00_0000 == 0x3900_0000 {
            self.execute_unsigned_offset(op, src, dst)?;
            return Ok(next);
        }
        match op {
            _ if op & 0x3fff_fc00 == 0x38bf_c000 || op & 0x3f20_0c00 == 0x1900_0000 => self.rcpc_transfer(op)?,
            _ if op & 0x3f20_0c00 == 0x3820_0000 => self.atomic_modify(op)?,
            _ if op & 0x3fa0_7c00 == 0x08a0_7c00 || op & 0xbfa0_7c00 == 0x0820_7c00 => self.compare_swap(op)?,
            _ if op & 0x3f20_7c00 == 0x0800_7c00 || op & 0xbfa0_0000 == 0x8820_0000 => self.ordered_transfer(op)?,
            _ if op & 0xbf00_0000 == 0x0d00_0000 => self.single_vector_transfer(op)?,
            _ if op & 0xbf20_0000 == 0x0c00_0000 => self.multiple_vector_transfer(op)?,
            _ if op & 0x3b00_0000 == 0x1800_0000 => {
                let addr = pc.wrapping_add(extend(u64::from((op >> 5) & 0x7ffff) << 2, 21));
                let kind = op >> 30;
                if op & (1 << 26) != 0 {
                    if kind == 3 {
                        return Err(bad());
                    }
                    self.cpu.require_simd()?;
                    self.vector_transfer(addr, 4 << kind, dst, true)?;
                } else if kind != 3 {
                    let value = self.load(addr, if kind == 1 { 8 } else { 4 })?;
                    self.cpu
                        .write(dst, false, if kind == 2 { extend(value, 32) } else { value });
                }
            }
            _ if op & 0x3a00_0000 == 0x2800_0000 => {
                self.execute_pair_transfer(pc, op, src, dst)?;
            }
            _ if op & 0x3b20_0c00 == 0x3820_0800 => {
                let bytes = self.transfer_size(op)?;
                let scale = bytes.ilog2();
                let value = self.cpu.read(other, false);
                let offset = match (op >> 13) & 7 {
                    2 => value & 0xffff_ffff,
                    3 | 7 => value,
                    6 => extend(value & 0xffff_ffff, 32),
                    _ => return Err(bad()),
                };
                let amount = if op & (1 << 12) != 0 { scale } else { 0 };
                if op & (1 << 26) != 0 {
                    self.cpu.require_simd()?;
                }
                let addr = self.cpu.memory_base(src)?.wrapping_add(offset << amount);
                self.transfer(op, addr, bytes, dst, self.cpu.mode)?;
            }
            _ if op & 0x3b20_0000 == 0x3800_0000 => {
                let bytes = self.transfer_size(op)?;
                let mode = (op >> 10) & 3;
                let memory_mode = if mode == 2 {
                    let opc = (op >> 22) & 3;
                    if op & (1 << 26) != 0 || (bytes == 8 && opc >= 2) || (bytes == 4 && opc == 3) {
                        return Err(bad());
                    }
                    Mode::User
                } else {
                    self.cpu.mode
                };
                if op & (1 << 26) != 0 {
                    self.cpu.require_simd()?;
                }
                let base = self.cpu.memory_base(src)?;
                let disp = extend(u64::from((op >> 12) & 511), 9);
                let updated = base.wrapping_add(disp);
                let addr = if mode == 1 { base } else { updated };
                self.transfer(op, addr, bytes, dst, memory_mode)?;
                if mode & 1 != 0 {
                    self.cpu.write(src, true, updated);
                }
            }
            _ => return Err(bad()),
        }
        Ok(next)
    }

    pub(in crate::cpu) fn execute_pair_transfer(
        &mut self,
        pc: u64,
        op: u32,
        src: usize,
        dst: usize,
    ) -> Result<(), Fault> {
        let bad = || Fault::Instruction { pc, op };
        let simd = op & (1 << 26) != 0;
        let signed = !simd && op >> 30 == 1;
        let mode = (op >> 23) & 3;
        let rt2 = ((op >> 10) & 31) as usize;
        if signed
            && (op & (1 << 22) == 0
                || mode == 0
                || dst == rt2
                || (mode & 1 != 0 && src != 31 && (src == dst || src == rt2)))
        {
            return Err(bad());
        }
        let bytes = if simd {
            if op >> 30 == 3 {
                return Err(bad());
            }
            self.cpu.require_simd()?;
            4usize << (op >> 30)
        } else {
            match op >> 30 {
                0 | 1 => 4,
                2 => 8,
                _ => return Err(bad()),
            }
        };
        let disp = extend(u64::from((op >> 15) & 127), 7).wrapping_mul(bytes as u64);
        let base = self.cpu.memory_base(src)?;
        let update = base.wrapping_add(disp);
        let addr = if mode == 1 { base } else { update };
        let second = addr.wrapping_add(bytes as u64);
        if simd && op & (1 << 22) != 0 {
            let a = self.read_data(DataAccess::read(addr, bytes, self.cpu.mode, DataKind::Simd)?)?;
            let b = self.read_data(DataAccess::read(second, bytes, self.cpu.mode, DataKind::Simd)?)?;
            self.cpu.vectors[dst] = a;
            self.cpu.vectors[rt2] = b;
        } else if simd {
            self.vector_transfer(addr, bytes, dst, false)?;
            self.vector_transfer(second, bytes, rt2, false)?;
        } else if op & (1 << 22) != 0 {
            let a = self.load(addr, bytes)?;
            let b = self.load(second, bytes)?;
            self.cpu.write(dst, false, if signed { extend(a, 32) } else { a });
            self.cpu.write(rt2, false, if signed { extend(b, 32) } else { b });
        } else {
            self.store(addr, bytes, self.cpu.read(dst, false))?;
            self.store(second, bytes, self.cpu.read(rt2, false))?;
        }
        if mode & 1 != 0 {
            self.cpu.write(src, true, update);
        }
        Ok(())
    }

    pub(in crate::cpu) fn execute_unsigned_offset(&mut self, op: u32, src: usize, dst: usize) -> Result<(), Fault> {
        let bytes = self.transfer_size(op)?;
        if op & (1 << 26) != 0 {
            self.cpu.require_simd()?;
        }
        let base = self.cpu.memory_base(src)?;
        let disp = u64::from((op >> 10) & 4095) * bytes as u64;
        let addr = base.wrapping_add(disp);
        self.transfer(op, addr, bytes, dst, self.cpu.mode)
    }
}
