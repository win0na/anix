//! ARM64 (AArch64) instruction interpreter.
//!
//! [`step`] fetches one instruction from guest memory and executes it. The
//! decoder covers the subset the vertical slice needs: moves, arithmetic,
//! logical operations, loads and stores, branches, comparisons and `svc`.
//! Unsupported encodings return [`CpuError::UnsupportedInstruction`] with the
//! program counter and the instruction word instead of panicking.

use std::fmt;

use crate::memory::{AddressSpace, MemoryError, Permissions};

/// Negative flag in [`CpuState::nzcv`].
pub const NZCV_N: u32 = 1 << 31;
/// Zero flag in [`CpuState::nzcv`].
pub const NZCV_Z: u32 = 1 << 30;
/// Carry flag in [`CpuState::nzcv`].
pub const NZCV_C: u32 = 1 << 29;
/// Overflow flag in [`CpuState::nzcv`].
pub const NZCV_V: u32 = 1 << 28;

/// Architectural state of one guest thread.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CpuState {
    /// General purpose registers `x0` through `x30`.
    pub x: [u64; 31],
    /// Stack pointer.
    pub sp: u64,
    /// Program counter.
    pub pc: u64,
    /// Condition flags packed as `N Z C V` in the top four bits.
    pub nzcv: u32,
}

impl CpuState {
    /// Creates a state at `entry` with stack pointer `sp`.
    pub fn new(entry: u64, sp: u64) -> Self {
        Self {
            x: [0; 31],
            sp,
            pc: entry,
            nzcv: 0,
        }
    }

    /// Reads `xN`, where register 31 reads as zero.
    pub fn reg(&self, n: u8) -> u64 {
        if n == 31 {
            0
        } else {
            self.x[n as usize]
        }
    }

    /// Reads `xN`, where register 31 reads the stack pointer.
    pub fn reg_or_sp(&self, n: u8) -> u64 {
        if n == 31 {
            self.sp
        } else {
            self.x[n as usize]
        }
    }

    /// Writes `xN`, ignoring register 31.
    pub fn set_reg(&mut self, n: u8, value: u64) {
        if n != 31 {
            self.x[n as usize] = value;
        }
    }

    /// Writes `xN`, where register 31 writes the stack pointer.
    pub fn set_reg_or_sp(&mut self, n: u8, value: u64) {
        if n == 31 {
            self.sp = value;
        } else {
            self.x[n as usize] = value;
        }
    }

    /// Returns true when the flag selected by `mask` is set.
    pub fn flag(&self, mask: u32) -> bool {
        self.nzcv & mask != 0
    }

    /// Sets or clears the flag selected by `mask`.
    pub fn set_flag(&mut self, mask: u32, on: bool) {
        if on {
            self.nzcv |= mask;
        } else {
            self.nzcv &= !mask;
        }
    }
}

/// What a single instruction did.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Step {
    /// Execution continues with the next instruction.
    Continue,
    /// The guest executed `svc`; the caller translates the syscall.
    Syscall {
        /// Immediate field of the `svc` instruction.
        number: u16,
    },
}

/// A failed instruction.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CpuError {
    /// The instruction encoding is outside the implemented subset.
    UnsupportedInstruction {
        /// Address of the instruction.
        pc: u64,
        /// The raw instruction word.
        word: u32,
    },
    /// The instruction touched guest memory that could not be accessed.
    Memory {
        /// Address of the instruction.
        pc: u64,
        /// The memory failure.
        source: MemoryError,
    },
}

impl CpuError {
    /// Address of the instruction that failed.
    pub fn pc(&self) -> u64 {
        match self {
            Self::UnsupportedInstruction { pc, .. } | Self::Memory { pc, .. } => *pc,
        }
    }

    /// Linux signal that would terminate the guest for this fault.
    pub fn signal(&self) -> i32 {
        match self {
            Self::UnsupportedInstruction { .. } => 4, // SIGILL
            Self::Memory { .. } => 11,                 // SIGSEGV
        }
    }
}

impl fmt::Display for CpuError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnsupportedInstruction { pc, word } => {
                write!(f, "unsupported instruction {word:#010x} at {pc:#x}")
            }
            Self::Memory { pc, source } => {
                write!(f, "memory fault at {pc:#x}: {source}")
            }
        }
    }
}

