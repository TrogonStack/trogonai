use super::*;

impl Machine {
    pub(super) fn execute_reference(&mut self) -> Result<(), Fault> {
        let pc = self.cpu.pc;
        if pc & 3 != 0 {
            return Err(Fault::Address(pc));
        }
        let stepping = self.cpu.debug.monitor & 1 != 0
            && (self.cpu.mode.is_user() || (self.cpu.daif & 8 == 0 && self.cpu.debug.monitor & (1 << 13) != 0));
        if stepping && !self.cpu.single_step {
            return Err(Fault::SoftwareStep);
        }
        if self.cpu.debug.active(self.cpu.daif, self.cpu.mode)
            && self.cpu.debug.at_instruction(pc, self.cpu.contextidr, self.cpu.mode)
        {
            return Err(Fault::Debug {
                address: pc,
                access: crate::Access::Execute,
            });
        }
        let op = self.read_virtual(pc, 4, crate::Access::Execute)? as u32;
        self.cpu.check_system_access(op)?;
        let dst = (op & 31) as usize;
        let src = ((op >> 5) & 31) as usize;
        let other = ((op >> 16) & 31) as usize;
        let width = if op >> 31 != 0 { 64 } else { 32 };
        let mask = u64::MAX >> (64 - width);
        let mut next = pc.wrapping_add(4);
        let bad = || Fault::Instruction { pc, op };
        match op {
            _ if matches!(op & !31, 0xd538_fa00 | 0xd538_fa20 | 0xd518_fa40) && self.clone_register(op, dst)? => {}
            _ if matches!(op & 0xfff0_0000, 0xd530_0000 | 0xd510_0000) && self.interrupt_register(op, dst) => {}
            _ if op & 0xffff_ffe0 == 0xd53b_4400 => self.cpu.write(dst, false, self.cpu.fpcr),
            _ if op & 0xffff_ffe0 == 0xd53b_4420 => self.cpu.write(dst, false, self.cpu.fpsr),
            _ if op & 0xffff_ffe0 == 0xd51b_4400 => self.cpu.fpcr = self.cpu.read(dst, false) & Cpu::FPCR_MASK,
            _ if op & 0xffff_ffe0 == 0xd51b_4420 => self.cpu.fpsr = self.cpu.read(dst, false) & Cpu::FPSR_MASK,
            _ if Cpu::is_feature_id_read(op) => {
                self.cpu.write(
                    dst,
                    false,
                    FeatureIdRegister::decode(op).map_or(0, FeatureIdRegister::value),
                );
            }
            _ if op & 0xffff_ffe0 == 0xd53b_4200 => self.cpu.write(dst, false, u64::from(self.cpu.flags) << 28),
            _ if op & 0xffff_ffe0 == 0xd51b_4200 => self.cpu.flags = ((self.cpu.read(dst, false) >> 28) & 15) as u8,
            _ if op & 0xffff_ffe0 == 0xd510_0240 => self.cpu.debug.monitor = self.cpu.read(dst, false) as u32,
            _ if op & 0xffff_ffe0 == 0xd530_0240 => self.cpu.write(dst, false, u64::from(self.cpu.debug.monitor)),
            _ if op & 0xffdf_f080 == 0xd510_0080 => self.debug_comparator(op)?,
            // MIDR uses the implementer code reserved for software. MPIDR describes this one-CPU machine.
            _ if op & 0xffff_ffe0 == 0xd538_0000 => self.cpu.write(dst, false, 0x000f_0010),
            _ if op & 0xffff_ffe0 == 0xd538_00a0 => self.cpu.write(dst, false, 0xc000_0000),
            _ if op & 0xffff_ffe0 == 0xd538_00c0 => self.cpu.write(dst, false, 0),
            // This machine has coherent RAM with 64-byte cache lines and an uncached table walker.
            _ if op & 0xffff_ffe0 == 0xd539_0020 => self.cpu.write(dst, false, 0), // CLIDR_EL1: no cache levels.
            // No CSSELR value selects an implemented cache. CCSIDR permits an unknown value in this case.
            _ if op & 0xffff_ffe0 == 0xd539_0000 => self.cpu.write(dst, false, 0),
            _ if op & 0xffff_ffe0 == 0xd51a_0000 => self.cpu.csselr = self.cpu.read(dst, false) & 15,
            _ if op & 0xffff_ffe0 == 0xd53a_0000 => self.cpu.write(dst, false, self.cpu.csselr),
            _ if op & 0xffff_ffe0 == 0xd51b_d040 => self.cpu.tpidr_el0 = self.cpu.read(dst, false),
            _ if op & 0xffff_ffe0 == 0xd53b_d040 => self.cpu.write(dst, false, self.cpu.tpidr_el0),
            _ if op & 0xffff_ffe0 == 0xd51b_d060 => self.cpu.tpidrro_el0 = self.cpu.read(dst, false),
            _ if op & 0xffff_ffe0 == 0xd53b_d060 => self.cpu.write(dst, false, self.cpu.tpidrro_el0),
            _ if op & 0xffff_ffe0 == 0xd518_d080 => self.cpu.tpidr_el1 = self.cpu.read(dst, false),
            _ if op & 0xffff_ffe0 == 0xd538_d080 => self.cpu.write(dst, false, self.cpu.tpidr_el1),
            _ if op & 0xffff_ffe0 == 0xd518_d020 => self.cpu.contextidr = self.cpu.read(dst, false) as u32,
            _ if op & 0xffff_ffe0 == 0xd538_d020 => self.cpu.write(dst, false, u64::from(self.cpu.contextidr)),
            _ if op & 0xffff_ffe0 == 0xd510_1080 => self.cpu.os_lock = self.cpu.read(dst, false) & 1 != 0,
            _ if op & 0xffff_ffe0 == 0xd530_1180 => self.cpu.write(dst, false, 8 | (u64::from(self.cpu.os_lock) << 1)),
            _ if op & 0xffff_ffe0 == 0xd53b_0020 => self.cpu.write(dst, false, 0xb444_c004),
            _ if op & 0xffff_ffe0 == 0xd53b_00e0 => {
                let prohibited = self.cpu.mode.is_user() && self.cpu.sctlr & (1 << 14) == 0;
                self.cpu.write(dst, false, 4 | (u64::from(prohibited) << 4));
            }
            _ if op & 0xffff_ffe0 == 0xd50b_7420 => {
                let addr = self.cpu.read(dst, false) & !63;
                for offset in (0..64).step_by(8) {
                    self.write_data(
                        DataAccess::write(addr + offset, 8, self.cpu.mode, DataKind::CacheZero)?,
                        0,
                    )?;
                }
            }
            _ if matches!(
                op & 0xffff_ffe0,
                0xd50b_7b20 | 0xd50b_7a20 | 0xd50b_7e20 | 0xd508_7620 | 0xd50b_7520
            ) => {}
            0xd508_751f | 0xd508_711f | 0xd508_871f | 0xd508_831f => {}
            _ if matches!(
                op & 0xffff_ffe0,
                0xd508_8720
                    | 0xd508_8320
                    | 0xd508_8740
                    | 0xd508_8340
                    | 0xd508_8760
                    | 0xd508_8360
                    | 0xd508_87a0
                    | 0xd508_83a0
                    | 0xd508_87e0
                    | 0xd508_83e0
            ) => {}
            _ if op & 0xffff_ffe0 == 0xd53b_e000 => self.cpu.write(dst, false, self.board_clock.hertz()),
            _ if op & 0xffff_ffe0 == 0xd518_e100 => self.cpu.cntkctl = (self.cpu.read(dst, false) & 0x3ff) as u16,
            _ if op & 0xffff_ffe0 == 0xd538_e100 => self.cpu.write(dst, false, u64::from(self.cpu.cntkctl)),
            _ if op & 0xffdf_fe00 == 0xd51b_e200 => self.timer_register(op)?,
            _ if matches!(op & 0xffff_ffe0, 0xd53b_e020 | 0xd53b_e040) => {
                self.cpu.write(dst, false, self.cpu.counter())
            }
            _ if op & 0xffff_ff80 == 0xd508_7800 => self.address_translate(op)?,
            _ if op & 0xffff_ffe0 == 0xd538_7400 => self.cpu.write(dst, false, self.cpu.translation.par),
            _ if op & 0xffff_ffe0 == 0xd518_7400 => self.cpu.translation.par = self.cpu.read(dst, false),
            0xd500_409f | 0xd500_419f => self.cpu.pan = op & 0x100 != 0,
            _ if op & 0xffff_ffe0 == 0xd518_4260 => self.cpu.pan = self.cpu.read(dst, false) & (1 << 22) != 0,
            _ if op & 0xffff_ffe0 == 0xd538_4260 => self.cpu.write(dst, false, u64::from(self.cpu.pan) << 22),
            _ if op & 0xffff_ffe0 == 0xd518_4280 => self.cpu.uao = self.cpu.read(dst, false) & (1 << 23) != 0,
            _ if op & 0xffff_ffe0 == 0xd538_4280 => self.cpu.write(dst, false, u64::from(self.cpu.uao) << 23),
            _ if op & 0xffff_ffe0 == 0xd518_2000 => self.cpu.translation.ttbr[0] = self.cpu.read(dst, false),
            _ if op & 0xffff_ffe0 == 0xd518_2020 => self.cpu.translation.ttbr[1] = self.cpu.read(dst, false),
            _ if op & 0xffff_ffe0 == 0xd518_2040 => self.cpu.translation.tcr = self.cpu.read(dst, false),
            _ if op & 0xffff_ffe0 == 0xd518_a200 => self.cpu.translation.mair = self.cpu.read(dst, false),
            _ if op & 0xffff_ffe0 == 0xd538_2000 => self.cpu.write(dst, false, self.cpu.translation.ttbr[0]),
            _ if op & 0xffff_ffe0 == 0xd538_2020 => self.cpu.write(dst, false, self.cpu.translation.ttbr[1]),
            _ if op & 0xffff_ffe0 == 0xd538_2040 => self.cpu.write(dst, false, self.cpu.translation.tcr),
            _ if op & 0xffff_ffe0 == 0xd538_a200 => self.cpu.write(dst, false, self.cpu.translation.mair),
            _ if matches!(op & 0xbf20_bc00, 0x0e00_1800 | 0x0e00_2800 | 0x0e00_3800) => self.permute_vector(op)?,
            _ if op & 0x9f3f_fc00 == 0x0e20_0800 => self.rev64_vector(op)?,
            _ if op & 0x9fe0_fc00 == 0x0e80_9400 => self.dot_product_vector(op)?,
            _ if op & 0x9fbf_fc00 == 0x0ea0_f800 => self.vector_float_sign(op)?,
            _ if op & 0xbfff_fc00 == 0x0e20_5800 => self.count_vector_bits(op)?,
            _ if op & 0xbfff_fc00 == 0x2e20_5800 => self.invert_vector_bits(op)?,
            _ if op & 0x9f3f_fc00 == 0x0e20_6800 => self.accumulate_pairwise_long(op)?,
            _ if op & 0xffff_fc00 == 0x5ef1_b800 || op & 0x9f20_fc00 == 0x0e20_bc00 => self.pairwise_add(op)?,
            _ if op & 0xbf3f_fc00 == 0x0e21_2800 => self.narrow_vector(op)?,
            _ if op & 0x9f3f_fc00 == 0x0e20_b800 || op & 0xdfff_fc00 == 0x5ee0_b800 => self.integer_sign(op)?,
            _ if matches!(op & 0x9f20_fc00, 0x0e20_1000 | 0x0e20_3000) => self.wide_arithmetic(op)?,
            _ if matches!(op & 0x9f20_fc00, 0x0e20_0000 | 0x0e20_8000 | 0x0e20_a000 | 0x0e20_c000) => {
                self.widen_arithmetic(op)?;
            }
            _ if op & 0xbf20_fc00 == 0x0e20_9c00 => self.vector_integer(op)?,
            _ if op & 0x9f20_fc00 == 0x0e20_9400 => self.vector_integer(op)?,
            _ if matches!(op & 0xffbf_fc00, 0x1e20_4000 | 0x1e20_c000 | 0x1e21_4000) => self.scalar_float_unary(op)?,
            _ if op & 0xffbf_fc00 == 0x1e21_c000 => self.scalar_sqrt(op)?,
            _ if matches!(op & 0xffff_fc00, 0x1e22_c000 | 0x1e62_4000) => self.scalar_precision(op)?,
            _ if op & 0xffa0_1fe0 == 0x1e20_1000 => self.scalar_float_immediate(op)?,
            _ if op & 0x7fbe_fc00 == 0x1e22_0000 => self.integer_to_float(op)?,
            _ if op & 0x7f3e_fc00 == 0x1e38_0000 => self.float_to_integer(op)?,
            _ if op & 0xff80_0000 == 0x1f00_0000 => self.scalar_fused(op)?,
            _ if op & 0xdfbf_fc00 == 0x5e21_d800 || op & 0x9fbf_fc00 == 0x0e21_d800 => {
                self.simd_float_lanes(op, crate::simd::FloatLanes::ConvertInteger)?
            }
            _ if op & 0xbfa0_fc00 == 0x2e20_dc00 => self.simd_float_lanes(op, crate::simd::FloatLanes::Multiply)?,
            _ if op & 0xffa0_fc00 == 0x7ea0_d400 => {
                self.simd_float_lanes(op, crate::simd::FloatLanes::AbsoluteDifference)?
            }
            _ if op & 0xffa0_0c00 == 0x1e20_0c00 => self.scalar_select(op)?,
            _ if op & 0xffa0_0c00 == 0x1e20_0400 => self.scalar_conditional_compare(op)?,
            _ if op & 0xffa0_fc07 == 0x1e20_2000 => self.scalar_compare(op)?,
            _ if matches!(op & 0xffa0_fc00, 0x1e20_0800 | 0x1e20_1800 | 0x1e20_2800 | 0x1e20_3800) => {
                self.scalar_arithmetic(op)?
            }
            _ if matches!(
                op & 0x9f20_fc00,
                0x0e20_3400 | 0x0e20_3c00 | 0x0e20_6400 | 0x0e20_6c00 | 0x0e20_8400 | 0x0e20_8c00
            ) =>
            {
                self.vector_integer(op)?
            }
            _ if matches!(
                op & 0xffff_fc00,
                0x1e26_0000 | 0x1e27_0000 | 0x9e66_0000 | 0x9e67_0000 | 0x9eae_0000 | 0x9eaf_0000
            ) =>
            {
                self.cpu.require_simd()?;
                let high = op & (1 << 19) != 0;
                if op & (1 << 16) == 0 {
                    let value = self.cpu.vectors[src] >> if high { 64 } else { 0 };
                    self.cpu.write(dst, false, value as u64 & mask);
                } else {
                    let value = u128::from(self.cpu.read(src, false) & mask);
                    self.cpu.vectors[dst] = if high {
                        (self.cpu.vectors[dst] & u128::from(u64::MAX)) | (value << 64)
                    } else {
                        value
                    };
                }
            }
            _ if matches!(
                op & 0xbf3f_fc00,
                0x0e20_8800 | 0x2e20_8800 | 0x0e20_9800 | 0x2e20_9800 | 0x0e20_a800
            ) =>
            {
                self.vector_integer(op)?
            }
            _ if matches!(op & 0xbfe0_fc00, 0x0e00_2c00 | 0x0e00_3c00)
                || op & 0xffe0_fc00 == 0x4e00_1c00
                || op & 0xffe0_8400 == 0x6e00_0400 =>
            {
                self.copy_lane(op)?
            }
            _ if matches!(op & 0x9f3f_fc00, 0x0e30_a800 | 0x0e31_a800) || op & 0xbf3f_fc00 == 0x0e31_b800 => {
                self.reduce_vector(op)?
            }
            _ if op & 0x3fff_fc00 == 0x38bf_c000 || op & 0x3f20_0c00 == 0x1900_0000 => self.rcpc_transfer(op)?,
            _ if op & 0x3f20_0c00 == 0x3820_0000 => self.atomic_modify(op)?,
            _ if op & 0x3fa0_7c00 == 0x08a0_7c00 || op & 0xbfa0_7c00 == 0x0820_7c00 => self.compare_swap(op)?,
            _ if op & 0x3f20_7c00 == 0x0800_7c00 || op & 0xbfa0_0000 == 0x8820_0000 => self.ordered_transfer(op)?,
            _ if op & 0xffff_f0ff == 0xd503_305f => self.cpu.reservation = None,
            _ if op & 0xbf00_0000 == 0x0d00_0000 => self.single_vector_transfer(op)?,
            _ if op & 0xbf20_0000 == 0x0c00_0000 => self.multiple_vector_transfer(op)?,
            _ if op & 0xbfe0_8c00 == 0x0e00_0000 => self.table_lookup(op)?,
            _ if op & 0x9f80_fc00 == 0x0f00_a400 => self.widen_shift(op)?,
            _ if op & 0x0078_0000 != 0
                && (matches!(
                    op & 0x9f80_fc00,
                    0x0f00_0400 | 0x0f00_1400 | 0x0f00_2400 | 0x0f00_3400 | 0x0f00_4400 | 0x0f00_5400
                ) || op & 0xff80_fc00 == 0x5f00_5400) =>
            {
                self.shift_immediate(op)?
            }
            _ if op & 0x0078_0000 != 0 && op & 0xbf80_fc00 == 0x0f00_8400 => self.shrn_vector(op)?,
            _ if op & 0xbfe0_8400 == 0x2e00_0000 => self.extract_vector(op)?,
            _ if op & 0x9f20_fc00 == 0x0e20_1c00 => self.vector_logic(op)?,
            _ if op & 0x9f20_fc00 == 0x0e20_4400 => self.shift_vector(op)?,
            _ if op & 0xbf20_fc00 == 0x0e20_e000 => self.pmull(op)?,
            _ if op & 0xffff_fc00 == 0x4e28_4800 => self.aes(op, crate::simd::AesOperation::Encrypt)?,
            _ if op & 0xffff_fc00 == 0x4e28_5800 => self.aes(op, crate::simd::AesOperation::Decrypt)?,
            _ if op & 0xffff_fc00 == 0x4e28_6800 => self.aes(op, crate::simd::AesOperation::MixColumns)?,
            _ if op & 0xffff_fc00 == 0x4e28_7800 => self.aes(op, crate::simd::AesOperation::InverseMixColumns)?,
            _ if matches!(op & 0xbfe0_fc00, 0x0e00_0c00 | 0x0e00_0400) || op & 0xffe0_fc00 == 0x5e00_0400 => {
                let imm5 = (op >> 16) & 31;
                let size = imm5.trailing_zeros();
                let wide = op & (1 << 30) != 0;
                if size > 3 || (size == 3 && !wide) {
                    return Err(bad());
                }
                self.cpu.require_simd()?;
                let lane_bits = 8 << size;
                let lane_mask = (1u128 << lane_bits) - 1;
                let source = if op & (1 << 11) != 0 {
                    u128::from(self.cpu.read(src, false))
                } else {
                    self.cpu.vectors[src] >> ((imm5 >> (size + 1)) * lane_bits)
                };
                let bits = if op & (1 << 28) != 0 {
                    lane_bits
                } else if wide {
                    128
                } else {
                    64
                };
                let mut result = 0;
                for shift in (0..bits).step_by(lane_bits as usize) {
                    result |= (source & lane_mask) << shift;
                }
                self.cpu.vectors[dst] = result;
            }
            _ if op & 0x9ff8_0c00 == 0x0f00_0400 => {
                let cmode = (op >> 12) & 15;
                let inverted = op & (1 << 29) != 0;
                let byte = u64::from(((op >> 16) & 7) << 5 | ((op >> 5) & 31));
                let (bits, value) = match cmode {
                    0..=7 => (32, byte << ((cmode >> 1) * 8)),
                    8..=11 => (16, byte << (((cmode >> 1) & 1) * 8)),
                    12 => (32, (byte << 8) | 255),
                    13 => (32, (byte << 16) | 65535),
                    14 if !inverted => (8, byte),
                    14 => {
                        let mut value = 0;
                        for i in 0..8 {
                            if byte & (1 << i) != 0 {
                                value |= 255u64 << (i * 8);
                            }
                        }
                        (64, value)
                    }
                    15 if !inverted => (32, crate::float::RawFloat::from_immediate(byte as u8, false).bits()),
                    15 if op & (1 << 30) != 0 => (64, crate::float::RawFloat::from_immediate(byte as u8, true).bits()),
                    _ => return Err(bad()),
                };
                self.cpu.require_simd()?;
                let mut pattern = 0u128;
                for i in (0..128).step_by(bits) {
                    pattern |= u128::from(value) << i;
                }
                let combine = cmode < 12 && cmode & 1 == 1;
                let result = if combine {
                    if inverted {
                        self.cpu.vectors[dst] & !pattern
                    } else {
                        self.cpu.vectors[dst] | pattern
                    }
                } else if cmode < 14 && inverted {
                    !pattern
                } else {
                    pattern
                };
                self.cpu.vectors[dst] = if op & (1 << 30) != 0 {
                    result
                } else {
                    result & u128::from(u64::MAX)
                };
            }
            0xd500_40bf | 0xd500_41bf => self.cpu.select_sp0(op & 0x100 == 0),
            _ if op & 0xffff_ffe0 == 0xd518_4200 => self.cpu.select_sp0(self.cpu.read(dst, false) & 1 == 0),
            _ if op & 0xffff_ffe0 == 0xd538_4200 => self.cpu.write(dst, false, u64::from(!self.cpu.mode.uses_sp0())),
            _ if op & 0xffff_ffe0 == 0xd518_4100 && !self.cpu.mode.uses_sp0() => {
                self.cpu.alternate_sp = self.cpu.read(dst, false)
            }
            _ if op & 0xffff_ffe0 == 0xd538_4100 && !self.cpu.mode.uses_sp0() => {
                self.cpu.write(dst, false, self.cpu.alternate_sp)
            }
            _ if op & 0xffff_ffe0 == 0xd518_c000 => self.cpu.vbar = self.cpu.read(dst, false) & !2047,
            _ if op & 0xffff_ffe0 == 0xd538_c000 => self.cpu.write(dst, false, self.cpu.vbar),
            _ if op & 0xffff_ffe0 == 0xd518_4020 => self.cpu.elr = self.cpu.read(dst, false),
            _ if op & 0xffff_ffe0 == 0xd538_4020 => self.cpu.write(dst, false, self.cpu.elr),
            _ if op & 0xffff_ffe0 == 0xd518_4000 => self.cpu.spsr = self.cpu.read(dst, false),
            _ if op & 0xffff_ffe0 == 0xd538_4000 => self.cpu.write(dst, false, self.cpu.spsr),
            _ if op & 0xffff_ffe0 == 0xd518_5200 => self.cpu.esr = self.cpu.read(dst, false),
            _ if op & 0xffff_ffe0 == 0xd538_5200 => self.cpu.write(dst, false, self.cpu.esr),
            _ if op & 0xffff_ffe0 == 0xd518_6000 => self.cpu.far = self.cpu.read(dst, false),
            _ if op & 0xffff_ffe0 == 0xd538_6000 => self.cpu.write(dst, false, self.cpu.far),
            _ if op & 0xffe0_001f == 0xd400_0001 || op & 0xffe0_001f == 0xd420_0000 => {
                let svc = op & 1 != 0;
                let syndrome = (if svc { 0x15 } else { 0x3c }) << 26 | (1 << 25) | u64::from((op >> 5) & 0xffff);
                next = self.cpu.enter_exception(if svc { next } else { pc }, syndrome);
            }
            0xd69f_03e0 => {
                let mode = Mode::from_pstate(self.cpu.spsr).ok_or_else(bad)?;
                self.cpu.select_mode(mode);
                self.cpu.single_step = self.cpu.spsr & (1 << 21) != 0;
                self.cpu.uao = self.cpu.spsr & (1 << 23) != 0;
                self.cpu.pan = self.cpu.spsr & (1 << 22) != 0;
                self.cpu.flags = ((self.cpu.spsr >> 28) & 15) as u8;
                self.cpu.daif = ((self.cpu.spsr >> 6) & 15) as u8;
                next = self.cpu.elr;
            }
            _ if op & 0x7fe0_f000 == 0x1ac0_2000 => {
                let value = self.cpu.read(src, false) & mask;
                let shift = (self.cpu.read(other, false) as u32) & (width - 1);
                let shifted = match (op >> 10) & 3 {
                    0 => value << shift,
                    1 => value >> shift,
                    2 => ((extend(value, width) as i64) >> shift) as u64,
                    _ => rotate(value, shift, width),
                };
                self.cpu.write(dst, false, shifted & mask);
            }
            _ if op & 0xff60_fc00 == 0x9b40_7c00 => {
                let a = self.cpu.read(src, false);
                let b = self.cpu.read(other, false);
                let high = if op & (1 << 23) == 0 {
                    ((i128::from(a as i64) * i128::from(b as i64)) >> 64) as u64
                } else {
                    ((u128::from(a) * u128::from(b)) >> 64) as u64
                };
                self.cpu.write(dst, false, high);
            }
            _ if op & 0xff60_0000 == 0x9b20_0000 => {
                let a = self.cpu.read(src, false) as u32;
                let b = self.cpu.read(other, false) as u32;
                let product = if op & (1 << 23) == 0 {
                    (i64::from(a as i32) * i64::from(b as i32)) as u64
                } else {
                    u64::from(a) * u64::from(b)
                };
                let acc = self.cpu.read(((op >> 10) & 31) as usize, false);
                let value = if op & (1 << 15) != 0 {
                    acc.wrapping_sub(product)
                } else {
                    acc.wrapping_add(product)
                };
                self.cpu.write(dst, false, value);
            }
            _ if op & 0x3fe0_0410 == 0x3a40_0000 => {
                if self.cpu.condition((op >> 12) & 15) {
                    let rhs = if op & (1 << 11) != 0 {
                        other as u64
                    } else {
                        self.cpu.read(other, false)
                    };
                    self.cpu
                        .arithmetic(self.cpu.read(src, false), rhs, op & (1 << 30) != 0, true, width);
                } else {
                    self.cpu.flags = (op & 15) as u8;
                }
            }
            _ if op & 0x1fe0_fc00 == 0x1a00_0000 => {
                let rhs = self.cpu.read(other, false);
                let rhs = if op & (1 << 30) != 0 { !rhs } else { rhs };
                let value = self.cpu.add_with_carry(
                    self.cpu.read(src, false),
                    rhs,
                    self.cpu.flags & 2 != 0,
                    op & (1 << 29) != 0,
                    width,
                );
                self.cpu.write(dst, false, value);
            }
            _ if op & 0x1fe0_0000 == 0x0b20_0000 => {
                let shift = (op >> 10) & 7;
                if shift > 4 {
                    return Err(bad());
                }
                let option = (op >> 13) & 7;
                let bits = 8u32 << (option & 3);
                let raw = self.cpu.read(other, false) & (u64::MAX >> (64 - bits));
                let rhs = if option & 4 != 0 { extend(raw, bits) } else { raw };
                let flags = op & (1 << 29) != 0;
                let result = self.cpu.arithmetic(
                    self.cpu.read(src, true),
                    rhs << shift,
                    op & (1 << 30) != 0,
                    flags,
                    width,
                );
                self.cpu.write(dst, !flags, result);
            }
            _ if op & 0x7fff_fc00 == 0x5ac0_0000 => {
                let value = self.cpu.read(src, false);
                let result = if width == 32 {
                    u64::from((value as u32).reverse_bits())
                } else {
                    value.reverse_bits()
                };
                self.cpu.write(dst, false, result);
            }
            _ if matches!(op & 0x7fff_fc00, 0x5ac0_0400 | 0x5ac0_0800 | 0x5ac0_0c00) => {
                let lane = 1usize << ((op >> 10) & 3);
                if lane > width as usize / 8 {
                    return Err(bad());
                }
                let mut bytes = self.cpu.read(src, false).to_le_bytes();
                for group in bytes.chunks_exact_mut(lane) {
                    group.reverse();
                }
                self.cpu.write(dst, false, u64::from_le_bytes(bytes) & mask);
            }
            _ if matches!(op & 0x7fff_fc00, 0x5ac0_1000 | 0x5ac0_1400) => {
                let mut value = self.cpu.read(src, false) & mask;
                let signed = op & (1 << 10) != 0;
                if signed && value >> (width - 1) != 0 {
                    value ^= mask;
                }
                let count = if width == 32 {
                    (value as u32).leading_zeros()
                } else {
                    value.leading_zeros()
                };
                self.cpu.write(dst, false, u64::from(count - u32::from(signed)));
            }
            _ if op & 0x1f80_0000 == 0x1300_0000 => {
                let r = (op >> 16) & 63;
                let s = (op >> 10) & 63;
                let opc = (op >> 29) & 3;
                if r >= width || s >= width || (op >> 22) & 1 != op >> 31 || opc == 3 {
                    return Err(bad());
                }
                let value = self.cpu.read(src, false) & mask;
                let prior = self.cpu.read(dst, false) & mask;
                let write = rotate(u64::MAX >> (63 - s), r, width);
                let top_mask = u64::MAX >> (63 - (s.wrapping_sub(r) & (width - 1)));
                let mut low = rotate(value, r, width) & write;
                let top = match opc {
                    0 if value & (1u64 << s) != 0 => mask,
                    1 => {
                        low |= prior & !write;
                        prior
                    }
                    _ => 0,
                };
                self.cpu
                    .write(dst, false, ((top & !top_mask) | (low & top_mask)) & mask);
            }
            _ if op & 0x3fe0_0800 == 0x1a80_0000 => {
                let a = self.cpu.read(src, false);
                let mut b = self.cpu.read(other, false);
                if op & (1 << 30) != 0 {
                    b = !b;
                }
                if op & (1 << 10) != 0 {
                    b = b.wrapping_add(1);
                }
                self.cpu.write(
                    dst,
                    false,
                    (if self.cpu.condition((op >> 12) & 15) { a } else { b }) & mask,
                );
            }
            _ if op & 0x7fe0_0000 == 0x1b00_0000 => {
                let product = self.cpu.read(src, false).wrapping_mul(self.cpu.read(other, false));
                let ra = self.cpu.read(((op >> 10) & 31) as usize, false);
                let value = if op & (1 << 15) != 0 {
                    ra.wrapping_sub(product)
                } else {
                    ra.wrapping_add(product)
                };
                self.cpu.write(dst, false, value & mask);
            }
            _ if op & 0x7fe0_f800 == 0x1ac0_0800 => {
                let a = self.cpu.read(src, false) & mask;
                let b = self.cpu.read(other, false) & mask;
                let value = if b == 0 {
                    0
                } else if op & (1 << 10) == 0 {
                    a / b
                } else {
                    (extend(a, width) as i64).wrapping_div(extend(b, width) as i64) as u64
                };
                self.cpu.write(dst, false, value & mask);
            }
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
            _ if op & 0xffff_f0df == 0xd503_40df => {
                let bits = ((op >> 8) & 15) as u8;
                if op & 0x20 == 0 {
                    self.cpu.daif |= bits;
                } else {
                    self.cpu.daif &= !bits;
                }
            }
            // Device and RAM operations retire in order in this single-core interpreter.
            0xd503_3fdf => {}
            _ if matches!(op & 0xffff_f0ff, 0xd503_309f | 0xd503_30bf) => {}
            _ if op & 0xffff_ffe0 == 0xd538_4240 => self.cpu.write(dst, false, 4),
            _ if op & 0xffff_ffe0 == 0xd53b_4220 => self.cpu.write(dst, false, u64::from(self.cpu.daif) << 6),
            _ if op & 0xffff_ffe0 == 0xd51b_4220 => self.cpu.daif = ((self.cpu.read(dst, false) >> 6) & 15) as u8,
            _ if op & 0xffff_ffe0 == 0xd538_1000 => self.cpu.write(dst, false, self.cpu.sctlr),
            _ if op & 0xffff_ffe0 == 0xd538_1040 => self.cpu.write(dst, false, self.cpu.cpacr),
            _ if op & 0xffff_ffe0 == 0xd538_c100 => {
                self.sync_interrupt_lines();
                self.cpu.write(
                    dst,
                    false,
                    (u64::from(self.gic.irq_pending()) << 7) | (u64::from(self.gic.fiq_pending()) << 6),
                );
            }
            _ if op & 0xffff_ffe0 == 0xd518_1000 => {
                let value = self.cpu.read(dst, false);
                if value & (1 << 25) != 0 {
                    return Err(bad());
                }
                self.cpu.sctlr = value;
            }
            _ if op & 0xffff_ffe0 == 0xd518_1040 => self.cpu.cpacr = self.cpu.read(dst, false),
            _ if op & 0x1f80_0000 == 0x1200_0000 => {
                let n = (op >> 22) & 1;
                let imms = (op >> 10) & 63;
                if width == 32 && n != 0 {
                    return Err(bad());
                }
                let encoded = (n << 6) | (!imms & 63);
                if encoded < 2 {
                    return Err(bad());
                }
                let bits = 1u32 << encoded.ilog2();
                let last = imms & (bits - 1);
                if last == bits - 1 {
                    return Err(bad());
                }
                let r = ((op >> 16) & 63) & (bits - 1);
                let elem_mask = u64::MAX >> (64 - bits);
                let ones = u64::MAX >> (63 - last);
                let element = ((ones >> r) | (ones << ((bits - r) & (bits - 1)))) & elem_mask;
                let mut bitmask = 0;
                for i in (0..width).step_by(bits as usize) {
                    bitmask |= element << i;
                }
                let source = self.cpu.read(src, false);
                let opc = (op >> 29) & 3;
                let result = (match opc {
                    0 | 3 => source & bitmask,
                    1 => source | bitmask,
                    _ => source ^ bitmask,
                }) & mask;
                if opc == 3 {
                    self.cpu.flags = (u8::from(result >> (width - 1) != 0) << 3) | (u8::from(result == 0) << 2);
                }
                self.cpu.write(dst, opc != 3, result);
            }
            _ if op & 0x3a00_0000 == 0x2800_0000 => {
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
            0xd503_209f | 0xd503_20bf => self.cpu.event = true,
            0xd503_205f => {
                if self.cpu.event {
                    self.cpu.event = false;
                } else {
                    if self.cpu.mode.is_user() && self.cpu.sctlr & (1 << 18) == 0 {
                        return Err(Fault::SystemTrap((1 << 26) | (1 << 25) | (0x1e << 20) | 1));
                    }
                    self.cpu.idle = self.input.is_empty();
                    self.cpu.wait_kind = if self.cpu.idle {
                        WaitKind::Event
                    } else {
                        WaitKind::Interrupt
                    };
                }
            }
            0xd503_207f => {
                if self.cpu.mode.is_user() && self.cpu.sctlr & (1 << 16) == 0 {
                    return Err(Fault::SystemTrap((1 << 26) | (1 << 25) | (0x1e << 20)));
                }
                self.cpu.wait_kind = WaitKind::Interrupt;
                self.cpu.idle = self.input.is_empty();
            }
            // Optional HINT features are unadvertised; this interpreter does not speculate or schedule hardware threads.
            _ if op & 0xffff_f01f == 0xd503_201f => {}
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
            _ if op & 0x1f00_0000 == 0x1000_0000 => {
                let imm = extend(u64::from(((op >> 5) & 0x7ffff) << 2 | ((op >> 29) & 3)), 21);
                let addr = if op >> 31 == 0 {
                    pc.wrapping_add(imm)
                } else {
                    (pc & !4095).wrapping_add(imm << 12)
                };
                self.cpu.write(dst, false, addr);
            }
            _ if op & 0x7fa0_0000 == 0x1380_0000 => {
                let shift = (op >> 10) & 63;
                if ((op >> 22) & 1) != (op >> 31) || shift >= width {
                    return Err(bad());
                }
                let high = u128::from(self.cpu.read(src, false) & mask);
                let low = u128::from(self.cpu.read(other, false) & mask);
                let value = ((high << width) | low) >> shift;
                self.cpu.write(dst, false, value as u64 & mask);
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
            _ if op & 0x1f80_0000 == 0x1100_0000 => {
                let imm = u64::from((op >> 10) & 4095) << (((op >> 22) & 1) * 12);
                let flags = op & (1 << 29) != 0;
                let value = self
                    .cpu
                    .arithmetic(self.cpu.read(src, true), imm, op & (1 << 30) != 0, flags, width);
                self.cpu.write(dst, !flags, value);
            }
            _ if op & 0x1f20_0000 == 0x0b00_0000 || op & 0x1f00_0000 == 0x0a00_0000 => {
                let is_add = op & 0x0100_0000 != 0;
                let shift = (op >> 10) & 63;
                if shift >= width {
                    return Err(bad());
                }
                let rhs = self.cpu.read(other, false) & mask;
                let rhs = match (op >> 22) & 3 {
                    0 => rhs << shift,
                    1 => rhs >> shift,
                    2 => ((extend(rhs, width) as i64) >> shift) as u64,
                    3 if !is_add => {
                        if width == 32 {
                            u64::from((rhs as u32).rotate_right(shift))
                        } else {
                            rhs.rotate_right(shift)
                        }
                    }
                    _ => return Err(bad()),
                };
                let lhs = self.cpu.read(src, false);
                let value = if is_add {
                    self.cpu
                        .arithmetic(lhs, rhs, op & (1 << 30) != 0, op & (1 << 29) != 0, width)
                } else {
                    let rhs = if op & (1 << 21) != 0 { !rhs } else { rhs };
                    match (op >> 29) & 3 {
                        0 => lhs & rhs,
                        1 => lhs | rhs,
                        2 => lhs ^ rhs,
                        _ => {
                            let v = (lhs & rhs) & mask;
                            self.cpu.flags = (u8::from(v >> (width - 1) != 0) << 3) | (u8::from(v == 0) << 2);
                            v
                        }
                    }
                };
                self.cpu.write(dst, false, value & mask);
            }
            _ if op & 0x3b00_0000 == 0x3900_0000 || op & 0x3b20_0000 == 0x3800_0000 => {
                let bytes = self.transfer_size(op)?;
                let unsigned = op & (1 << 24) != 0;
                let mode = (op >> 10) & 3;
                let memory_mode = if !unsigned && mode == 2 {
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
                let disp = if unsigned {
                    u64::from((op >> 10) & 4095) * bytes as u64
                } else {
                    extend(u64::from((op >> 12) & 511), 9)
                };
                let updated = base.wrapping_add(disp);
                let addr = if !unsigned && mode == 1 { base } else { updated };
                self.transfer(op, addr, bytes, dst, memory_mode)?;
                if !unsigned && mode & 1 != 0 {
                    self.cpu.write(src, true, updated);
                }
            }
            _ => return Err(bad()),
        }
        self.cpu.pc = next;
        if stepping && op != 0xd69f_03e0 {
            self.cpu.single_step = false;
        }
        let previous_counter = self.cpu.counter();
        self.cpu.retired = self.cpu.retired.wrapping_add(1);
        self.cpu.record_counter_events(previous_counter);
        if self.cpu.idle {
            self.wake_from_interrupt();
        }
        Ok(())
    }
}