impl std::error::Error for CpuError {}

/// Executes one instruction.
pub fn step(state: &mut CpuState, memory: &mut AddressSpace) -> Result<Step, CpuError> {
    let pc = state.pc;
    let word = fetch(memory, pc)?;
    state.pc = pc.wrapping_add(4);
    execute(state, memory, pc, word)
}

fn fetch(memory: &AddressSpace, pc: u64) -> Result<u32, CpuError> {
    memory
        .check_access(pc, 4, Permissions::EXECUTE)
        .map_err(|source| CpuError::Memory { pc, source })?;
    memory
        .read_u32(pc)
        .map_err(|source| CpuError::Memory { pc, source })
}

fn execute(
    state: &mut CpuState,
    memory: &mut AddressSpace,
    pc: u64,
    word: u32,
) -> Result<Step, CpuError> {
    // svc #imm
    if word & 0xFFE0_001F == 0xD400_0001 {
        return Ok(Step::Syscall {
            number: ((word >> 5) & 0xFFFF) as u16,
        });
    }

    // b / bl
    if word & 0x7C00_0000 == 0x1400_0000 {
        let offset = sign_extend(((word & 0x03FF_FFFF) as u64) << 2, 28);
        if word & 0x8000_0000 != 0 {
            state.x[30] = state.pc;
        }
        state.pc = pc.wrapping_add(offset);
        return Ok(Step::Continue);
    }

    // br / blr / ret
    if word & 0xFFFF_FC1F == 0xD61F_0000 {
        let rn = ((word >> 5) & 0x1F) as u8;
        state.pc = state.reg(rn);
        return Ok(Step::Continue);
    }
    if word & 0xFFFF_FC1F == 0xD63F_0000 {
        let rn = ((word >> 5) & 0x1F) as u8;
        state.x[30] = state.pc;
        state.pc = state.reg(rn);
        return Ok(Step::Continue);
    }
    if word & 0xFFFF_FC1F == 0xD65F_0000 {
        let rn = ((word >> 5) & 0x1F) as u8;
        state.pc = state.reg(rn);
        return Ok(Step::Continue);
    }

    // cbz / cbnz
    if word & 0x7E00_0000 == 0x3400_0000 {
        let sf = word >> 31 != 0;
        let nonzero = (word >> 24) & 1 != 0;
        let rt = (word & 0x1F) as u8;
        let offset = sign_extend((((word >> 5) & 0x7FFFF) as u64) << 2, 21);
        let value = masked(state.reg(rt), sf);
        if (value == 0) != nonzero {
            state.pc = pc.wrapping_add(offset);
        }
        return Ok(Step::Continue);
    }

    // tbz / tbnz
    if word & 0x7E00_0000 == 0x3600_0000 {
        let nonzero = (word >> 24) & 1 != 0;
        let rt = (word & 0x1F) as u8;
        let bit = (((word >> 31) & 1) << 5) | ((word >> 19) & 0x1F);
        let offset = sign_extend((((word >> 5) & 0x3FFF) as u64) << 2, 16);
        let value = state.reg(rt);
        if ((value >> bit) & 1 != 0) == nonzero {
            state.pc = pc.wrapping_add(offset);
        }
        return Ok(Step::Continue);
    }

    // adr / adrp
    if word & 0x1F00_0000 == 0x1000_0000 {
        let rd = (word & 0x1F) as u8;
        let imm = ((((word >> 5) & 0x7FFFF) as u64) << 2) | ((word >> 29) & 0x3) as u64;
        let imm = sign_extend(imm, 21);
        let (base, delta) = if word & 0x8000_0000 != 0 {
            (pc & !0xFFF, imm << 12)
        } else {
            (pc, imm)
        };
        state.set_reg(rd, base.wrapping_add(delta));
        return Ok(Step::Continue);
    }

    // movz / movk
    let wide = word & 0x7F80_0000;
    if wide == 0x5280_0000 || wide == 0x7280_0000 {
        let sf = word >> 31 != 0;
        let is_movk = wide == 0x7280_0000;
        let hw = ((word >> 21) & 0x3) as u32;
        let imm16 = ((word >> 5) & 0xFFFF) as u64;
        let rd = (word & 0x1F) as u8;
        if !sf && hw >= 2 {
            return Err(unsupported(pc, word));
        }
        let position = hw * 16;
        let current = masked(state.reg(rd), sf);
        let value = if is_movk {
            (current & !(0xFFFF_u64 << position)) | (imm16 << position)
        } else {
            imm16 << position
        };
        state.set_reg(rd, masked(value, sf));
        return Ok(Step::Continue);
    }

    // add / sub (immediate)
    if word & 0x1F80_0000 == 0x1100_0000 {
        let sf = word >> 31 != 0;
        let subtract = (word >> 30) & 1 != 0;
        let set_flags = (word >> 29) & 1 != 0;
        let shift = (word >> 22) & 1;
        let imm = (((word >> 10) & 0xFFF) as u64) << (12 * shift);
        let rn = ((word >> 5) & 0x1F) as u8;
        let rd = (word & 0x1F) as u8;
        let lhs = state.reg_or_sp(rn);
        let result = match (subtract, set_flags) {
            (false, false) => masked(lhs.wrapping_add(imm), sf),
            (false, true) => add_flags(state, lhs, imm, sf),
            (true, false) => masked(lhs.wrapping_sub(imm), sf),
            (true, true) => sub_flags(state, lhs, imm, sf),
        };
        if set_flags {
            state.set_reg(rd, result);
        } else {
            state.set_reg_or_sp(rd, result);
        }
        return Ok(Step::Continue);
    }

    // add / sub (shifted register)
    if word & 0x1F20_0000 == 0x0B00_0000 {
        let sf = word >> 31 != 0;
        let subtract = (word >> 30) & 1 != 0;
        let set_flags = (word >> 29) & 1 != 0;
        let shift = (word >> 22) & 0x3;
        let rm = ((word >> 16) & 0x1F) as u8;
        let amount = (word >> 10) & 0x3F;
        let rn = ((word >> 5) & 0x1F) as u8;
        let rd = (word & 0x1F) as u8;
        if shift == 0x3 || (!sf && amount >= 32) {
            return Err(unsupported(pc, word));
        }
        let rhs = shift_operand(state.reg(rm), shift, amount, sf);
        let lhs = masked(state.reg(rn), sf);
        let result = match (subtract, set_flags) {
            (false, false) => masked(lhs.wrapping_add(rhs), sf),
            (false, true) => add_flags(state, lhs, rhs, sf),
            (true, false) => masked(lhs.wrapping_sub(rhs), sf),
            (true, true) => sub_flags(state, lhs, rhs, sf),
        };
        state.set_reg(rd, result);
        return Ok(Step::Continue);
    }

    // and / orr / eor / ands (shifted register)
    if word & 0x1F00_0000 == 0x0A00_0000 {
        let sf = word >> 31 != 0;
        let opc = (word >> 29) & 0x3;
        let shift = (word >> 22) & 0x3;
        let invert = (word >> 21) & 1 != 0;
        let rm = ((word >> 16) & 0x1F) as u8;
        let amount = (word >> 10) & 0x3F;
        let rn = ((word >> 5) & 0x1F) as u8;
        let rd = (word & 0x1F) as u8;
        if !sf && amount >= 32 {
            return Err(unsupported(pc, word));
        }
        let mut rhs = shift_operand(state.reg(rm), shift, amount, sf);
        if invert {
            rhs = !rhs & width_mask(sf);
        }
        let lhs = masked(state.reg(rn), sf);
        let result = match opc {
            0 => lhs & rhs,
            1 => lhs | rhs,
            2 => lhs ^ rhs,
            _ => lhs & rhs,
        };
        let result = masked(result, sf);
        if opc == 0x3 {
            set_nz(state, result, sf);
            state.set_flag(NZCV_C, false);
            state.set_flag(NZCV_V, false);
        }
        state.set_reg(rd, result);
        return Ok(Step::Continue);
    }

    // ldr / str (unsigned immediate)
    if word & 0x3F00_0000 == 0x3900_0000 {
        let size = (word >> 30) & 0x3;
        let opc = (word >> 22) & 0x3;
        if (size != 2 && size != 3) || (opc != 0 && opc != 1) {
            return Err(unsupported(pc, word));
        }
        let offset = (((word >> 10) & 0xFFF) as u64) << size;
        let rn = ((word >> 5) & 0x1F) as u8;
        let rt = (word & 0x1F) as u8;
        let addr = state.reg_or_sp(rn).wrapping_add(offset);
        let bytes = 1u32 << size;
        if opc == 0 {
            write_memory(memory, addr, bytes, state.reg(rt), pc)?;
        } else {
            let value = read_memory(memory, addr, bytes, pc)?;
            state.set_reg(rt, value);
        }
        return Ok(Step::Continue);
    }

    // ldp / stp (signed offset, pre-index, post-index)
    if word & 0x3C00_0000 == 0x2800_0000 {
        let opc = (word >> 30) & 0x3;
        let mode = (word >> 23) & 0x3;
        let load = (word >> 22) & 1 != 0;
        if (opc != 0 && opc != 2) || mode == 0 {
            return Err(unsupported(pc, word));
        }
        let bytes: u32 = if opc == 2 { 8 } else { 4 };
        let offset = sign_extend(((word >> 15) & 0x7F) as u64, 7) << bytes.trailing_zeros();
        let rt2 = ((word >> 10) & 0x1F) as u8;
        let rn = ((word >> 5) & 0x1F) as u8;
        let rt = (word & 0x1F) as u8;
        let base = state.reg_or_sp(rn);
        let addr = base.wrapping_add(offset);
        if load {
            let first = read_memory(memory, addr, bytes, pc)?;
            let second = read_memory(memory, addr + bytes as u64, bytes, pc)?;
            state.set_reg(rt, first);
            state.set_reg(rt2, second);
        } else {
            write_memory(memory, addr, bytes, state.reg(rt), pc)?;
            write_memory(memory, addr + bytes as u64, bytes, state.reg(rt2), pc)?;
        }
        match mode {
            1 => state.set_reg_or_sp(rn, base.wrapping_add(offset)),
            3 => state.set_reg_or_sp(rn, addr),
            _ => {}
        }
        return Ok(Step::Continue);
    }

    Err(unsupported(pc, word))
}

fn unsupported(pc: u64, word: u32) -> CpuError {
    CpuError::UnsupportedInstruction { pc, word }
}

fn width_mask(sf: bool) -> u64 {
    if sf {
        u64::MAX
    } else {
        u32::MAX as u64
    }
}

fn width_bits(sf: bool) -> u32 {
    if sf {
        64
    } else {
        32
    }
}

fn masked(value: u64, sf: bool) -> u64 {
    value & width_mask(sf)
}

fn sign_extend(value: u64, bits: u32) -> u64 {
    let shift = 64 - bits;
    (((value << shift) as i64) >> shift) as u64
}

fn shift_operand(value: u64, shift: u32, amount: u32, sf: bool) -> u64 {
    let value = masked(value, sf);
    match (shift, sf) {
        (0, _) => masked(value.wrapping_shl(amount), sf),
        (1, _) => value >> amount,
        (2, true) => ((value as i64) >> amount) as u64,
        (2, false) => (((value as u32) as i32) >> amount) as u32 as u64,
        (3, true) => value.rotate_right(amount),
        (3, false) => (value as u32).rotate_right(amount) as u64,
        _ => unreachable!("shift type is two bits"),
    }
}

fn set_nz(state: &mut CpuState, result: u64, sf: bool) {
    let sign = (result >> (width_bits(sf) - 1)) & 1;
    state.set_flag(NZCV_N, sign != 0);
    state.set_flag(NZCV_Z, masked(result, sf) == 0);
}

fn add_flags(state: &mut CpuState, lhs: u64, rhs: u64, sf: bool) -> u64 {
    let (lhs, rhs) = (masked(lhs, sf), masked(rhs, sf));
    let result = masked(lhs.wrapping_add(rhs), sf);
    let carry = result < lhs;
    let overflow = ((!(lhs ^ rhs)) & (lhs ^ result)) & (1 << (width_bits(sf) - 1)) != 0;
    set_nz(state, result, sf);
    state.set_flag(NZCV_C, carry);
    state.set_flag(NZCV_V, overflow);
    result
}

fn sub_flags(state: &mut CpuState, lhs: u64, rhs: u64, sf: bool) -> u64 {
    let (lhs, rhs) = (masked(lhs, sf), masked(rhs, sf));
    let result = masked(lhs.wrapping_sub(rhs), sf);
    let carry = lhs >= rhs;
    let overflow = ((lhs ^ rhs) & (lhs ^ result)) & (1 << (width_bits(sf) - 1)) != 0;
    set_nz(state, result, sf);
    state.set_flag(NZCV_C, carry);
    state.set_flag(NZCV_V, overflow);
    result
}

fn read_memory(
    memory: &AddressSpace,
    addr: u64,
    bytes: u32,
    pc: u64,
) -> Result<u64, CpuError> {
    let mut buf = [0u8; 8];
    memory
        .read(addr, &mut buf[..bytes as usize])
        .map_err(|source| CpuError::Memory { pc, source })?;
    Ok(u64::from_le_bytes(buf))
}

fn write_memory(
    memory: &mut AddressSpace,
    addr: u64,
    bytes: u32,
    value: u64,
    pc: u64,
) -> Result<(), CpuError> {
    memory
        .write(addr, &value.to_le_bytes()[..bytes as usize])
        .map_err(|source| CpuError::Memory { pc, source })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::memory::PAGE_SIZE;

    const CODE: u64 = 0x1000;

    fn space_with(code: &[u32]) -> AddressSpace {
        let mut space = AddressSpace::new();
        space
            .map(CODE, PAGE_SIZE, Permissions::READ_WRITE_EXECUTE)
            .unwrap();
        let bytes: Vec<u8> = code.iter().flat_map(|word| word.to_le_bytes()).collect();
        space.write(CODE, &bytes).unwrap();
        space
    }

    fn run_n(code: &[u32], count: usize) -> (CpuState, AddressSpace) {
        let mut space = space_with(code);
        let mut state = CpuState::new(CODE, 0x8000);
        for _ in 0..count {
            step(&mut state, &mut space).expect("instruction executes");
        }
        (state, space)
    }

    fn run(code: &[u32]) -> (CpuState, AddressSpace) {
        run_n(code, code.len())
    }

    #[test]
    fn movz_movk_builds_a_constant() {
        // movz x0, #0x1234 ; movk x0, #0xabcd, lsl #16
        let (state, _) = run(&[0xD282_4680, 0xF2B5_79A0]);
        assert_eq!(state.x[0], 0xABCD_1234);
    }

    #[test]
    fn arithmetic_and_flags() {
        // movz x0, #1 ; movz x1, #2 ; add x2, x0, x1 ; cmp x2, #3
        let (state, _) = run(&[0xD280_0020, 0xD280_0041, 0x8B01_0002, 0xF100_0C5F]);
        assert_eq!(state.x[2], 3);
        assert!(state.flag(NZCV_Z));
        assert!(state.flag(NZCV_C));
        assert!(!state.flag(NZCV_N));
        assert!(!state.flag(NZCV_V));
    }

    #[test]
    fn subs_sets_borrow_and_overflow() {
        // movz x0, #1 ; subs x1, x0, #2
        let (state, _) = run(&[0xD280_0020, 0xF100_0801]);
        assert_eq!(state.x[1], u64::MAX);
        assert!(!state.flag(NZCV_C));
        assert!(state.flag(NZCV_N));
        assert!(!state.flag(NZCV_Z));
    }

    #[test]
    fn logical_shifted_register() {
        // movz x0, #0xf0 ; movz x1, #0x0f ; orr x2, x0, x1 ; eor x3, x0, x1 ; and x4, x0, x1
        let (state, _) = run(&[
            0xD280_1E00, // movz x0, #0xf0
            0xD280_01E1, // movz x1, #0x0f
            0xAA01_0002, // orr x2, x0, x1
            0xCA01_0003, // eor x3, x0, x1
            0x8A01_0004, // and x4, x0, x1
        ]);
        assert_eq!(state.x[2], 0xFF);
        assert_eq!(state.x[3], 0xFF);
        assert_eq!(state.x[4], 0);
    }

    #[test]
    fn load_store_and_pair() {
        let mut space = space_with(&[
            0xD280_0840, // movz x0, #0x42
            0xF900_07E0, // str x0, [sp, #8]
            0xF940_07E1, // ldr x1, [sp, #8]
            0xA901_07E0, // stp x0, x1, [sp, #16]
            0xA941_0FE2, // ldp x2, x3, [sp, #16]
        ]);
        space
            .map(0x8000, PAGE_SIZE, Permissions::READ_WRITE)
            .unwrap();
        let mut state = CpuState::new(CODE, 0x8000);
        for _ in 0..5 {
            step(&mut state, &mut space).unwrap();
        }
        assert_eq!(state.x[1], 0x42);
        assert_eq!(state.x[2], 0x42);
        assert_eq!(state.x[3], 0x42);
        assert_eq!(space.read_u64(0x8008).unwrap(), 0x42);
        assert_eq!(space.read_u64(0x8010).unwrap(), 0x42);
    }

    #[test]
    fn branches_and_link() {
        // bl +8 ; movz x0, #7 ; ret ; movz x1, #1
        let mut space = space_with(&[
            0x9400_0002, // bl +8
            0xD280_00E0, // movz x0, #7
            0xD65F_03C0, // ret
            0xD280_0021, // movz x1, #1
        ]);
        let mut state = CpuState::new(CODE, 0x8000);
        step(&mut state, &mut space).unwrap();
        assert_eq!(state.pc, CODE + 8);
        assert_eq!(state.x[30], CODE + 4);
        step(&mut state, &mut space).unwrap();
        assert_eq!(state.pc, CODE + 4);
        step(&mut state, &mut space).unwrap();
        assert_eq!(state.x[0], 7);
    }

    #[test]
    fn cbz_and_tbz_branch() {
        // movz x0, #0 ; cbz x0, +8 ; movz x1, #1 ; movz x2, #2 ; tbnz x0, #0, +8 ; movz x3, #3
        let (state, _) = run_n(
            &[
                0xD280_0000, // movz x0, #0
                0xB400_0040, // cbz x0, +8
                0xD280_0021, // movz x1, #1  (skipped)
                0xD280_0042, // movz x2, #2
                0x3700_0040, // tbnz x0, #0, +8  (not taken)
                0xD280_0063, // movz x3, #3
            ],
            5,
        );
        assert_eq!(state.x[1], 0);
        assert_eq!(state.x[2], 2);
        assert_eq!(state.x[3], 3);
    }

    #[test]
    fn adr_is_pc_relative() {
        // adr x0, +4 ; movz x1, #1
        let (state, _) = run(&[0x1000_0020, 0xD280_0021]);
        assert_eq!(state.x[0], CODE + 4);
        assert_eq!(state.x[1], 1);
    }

    #[test]
    fn svc_reports_number() {
        let mut space = space_with(&[0xD400_0001, 0xD280_0000]);
        let mut state = CpuState::new(CODE, 0x8000);
        assert_eq!(
            step(&mut state, &mut space),
            Ok(Step::Syscall { number: 0 })
        );
        assert_eq!(state.pc, CODE + 4);
    }

    #[test]
    fn unsupported_encoding_is_a_typed_error() {
        let mut space = space_with(&[0x0000_0000]);
        let mut state = CpuState::new(CODE, 0x8000);
        assert_eq!(
            step(&mut state, &mut space),
            Err(CpuError::UnsupportedInstruction {
                pc: CODE,
                word: 0
            })
        );
    }

    #[test]
    fn fetch_requires_execute_permission() {
        let mut space = AddressSpace::new();
        space
            .map(CODE, PAGE_SIZE, Permissions::READ_WRITE)
            .unwrap();
        space.write_u32(CODE, 0xD280_0000).unwrap();
        space.protect(CODE, PAGE_SIZE, Permissions::READ).unwrap();
        let mut state = CpuState::new(CODE, 0x8000);
        assert!(matches!(
            step(&mut state, &mut space),
            Err(CpuError::Memory { .. })
        ));
    }

    #[test]
    fn garbage_words_never_panic() {
        let mut space = AddressSpace::new();
        space
            .map(CODE, PAGE_SIZE * 4, Permissions::READ_WRITE_EXECUTE)
            .unwrap();
        let mut state = CpuState::new(CODE, 0x8000);
        for word in [0u32, 0xFFFF_FFFF, 0x1234_5678, 0xD503_201F, 0xDEAD_BEEF] {
            space.write_u32(CODE, word).unwrap();
            state.pc = CODE;
            let _ = step(&mut state, &mut space);
        }
    }
}
