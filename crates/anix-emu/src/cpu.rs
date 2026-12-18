//! ARM64 (AArch64) instruction interpreter.
//!
//! [`step`] fetches one instruction from guest memory and executes it. The
//! decoder covers the subset the vertical slice needs: moves, arithmetic,
//! logical operations, loads and stores, branches, comparisons and `svc`.
//! Unsupported encodings return [`CpuError::UnsupportedInstruction`] with the
//! program counter and the instruction word instead of panicking.

use std::fmt;
use std::sync::OnceLock;
use std::time::Instant;

use crate::memory::{AddressSpace, MemoryError, Permissions};

const GUEST_COUNTER_HZ: u64 = 1_000_000_000;
static GUEST_COUNTER_EPOCH: OnceLock<Instant> = OnceLock::new();

fn guest_counter_ticks() -> u64 {
    let epoch = GUEST_COUNTER_EPOCH.get_or_init(Instant::now);
    epoch.elapsed().as_nanos() as u64
}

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
    /// SIMD/floating-point vector registers `v0` through `v31`.
    pub v: [u128; 32],
    /// Thread pointer register `tpidr_el0`.
    pub tpidr_el0: u64,
    /// Floating-point control register.
    pub fpcr: u32,
    /// Floating-point status register.
    pub fpsr: u32,
    /// Local exclusive monitor reservation: `(address, loaded value, bytes)`.
    pub exclusive: Option<(u64, u128, u32)>,
}

impl CpuState {
    /// Creates a state at `entry` with stack pointer `sp`.
    pub fn new(entry: u64, sp: u64) -> Self {
        Self {
            x: [0; 31],
            sp,
            pc: entry,
            nzcv: 0,
            v: [0; 32],
            tpidr_el0: 0,
            fpcr: 0,
            fpsr: 0,
            exclusive: None,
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

    // b.cond
    if word & 0xFF00_0010 == 0x5400_0000 {
        let cond = word & 0xF;
        if condition_holds(state.nzcv, cond) {
            let offset = sign_extend((((word >> 5) & 0x7FFFF) as u64) << 2, 21);
            state.pc = pc.wrapping_add(offset);
        }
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

    // hints (nop, yield, wfe, wfi, sev, sevl, pointer-auth hints)
    if word & 0xFFFF_F01F == 0xD503_201F {
        // Hints have no architectural state effect in this interpreter.
        return Ok(Step::Continue);
    }

    // clrex (clear exclusive monitor)
    if word & 0xFFFF_F0FF == 0xD503_305F {
        state.exclusive = None;
        return Ok(Step::Continue);
    }

    // dmb / dsb (memory barriers; execution is in-order)
    if word & 0xFFFF_F0DF == 0xD503_309F {
        return Ok(Step::Continue);
    }

    // isb / sb (instruction and speculation barriers)
    if word & 0xFFFF_F0FF == 0xD503_30DF || word == 0xD503_30FF {
        return Ok(Step::Continue);
    }

    // mrs / msr (system register)
    if word & 0xFFD8_0000 == 0xD518_0000 {
        let read = (word >> 21) & 1 != 0;
        let op1 = (word >> 16) & 0x7;
        let crn = (word >> 12) & 0xF;
        let crm = (word >> 8) & 0xF;
        let op2 = (word >> 5) & 0x7;
        let rt = (word & 0x1F) as u8;
        match (op1, crn, crm, op2) {
            (3, 0, 0, 7) => {
                // DCZID_EL0: report that DC ZVA is prohibited at EL0 so the
                // guest falls back to ordinary stores.
                if !read {
                    return Err(unsupported(pc, word));
                }
                state.set_reg(rt, 0x10);
            }
            (3, 13, 0, 2) => {
                // TPIDR_EL0
                if read {
                    state.set_reg(rt, state.tpidr_el0);
                } else {
                    state.tpidr_el0 = state.reg(rt);
                }
            }
            (3, 14, 0, 0) => {
                // CNTFRQ_EL0: generic timer frequency.
                if !read {
                    return Err(unsupported(pc, word));
                }
                state.set_reg(rt, GUEST_COUNTER_HZ);
            }
            (3, 14, 0, 1) | (3, 14, 0, 2) => {
                // CNTPCT_EL0 / CNTVCT_EL0: user-mode generic counter.
                if !read {
                    return Err(unsupported(pc, word));
                }
                state.set_reg(rt, guest_counter_ticks());
            }
            (3, 4, 4, 0) => {
                // FPCR
                if read {
                    state.set_reg(rt, u64::from(state.fpcr));
                } else {
                    state.fpcr = state.reg(rt) as u32;
                }
            }
            (3, 4, 4, 1) => {
                // FPSR
                if read {
                    state.set_reg(rt, u64::from(state.fpsr));
                } else {
                    state.fpsr = state.reg(rt) as u32;
                }
            }
            _ => return Err(unsupported(pc, word)),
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

    // movn / movz / movk
    let wide = word & 0x7F80_0000;
    if wide == 0x1280_0000 || wide == 0x5280_0000 || wide == 0x7280_0000 {
        let sf = word >> 31 != 0;
        let is_movn = wide == 0x1280_0000;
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
        } else if is_movn {
            !(imm16 << position)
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

    // adc / adcs / sbc / sbcs
    if word & 0x1FE0_FC00 == 0x1A00_0000 {
        let sf = word >> 31 != 0;
        let subtract = (word >> 30) & 1 != 0;
        let set_flags = (word >> 29) & 1 != 0;
        let rm = ((word >> 16) & 0x1F) as u8;
        let rn = ((word >> 5) & 0x1F) as u8;
        let rd = (word & 0x1F) as u8;
        let mask = width_mask(sf);
        let lhs = masked(state.reg(rn), sf);
        let rhs_raw = masked(state.reg(rm), sf);
        let carry_in = if state.nzcv & NZCV_C != 0 { 1u128 } else { 0u128 };
        let rhs = if subtract { (!rhs_raw) & mask } else { rhs_raw };
        let sum = u128::from(lhs) + u128::from(rhs) + carry_in;
        let result = (sum as u64) & mask;
        if set_flags {
            let sign_bit = 1u64 << (width_bits(sf) - 1);
            let overflow = if subtract {
                ((lhs ^ rhs_raw) & (lhs ^ result)) & sign_bit != 0
            } else {
                ((!(lhs ^ rhs_raw)) & (lhs ^ result)) & sign_bit != 0
            };
            set_nz(state, result, sf);
            state.set_flag(NZCV_C, sum > u128::from(mask));
            state.set_flag(NZCV_V, overflow);
        }
        state.set_reg(rd, result);
        return Ok(Step::Continue);
    }

    // add / sub (extended register)
    if word & 0x1FE0_0000 == 0x0B20_0000 {
        let sf = word >> 31 != 0;
        let subtract = (word >> 30) & 1 != 0;
        let set_flags = (word >> 29) & 1 != 0;
        let rm = ((word >> 16) & 0x1F) as u8;
        let option = (word >> 13) & 0x7;
        let shift = (word >> 10) & 0x7;
        if shift > 4 {
            return Err(unsupported(pc, word));
        }
        let rn = ((word >> 5) & 0x1F) as u8;
        let rd = (word & 0x1F) as u8;
        let rhs = extend_register(masked(state.reg(rm), sf), option, shift);
        let lhs = masked(state.reg_or_sp(rn), sf);
        let result = match (subtract, set_flags) {
            (false, false) => masked(lhs.wrapping_add(rhs), sf),
            (false, true) => add_flags(state, lhs, rhs, sf),
            (true, false) => masked(lhs.wrapping_sub(rhs), sf),
            (true, true) => sub_flags(state, lhs, rhs, sf),
        };
        if set_flags {
            state.set_reg(rd, result);
        } else {
            state.set_reg_or_sp(rd, result);
        }
        return Ok(Step::Continue);
    }

    // madd / msub / smaddl / smsubl / umaddl / umsubl / smulh / umulh
    if word & 0x7F00_0000 == 0x1B00_0000 {
        return execute_three_source(state, pc, word);
    }

    // Data processing (1-source): rbit, rev16, rev32, rev64, clz, cls
    if word & 0x7FFF_0000 == 0x5AC0_0000 {
        let sf = word >> 31 != 0;
        let opcode = (word >> 10) & 0x3F;
        let rn = ((word >> 5) & 0x1F) as u8;
        let rd = (word & 0x1F) as u8;
        let src = if sf {
            state.reg(rn)
        } else {
            state.reg(rn) & 0xFFFF_FFFF
        };
        let result = match opcode {
            0 => {
                if sf {
                    src.reverse_bits()
                } else {
                    u64::from((src as u32).reverse_bits())
                }
            }
            1 => {
                if sf {
                    ((src & 0x00FF_00FF_00FF_00FF) << 8)
                        | ((src >> 8) & 0x00FF_00FF_00FF_00FF)
                } else {
                    ((src & 0x00FF_00FF) << 8) | ((src >> 8) & 0x00FF_00FF)
                }
            }
            2 => {
                if sf {
                    u64::from((src as u32).swap_bytes())
                        | (u64::from(((src >> 32) as u32).swap_bytes()) << 32)
                } else {
                    u64::from((src as u32).swap_bytes())
                }
            }
            3 => {
                if !sf {
                    return Err(unsupported(pc, word));
                }
                src.swap_bytes()
            }
            4 => {
                if sf {
                    u64::from(src.leading_zeros())
                } else {
                    u64::from((src as u32).leading_zeros())
                }
            }
            5 => {
                if sf {
                    let sign = ((src as i64) >> 63) as u64;
                    u64::from((src ^ sign).leading_zeros().saturating_sub(1))
                } else {
                    let value = src as u32;
                    let inverted = if value & 0x8000_0000 != 0 {
                        !value
                    } else {
                        value
                    };
                    u64::from(inverted.leading_zeros().saturating_sub(1))
                }
            }
            _ => return Err(unsupported(pc, word)),
        };
        state.set_reg(rd, masked(result, sf));
        return Ok(Step::Continue);
    }

    // udiv / sdiv / lslv / lsrv / asrv / rorv (data processing 2-source)
    if word & 0x7FE0_0000 == 0x1AC0_0000 {
        return execute_two_source(state, pc, word);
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

    // and / orr / eor / ands (immediate)
    if word & 0x1F80_0000 == 0x1200_0000 {
        let sf = word >> 31 != 0;
        let opc = (word >> 29) & 0x3;
        let n = (word >> 22) & 1;
        let immr = (word >> 16) & 0x3F;
        let imms = (word >> 10) & 0x3F;
        let rn = ((word >> 5) & 0x1F) as u8;
        let rd = (word & 0x1F) as u8;
        let immediate = decode_logical_immediate(sf, n, immr, imms)
            .ok_or_else(|| unsupported(pc, word))?;
        let lhs = masked(state.reg(rn), sf);
        let result = match opc {
            0 => lhs & immediate,
            1 => lhs | immediate,
            2 => lhs ^ immediate,
            _ => lhs & immediate,
        };
        let result = masked(result, sf);
        if opc == 0x3 {
            set_nz(state, result, sf);
            state.set_flag(NZCV_C, false);
            state.set_flag(NZCV_V, false);
            state.set_reg(rd, result);
        } else {
            state.set_reg_or_sp(rd, result);
        }
        return Ok(Step::Continue);
    }

    // csel / csinc / csinv / csneg
    if word & 0x3FE0_0800 == 0x1A80_0000 {
        let sf = word >> 31 != 0;
        let else_inv = (word >> 30) & 1 != 0;
        let rm = ((word >> 16) & 0x1F) as u8;
        let cond = (word >> 12) & 0xF;
        let else_inc = (word >> 10) & 1 != 0;
        let rn = ((word >> 5) & 0x1F) as u8;
        let rd = (word & 0x1F) as u8;
        let result = if condition_holds(state.nzcv, cond) {
            masked(state.reg(rn), sf)
        } else {
            let mut value = masked(state.reg(rm), sf);
            if else_inv {
                value = !value & width_mask(sf);
            }
            if else_inc {
                value = value.wrapping_add(1);
            }
            masked(value, sf)
        };
        state.set_reg(rd, result);
        return Ok(Step::Continue);
    }

    // ccmp / ccmn (immediate and register)
    if word & 0x3FE0_0410 == 0x3A40_0000 {
        let sf = word >> 31 != 0;
        let compare = (word >> 30) & 1 != 0;
        let operand = ((word >> 16) & 0x1F) as u8;
        let cond = (word >> 12) & 0xF;
        let immediate = (word >> 11) & 1 != 0;
        let rn = ((word >> 5) & 0x1F) as u8;
        let nzcv = (word & 0xF) << 28;
        if condition_holds(state.nzcv, cond) {
            let lhs = masked(state.reg(rn), sf);
            let rhs = if immediate {
                operand as u64
            } else {
                masked(state.reg(operand), sf)
            };
            if compare {
                sub_flags(state, lhs, rhs, sf);
            } else {
                add_flags(state, lhs, rhs, sf);
            }
        } else {
            state.nzcv = nzcv;
        }
        return Ok(Step::Continue);
    }

    // sbfm / bfm / ubfm
    if word & 0x1F80_0000 == 0x1300_0000 {
        return execute_bitfield(state, pc, word);
    }

    // extr (extract register, alias ror immediate)
    if word & 0x7FA0_0000 == 0x1380_0000 {
        let sf = word >> 31 != 0;
        let n = (word >> 22) & 1 != 0;
        let imms = (word >> 10) & 0x3F;
        if n != sf || (!sf && imms >= 32) {
            return Err(unsupported(pc, word));
        }
        let rm = ((word >> 16) & 0x1F) as u8;
        let rn = ((word >> 5) & 0x1F) as u8;
        let rd = (word & 0x1F) as u8;
        let result = if sf {
            let concat =
                (u128::from(state.reg(rn)) << 64) | u128::from(state.reg(rm));
            (concat >> imms) as u64
        } else {
            let concat = ((state.reg(rn) & 0xFFFF_FFFF) << 32)
                | (state.reg(rm) & 0xFFFF_FFFF);
            ((concat >> imms) & 0xFFFF_FFFF) as u64
        };
        state.set_reg(rd, result);
        return Ok(Step::Continue);
    }

    // ldr / str (register offset), general-purpose and SIMD&FP
    if word & 0x3B20_0C00 == 0x3820_0800 {
        let size = (word >> 30) & 0x3;
        let opc = (word >> 22) & 0x3;
        let vector = (word >> 26) & 1 != 0;
        let option = (word >> 13) & 0x7;
        if option & 0x2 == 0 {
            return Err(unsupported(pc, word));
        }
        let scale = (word >> 12) & 0x1 != 0;
        let rm = ((word >> 16) & 0x1F) as u8;
        let rn = ((word >> 5) & 0x1F) as u8;
        if vector {
            let (bytes, load) = fp_access_info(pc, word)?;
            let shift = if scale { bytes.trailing_zeros() } else { 0 };
            let offset = extend_register(state.reg(rm), option, shift);
            let addr = state.reg_or_sp(rn).wrapping_add(offset);
            execute_fp_load_store(state, memory, pc, word, bytes, load, addr)?;
        } else {
            if size == 3 && opc == 2 {
                // PRFM (register offset) is a hint; there is no cache model.
                return Ok(Step::Continue);
            }
            let kind = load_store_kind(pc, word)?;
            let offset = extend_register(state.reg(rm), option, if scale { size } else { 0 });
            let addr = state.reg_or_sp(rn).wrapping_add(offset);
            execute_load_store(state, memory, pc, word, kind, addr)?;
        }
        return Ok(Step::Continue);
    }

    // ldr (literal)
    if word & 0x3F00_0000 == 0x1800_0000 {
        let opc = (word >> 30) & 0x3;
        if opc == 3 {
            // PRFM (literal) is a hint; there is no cache model.
            return Ok(Step::Continue);
        }
        let kind = match opc {
            0 => LoadStoreKind {
                bytes: 4,
                load: true,
                signed: false,
                truncate_to_32: false,
            },
            1 => LoadStoreKind {
                bytes: 8,
                load: true,
                signed: false,
                truncate_to_32: false,
            },
            2 => LoadStoreKind {
                bytes: 4,
                load: true,
                signed: true,
                truncate_to_32: false,
            },
            _ => unreachable!("opc 3 handled above"),
        };
        let offset = sign_extend((((word >> 5) & 0x7FFFF) as u64) << 2, 21);
        execute_load_store(state, memory, pc, word, kind, pc.wrapping_add(offset))?;
        return Ok(Step::Continue);
    }

    // Advanced SIMD shift by register (SSHL/USHL/SRSHL/URSHL/SQSHL/...)
    if word & 0x8F20_E400 == 0x0E20_4400 {
        return execute_simd_shift_by_register(state, pc, word);
    }

    // Advanced SIMD three same (scalar and vector ADD/SUB/CMTST/CMEQ/...)
    if word & 0x8F20_0400 == 0x0E20_0400 {
        return execute_simd_three_same(state, pc, word);
    }

    // Advanced SIMD three different (long/wide/narrowing integer operations)
    if word & 0x9F20_0C00 == 0x0E20_0000 {
        return execute_simd_three_different(state, pc, word);
    }

    // Advanced SIMD scalar pairwise (ADDP, FADDP, FMAXP/FMINP, FMAXNMP/FMINNMP)
    if word & 0xDF3E_0C00 == 0x5E30_0800 {
        return execute_simd_scalar_pairwise(state, pc, word);
    }

    // Advanced SIMD load/store single structure (LD1/ST1/LD1R/...)
    if word & 0xBF00_0000 == 0x0D00_0000 {
        return execute_simd_ls_single(state, memory, pc, word);
    }

    // Advanced SIMD SCVTF/UCVTF (integer to floating-point, scalar and vector)
    if word & 0x8FA7_FC00 == 0x0E21_D800 {
        return execute_simd_int_to_fp(state, pc, word);
    }

    // Advanced SIMD scalar FCVT* (floating-point to integer in a SIMD scalar register)
    if word & 0xDF27_0C00 == 0x5E21_0800 {
        return execute_simd_fp_to_int_scalar(state, pc, word);
    }

    // Advanced SIMD shift left long by immediate (shift-left-long/SSHLL/USHLL)
    if (word & 0x9FC0_FC00 == 0x0F00_A400 && word & 0x0078_0000 != 0)
        || word & 0xBF3F_FC00 == 0x2E21_3800
    {
        return execute_simd_shift_left_long(state, pc, word);
    }

    // Advanced SIMD two-register miscellaneous (scalar and vector CMEQ #0, ABS, NEG, ...).
    // The selector leaves Q (bit 30) and the scalar bit (bit 28) open; Q=0 with
    // scalar=1 is not an Advanced SIMD encoding and belongs to scalar FP.
    if word & 0x8F3E_0C00 == 0x0E20_0800 && word & 0x5000_0000 != 0x1000_0000 {
        return execute_simd_two_register_misc(state, pc, word);
    }

    // Advanced SIMD across lanes (ADDV, SADDLV/UADDLV, SMAXV/UMAXV, SMINV/UMINV)
    if word & 0x9F3E_0C00 == 0x0E30_0800 {
        return execute_simd_across_lanes(state, pc, word);
    }

    // Advanced SIMD EXT (extract vector from pair of vectors)
    if word & 0xBFE0_8400 == 0x2E00_0000 {
        return execute_simd_ext(state, pc, word);
    }

    // Advanced SIMD permute (UZP1/UZP2/TRN1/TRN2/ZIP1/ZIP2)
    if word & 0xBF20_0C00 == 0x0E00_0800 {
        return execute_simd_permute(state, pc, word);
    }

    // Floating-point immediate (FMOV scalar, immediate)
    if word & 0xFF20_1FE0 == 0x1E20_1000 {
        return execute_fp_immediate(state, pc, word);
    }

    // Floating-point data-processing (1 source): FMOV/FABS/FNEG/FSQRT/FCVT/FRINT*
    if word & 0xFF20_7C00 == 0x1E20_4000 {
        return execute_fp_one_source(state, pc, word);
    }

    // Floating-point data-processing (2 source): FADD/FSUB/FMUL/FDIV/FNMUL/FMAX/FMIN/...
    if word & 0xFF20_0C00 == 0x1E20_0800 {
        return execute_fp_two_source(state, pc, word);
    }

    // Conversion between floating-point and integer/fixed-point (general register)
    if word & 0x7F3E_FC00 == 0x1E22_0000 || word & 0x7F3E_0000 == 0x1E02_0000 {
        return execute_fp_int_to_float(state, pc, word);
    }

    // Floating-point to integer conversion (general register)
    if word & 0x7F22_FC00 == 0x1E20_0000 {
        return execute_fp_to_int_general(state, pc, word);
    }

    // Scalar floating-point compare (FCMP/FCMPE)
    if word & 0xFF20_FC07 == 0x1E20_2000 {
        return execute_fp_compare(state, pc, word);
    }

    // fmov between a general register and the top half of a 64-bit SIMD register
    if word & 0xFFFE_FC00 == 0x9EAE_0000 {
        let to_fp = (word >> 16) & 1 != 0;
        let rn = ((word >> 5) & 0x1F) as u8;
        let rd = (word & 0x1F) as u8;
        if to_fp {
            let value = state.reg(rn);
            state.v[rd as usize] =
                (state.v[rd as usize] & u128::from(u64::MAX))
                    | (u128::from(value) << 64);
        } else {
            let value = (state.v[rn as usize] >> 64) as u64;
            state.set_reg(rd, value);
        }
        return Ok(Step::Continue);
    }

    // fmov between general-purpose and scalar SIMD&FP registers
    if word & 0x7F3E_0000 == 0x1E26_0000 {
        return execute_fmov_general(state, pc, word);
    }

    // Advanced SIMD vector x indexed element (MUL/MLA/MLS by element, ...)
    if word & 0x9F00_0400 == 0x0F00_0000 {
        return execute_simd_vector_indexed_element(state, pc, word);
    }

    // Advanced SIMD shift by immediate (scalar and vector USHR/SSHR/...)
    if word & 0xDFC0_8C00 == 0x5F40_0400
        || (word & 0x9F80_8C00 == 0x0F00_0400 && word & 0x0078_0000 != 0)
    {
        return execute_simd_shift_immediate(state, pc, word);
    }

    // Advanced SIMD modified immediate (MOVI/MVNI/ORR/BIC vector)
    if word & 0x9FF8_0C00 == 0x0F00_0400 {
        let q = (word >> 30) & 1 != 0;
        let op = (word >> 29) & 1 != 0;
        let imm8 = (((word >> 16) & 0x7) << 5) | ((word >> 5) & 0x1F);
        let cmode = (word >> 12) & 0xF;
        let rd = (word & 0x1F) as usize;
        if cmode == 15 && op && !q {
            return Err(unsupported(pc, word));
        }
        let immediate = asimd_imm_const(imm8, cmode, op);
        let old_low = state.v[rd] as u64;
        let old_high = (state.v[rd] >> 64) as u64;
        let (low, high) = if cmode & 1 != 0 && cmode < 12 {
            if op {
                (old_low & immediate, old_high & immediate)
            } else {
                (old_low | immediate, old_high | immediate)
            }
        } else {
            (immediate, if q { immediate } else { 0 })
        };
        let high = if q { high } else { 0 };
        state.v[rd] = (low as u128) | ((high as u128) << 64);
        return Ok(Step::Continue);
    }

    // Advanced SIMD copy: INS (element) / MOV (vector element)
    if word & 0xFFE0_8400 == 0x6E00_0400 {
        return execute_simd_ins_element(state, pc, word);
    }

    // Advanced SIMD copy: DUP (element), vector and scalar variants
    if word & 0xFFE0_8400 == 0x5E00_0400
        || (word & 0xBFE0_8400 == 0x0E00_0400 && (word >> 11) & 0xF == 0)
    {
        return execute_simd_dup_element(state, pc, word);
    }

    // dup (general), umov (Advanced SIMD copy)
    if word & 0xBFE0_8400 == 0x0E00_0400 {
        let q = (word >> 30) & 1 != 0;
        let imm5 = (word >> 16) & 0x1F;
        let subop = (word >> 11) & 0xF;
        let rn = ((word >> 5) & 0x1F) as u8;
        let rd = (word & 0x1F) as u8;
        let esz = if imm5 == 0 { None } else { Some(imm5.trailing_zeros()) };
        let esz = match esz {
            Some(esz) if esz <= 3 => esz,
            _ => return Err(unsupported(pc, word)),
        };
        match subop {
            0x1 => {
                if esz == 3 && !q {
                    return Err(unsupported(pc, word));
                }
                let bits = 8u32 << esz;
                let mask = if bits == 64 {
                    u64::MAX
                } else {
                    (1u64 << bits) - 1
                };
                let value = state.reg(rn) & mask;
                let mut low = 0u64;
                let mut offset = 0;
                while offset < 64 {
                    low |= value << offset;
                    offset += bits;
                }
                let high = if q { low } else { 0 };
                let vector = (low as u128) | ((high as u128) << 64);
                state.v[rd as usize] = vector;
            }
            0x3 => {
                if !q {
                    return Err(unsupported(pc, word));
                }
                let bits = 8u32 << esz;
                let mask = if bits == 64 {
                    u128::from(u64::MAX)
                } else {
                    (1u128 << bits) - 1
                };
                let idx = imm5 >> (esz + 1);
                let shift = idx * bits;
                let value = u128::from(state.reg(rn)) & mask;
                state.v[rd as usize] =
                    (state.v[rd as usize] & !(mask << shift)) | (value << shift);
            }
            0x7 => {
                if (esz == 3) != q {
                    return Err(unsupported(pc, word));
                }
                let idx = (imm5 >> (esz + 1)) as u32;
                let bits = 8u32 << esz;
                let mask = if bits == 64 {
                    u128::from(u64::MAX)
                } else {
                    (1u128 << bits) - 1
                };
                let value = (state.v[rn as usize] >> (idx * bits)) & mask;
                state.set_reg(rd, value as u64);
            }
            _ => return Err(unsupported(pc, word)),
        }
        return Ok(Step::Continue);
    }

    // ldr / str (SIMD&FP, unsigned immediate)
    if word & 0x3F00_0000 == 0x3D00_0000 {
        let (bytes, load) = fp_access_info(pc, word)?;
        let offset = (((word >> 10) & 0xFFF) as u64) << bytes.trailing_zeros();
        let rn = ((word >> 5) & 0x1F) as u8;
        let addr = state.reg_or_sp(rn).wrapping_add(offset);
        execute_fp_load_store(state, memory, pc, word, bytes, load, addr)?;
        return Ok(Step::Continue);
    }

    // ldr / str (SIMD&FP, unscaled immediate, post-index, pre-index)
    if word & 0x3F00_0000 == 0x3C00_0000 && (word >> 21) & 1 == 0 {
        let mode = (word >> 10) & 0x3;
        if mode == 2 {
            return Err(unsupported(pc, word));
        }
        let (bytes, load) = fp_access_info(pc, word)?;
        let imm9 = sign_extend(((word >> 12) & 0x1FF) as u64, 9);
        let rn = ((word >> 5) & 0x1F) as u8;
        let base = state.reg_or_sp(rn);
        let addr = match mode {
            0 | 3 => base.wrapping_add(imm9),
            1 => base,
            _ => unreachable!("mode 2 rejected"),
        };
        execute_fp_load_store(state, memory, pc, word, bytes, load, addr)?;
        match mode {
            1 => state.set_reg_or_sp(rn, base.wrapping_add(imm9)),
            3 => state.set_reg_or_sp(rn, addr),
            _ => {}
        }
        return Ok(Step::Continue);
    }

    // ldp / stp (SIMD&FP)
    if word & 0x3C00_0000 == 0x2C00_0000 {
        return execute_fp_pair(state, memory, pc, word);
    }

    // ldr / str (unsigned immediate)
    if word & 0x3F00_0000 == 0x3900_0000 {
        let size = (word >> 30) & 0x3;
        if size == 3 && (word >> 22) & 0x3 == 2 {
            // PRFM (unsigned immediate) is a hint; there is no cache model.
            return Ok(Step::Continue);
        }
        let kind = load_store_kind(pc, word)?;
        let offset = (((word >> 10) & 0xFFF) as u64) << size;
        let rn = ((word >> 5) & 0x1F) as u8;
        let addr = state.reg_or_sp(rn).wrapping_add(offset);
        execute_load_store(state, memory, pc, word, kind, addr)?;
        return Ok(Step::Continue);
    }

    // ldr / str (unscaled immediate, post-index, pre-index, unprivileged)
    if word & 0x3F00_0000 == 0x3800_0000 && (word >> 21) & 1 == 0 {
        let mode = (word >> 10) & 0x3;
        if mode == 0 && (word >> 30) & 3 == 3 && (word >> 22) & 3 == 2 {
            // PRFM (unscaled immediate) is a hint; there is no cache model.
            return Ok(Step::Continue);
        }
        let kind = load_store_kind(pc, word)?;
        let imm9 = sign_extend(((word >> 12) & 0x1FF) as u64, 9);
        let rn = ((word >> 5) & 0x1F) as u8;
        let base = state.reg_or_sp(rn);
        let addr = match mode {
            0 | 2 => base.wrapping_add(imm9),
            1 => base,
            3 => base.wrapping_add(imm9),
            _ => unreachable!("mode is two bits"),
        };
        execute_load_store(state, memory, pc, word, kind, addr)?;
        match mode {
            1 => state.set_reg_or_sp(rn, base.wrapping_add(imm9)),
            3 => state.set_reg_or_sp(rn, addr),
            _ => {}
        }
        return Ok(Step::Continue);
    }

    // load/store exclusive pair: stxp / ldxp (including acquire/release)
    if word & 0xBFA0_0000 == 0x8820_0000 {
        let elem_bytes: u32 = if (word >> 30) & 1 != 0 { 8 } else { 4 };
        let total_bytes = elem_bytes * 2;
        let load = (word >> 22) & 1 != 0;
        let rs = ((word >> 16) & 0x1F) as u8;
        let rt2 = ((word >> 10) & 0x1F) as u8;
        let rn = ((word >> 5) & 0x1F) as u8;
        let rt = (word & 0x1F) as u8;
        let addr = state.reg_or_sp(rn);
        if load {
            if rs != 31 {
                return Err(unsupported(pc, word));
            }
            let value = read_vector(memory, addr, total_bytes, pc)?;
            let (first, second) = if elem_bytes == 4 {
                (
                    (value as u64) & 0xFFFF_FFFF,
                    ((value >> 32) as u64) & 0xFFFF_FFFF,
                )
            } else {
                (value as u64, (value >> 64) as u64)
            };
            state.set_reg(rt, first);
            state.set_reg(rt2, second);
            state.exclusive = Some((addr, value, total_bytes));
        } else {
            let current = read_vector(memory, addr, total_bytes, pc)?;
            let matches = state.exclusive == Some((addr, current, total_bytes));
            if matches {
                let value = if elem_bytes == 4 {
                    u128::from(state.reg(rt) & 0xFFFF_FFFF)
                        | (u128::from(state.reg(rt2) & 0xFFFF_FFFF) << 32)
                } else {
                    u128::from(state.reg(rt)) | (u128::from(state.reg(rt2)) << 64)
                };
                write_vector(memory, addr, total_bytes, value, pc)?;
            }
            state.set_reg(rs, u64::from(!matches));
            state.exclusive = None;
        }
        return Ok(Step::Continue);
    }

    // load/store exclusive and ordered: stxr / ldxr / stlxr / ldaxr / stlr / ldar
    if word & 0x3F20_0000 == 0x0800_0000 {
        let size = (word >> 30) & 0x3;
        let bytes = 1u32 << size;
        let ordered = (word >> 23) & 1 != 0;
        let load = (word >> 22) & 1 != 0;
        let rs = ((word >> 16) & 0x1F) as u8;
        let rt2 = ((word >> 10) & 0x1F) as u8;
        let rn = ((word >> 5) & 0x1F) as u8;
        let rt = (word & 0x1F) as u8;
        if ordered {
            if rs != 31 || rt2 != 31 {
                return Err(unsupported(pc, word));
            }
            let addr = state.reg_or_sp(rn);
            if load {
                let value = read_vector(memory, addr, bytes, pc)?;
                state.set_reg(rt, value as u64);
            } else {
                write_vector(memory, addr, bytes, u128::from(state.reg(rt)), pc)?;
            }
            return Ok(Step::Continue);
        }
        if rt2 != 31 {
            return Err(unsupported(pc, word));
        }
        let addr = state.reg_or_sp(rn);
        if load {
            if rs != 31 {
                return Err(unsupported(pc, word));
            }
            let value = read_vector(memory, addr, bytes, pc)?;
            state.set_reg(rt, value as u64);
            state.exclusive = Some((addr, value, bytes));
        } else {
            let current = read_vector(memory, addr, bytes, pc)?;
            let matches = state.exclusive == Some((addr, current, bytes));
            if matches {
                write_vector(memory, addr, bytes, u128::from(state.reg(rt)), pc)?;
            }
            state.set_reg(rs, u64::from(!matches));
            state.exclusive = None;
        }
        return Ok(Step::Continue);
    }

    // ldp / stp (scalar, signed offset, pre-index, post-index)
    if word & 0x3C00_0000 == 0x2800_0000 {
        let opc = (word >> 30) & 0x3;
        let mode = (word >> 23) & 0x7;
        let load = (word >> 22) & 1 != 0;
        if opc == 3 || (opc == 1 && !load) || mode > 3 {
            return Err(unsupported(pc, word));
        }
        let bytes: u32 = if opc == 2 { 8 } else { 4 };
        let offset = sign_extend(((word >> 15) & 0x7F) as u64, 7) << bytes.trailing_zeros();
        let rt2 = ((word >> 10) & 0x1F) as u8;
        let rn = ((word >> 5) & 0x1F) as u8;
        let rt = (word & 0x1F) as u8;
        let base = state.reg_or_sp(rn);
        let addr = match mode {
            1 => base,
            _ => base.wrapping_add(offset),
        };
        if load {
            let mut first = read_memory(memory, addr, bytes, pc)?;
            let mut second = read_memory(memory, addr + bytes as u64, bytes, pc)?;
            if opc == 1 {
                first = sign_extend(first, 32);
                second = sign_extend(second, 32);
            }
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

#[derive(Clone, Copy)]
struct LoadStoreKind {
    bytes: u32,
    load: bool,
    signed: bool,
    truncate_to_32: bool,
}

fn load_store_kind(pc: u64, word: u32) -> Result<LoadStoreKind, CpuError> {
    let size = (word >> 30) & 0x3;
    let opc = (word >> 22) & 0x3;
    let bytes = 1u32 << size;
    let kind = match (opc, size) {
        (0, _) => LoadStoreKind {
            bytes,
            load: false,
            signed: false,
            truncate_to_32: false,
        },
        (1, 0..=2) => LoadStoreKind {
            bytes,
            load: true,
            signed: false,
            truncate_to_32: true,
        },
        (1, 3) => LoadStoreKind {
            bytes,
            load: true,
            signed: false,
            truncate_to_32: false,
        },
        (2, 0..=2) => LoadStoreKind {
            bytes,
            load: true,
            signed: true,
            truncate_to_32: false,
        },
        (3, 0..=1) => LoadStoreKind {
            bytes,
            load: true,
            signed: true,
            truncate_to_32: true,
        },
        _ => return Err(unsupported(pc, word)),
    };
    Ok(kind)
}

fn execute_load_store(
    state: &mut CpuState,
    memory: &mut AddressSpace,
    pc: u64,
    word: u32,
    kind: LoadStoreKind,
    addr: u64,
) -> Result<(), CpuError> {
    let rt = (word & 0x1F) as u8;
    if kind.load {
        let raw = read_memory(memory, addr, kind.bytes, pc)?;
        let value = if kind.signed {
            sign_extend(raw, kind.bytes * 8)
        } else {
            raw
        };
        let value = if kind.truncate_to_32 {
            masked(value, false)
        } else {
            value
        };
        state.set_reg(rt, value);
    } else {
        write_memory(memory, addr, kind.bytes, state.reg(rt), pc)?;
    }
    Ok(())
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

/// Decodes the `N:immr:imms` fields of an AArch64 logical immediate.
///
/// Returns `None` for reserved encodings (the `N=0, imms=11111x` gap, a 64
/// bit element with `N=0`, or an all-ones run length).
fn decode_logical_immediate(sf: bool, n: u32, immr: u32, imms: u32) -> Option<u64> {
    if !sf && n != 0 {
        return None;
    }
    let pattern = (n << 6) | ((!imms) & 0x3F);
    if pattern < 2 {
        return None;
    }
    let len = pattern.ilog2();
    let esize = 1u32 << len;
    if esize > 64 || (!sf && esize > 32) {
        return None;
    }
    let levels = esize - 1;
    let s = imms & levels;
    if s == levels {
        return None;
    }
    let r = immr & levels;
    let mut element = (1u64 << (s + 1)) - 1;
    if r != 0 {
        element = (element >> r) | (element << (esize - r));
        if esize < 64 {
            element &= (1u64 << esize) - 1;
        }
    }
    let mut mask = element;
    let mut filled = esize;
    while filled < 64 {
        mask |= mask << filled;
        filled *= 2;
    }
    Some(masked(mask, sf))
}

fn extend_register(value: u64, option: u32, shift: u32) -> u64 {
    let width = match option & 0x3 {
        0 => 8,
        1 => 16,
        2 => 32,
        _ => 64,
    };
    let extended = if width == 64 {
        value
    } else {
        let low = value & ((1u64 << width) - 1);
        if option & 0x4 != 0 {
            sign_extend(low, width)
        } else {
            low
        }
    };
    extended << shift
}

fn condition_holds(nzcv: u32, cond: u32) -> bool {
    let n = nzcv & NZCV_N != 0;
    let z = nzcv & NZCV_Z != 0;
    let c = nzcv & NZCV_C != 0;
    let v = nzcv & NZCV_V != 0;
    match cond {
        0x0 => z,
        0x1 => !z,
        0x2 => c,
        0x3 => !c,
        0x4 => n,
        0x5 => !n,
        0x6 => v,
        0x7 => !v,
        0x8 => c && !z,
        0x9 => !c || z,
        0xA => n == v,
        0xB => n != v,
        0xC => !z && n == v,
        0xD => z || n != v,
        _ => true,
    }
}

fn asimd_imm_const(imm: u32, cmode: u32, op: bool) -> u64 {
    let mut value = imm & 0xFF;
    match cmode {
        0 | 1 => {}
        2 | 3 => value <<= 8,
        4 | 5 => value <<= 16,
        6 | 7 => value <<= 24,
        8 | 9 => value |= value << 16,
        10 | 11 => value = (value << 8) | (value << 24),
        12 => value = (value << 8) | 0xFF,
        13 => value = (value << 16) | 0xFFFF,
        14 => {
            if op {
                let mut expanded = 0u64;
                for bit in 0..8 {
                    if value & (1 << bit) != 0 {
                        expanded |= 0xFFu64 << (bit * 8);
                    }
                }
                return expanded;
            }
            value |= (value << 8) | (value << 16) | (value << 24);
        }
        15 => {
            if op {
                let mut expanded = u64::from(value & 0x3F) << 48;
                if value & 0x80 != 0 {
                    expanded |= 0x8000_0000_0000_0000;
                }
                if value & 0x40 != 0 {
                    expanded |= 0x3FC0_0000_0000_0000;
                } else {
                    expanded |= 0x4000_0000_0000_0000;
                }
                return expanded;
            }
            value = ((value & 0x80) << 24)
                | ((value & 0x3F) << 19)
                | if value & 0x40 != 0 {
                    0x1F << 25
                } else {
                    1 << 30
                };
        }
        _ => unreachable!(),
    }
    if op {
        value = !value;
    }
    u64::from(value) | (u64::from(value) << 32)
}

fn low_mask(bits: u32) -> u64 {
    if bits >= 64 {
        u64::MAX
    } else if bits == 0 {
        0
    } else {
        (1u64 << bits) - 1
    }
}

fn execute_bitfield(
    state: &mut CpuState,
    pc: u64,
    word: u32,
) -> Result<Step, CpuError> {
    let sf = word >> 31 != 0;
    let opc = (word >> 29) & 0x3;
    let n = (word >> 22) & 1;
    let immr = (word >> 16) & 0x3F;
    let imms = (word >> 10) & 0x3F;
    if opc == 3 || n != u32::from(sf) || (!sf && (immr >= 32 || imms >= 32)) {
        return Err(unsupported(pc, word));
    }
    let bitsize = width_bits(sf);
    let rn = ((word >> 5) & 0x1F) as u8;
    let rd = (word & 0x1F) as u8;
    let src = state.reg(rn);
    let result = match opc {
        0 => {
            // SBFM
            if imms >= immr {
                let len = imms - immr + 1;
                let field = (src >> immr) & low_mask(len);
                masked(sign_extend(field, len), sf)
            } else {
                let mut len = imms + 1;
                let pos = (bitsize - immr) & (bitsize - 1);
                let mut tmp = src;
                if len < immr {
                    tmp = sign_extend(src & low_mask(len), len);
                    len = immr;
                }
                masked((tmp & low_mask(len)) << pos, sf)
            }
        }
        1 => {
            // BFM
            let dst = state.reg(rd);
            let (src_bits, len, pos) = if imms >= immr {
                (src >> immr, imms - immr + 1, 0)
            } else {
                (src, imms + 1, (bitsize - immr) & (bitsize - 1))
            };
            let field_mask = low_mask(len) << pos;
            let result = (dst & !field_mask) | ((src_bits & low_mask(len)) << pos);
            masked(result, sf)
        }
        2 => {
            // UBFM
            if imms >= immr {
                let len = imms - immr + 1;
                (src >> immr) & low_mask(len)
            } else {
                let len = imms + 1;
                let pos = (bitsize - immr) & (bitsize - 1);
                masked((src & low_mask(len)) << pos, sf)
            }
        }
        _ => unreachable!("opc 3 rejected above"),
    };
    state.set_reg(rd, masked(result, sf));
    Ok(Step::Continue)
}

fn execute_two_source(
    state: &mut CpuState,
    pc: u64,
    word: u32,
) -> Result<Step, CpuError> {
    let sf = word >> 31 != 0;
    let rm = ((word >> 16) & 0x1F) as u8;
    let opcode = (word >> 10) & 0x3F;
    let rn = ((word >> 5) & 0x1F) as u8;
    let rd = (word & 0x1F) as u8;
    let lhs_raw = state.reg(rn);
    let rhs_raw = state.reg(rm);
    let result = match opcode {
        0x02 => {
            // UDIV
            let lhs = masked(lhs_raw, sf);
            let rhs = masked(rhs_raw, sf);
            if rhs == 0 {
                0
            } else {
                masked(lhs / rhs, sf)
            }
        }
        0x03 => {
            // SDIV
            if sf {
                let lhs = lhs_raw as i64;
                let rhs = rhs_raw as i64;
                let value = if rhs == 0 {
                    0
                } else if lhs == i64::MIN && rhs == -1 {
                    lhs
                } else {
                    lhs / rhs
                };
                value as u64
            } else {
                let lhs = lhs_raw as u32 as i32;
                let rhs = rhs_raw as u32 as i32;
                let value = if rhs == 0 {
                    0
                } else if lhs == i32::MIN && rhs == -1 {
                    lhs
                } else {
                    lhs / rhs
                };
                value as u32 as u64
            }
        }
        0x08 => {
            // LSLV
            if sf {
                lhs_raw.wrapping_shl((rhs_raw & 63) as u32)
            } else {
                (lhs_raw as u32).wrapping_shl((rhs_raw & 31) as u32) as u64
            }
        }
        0x09 => {
            // LSRV
            if sf {
                lhs_raw >> (rhs_raw & 63)
            } else {
                ((lhs_raw as u32) >> (rhs_raw & 31)) as u64
            }
        }
        0x0A => {
            // ASRV
            if sf {
                ((lhs_raw as i64) >> (rhs_raw & 63)) as u64
            } else {
                (((lhs_raw as u32) as i32) >> (rhs_raw & 31)) as u32 as u64
            }
        }
        0x0B => {
            // RORV
            if sf {
                lhs_raw.rotate_right((rhs_raw & 63) as u32)
            } else {
                (lhs_raw as u32).rotate_right((rhs_raw & 31) as u32) as u64
            }
        }
        _ => return Err(unsupported(pc, word)),
    };
    state.set_reg(rd, masked(result, sf));
    Ok(Step::Continue)
}

fn execute_three_source(
    state: &mut CpuState,
    pc: u64,
    word: u32,
) -> Result<Step, CpuError> {
    let sf = word >> 31 != 0;
    let subtype = (word >> 21) & 0x7;
    let op = (word >> 15) & 1 != 0;
    let rm = ((word >> 16) & 0x1F) as u8;
    let ra = ((word >> 10) & 0x1F) as u8;
    let rn = ((word >> 5) & 0x1F) as u8;
    let rd = (word & 0x1F) as u8;
    let result = match subtype {
        0 => {
            // MADD / MSUB
            let lhs = masked(state.reg(rn), sf);
            let rhs = masked(state.reg(rm), sf);
            let acc = masked(state.reg(ra), sf);
            if op {
                acc.wrapping_sub(lhs.wrapping_mul(rhs))
            } else {
                acc.wrapping_add(lhs.wrapping_mul(rhs))
            }
        }
        1 => {
            // SMADDL / SMSUBL
            if !sf {
                return Err(unsupported(pc, word));
            }
            let lhs = state.reg(rn) as u32 as i32 as i64;
            let rhs = state.reg(rm) as u32 as i32 as i64;
            let acc = state.reg(ra) as i64;
            let product = lhs.wrapping_mul(rhs);
            (if op {
                acc.wrapping_sub(product)
            } else {
                acc.wrapping_add(product)
            }) as u64
        }
        2 => {
            // SMULH
            if !sf || op || ra != 31 {
                return Err(unsupported(pc, word));
            }
            let lhs = state.reg(rn) as i64 as i128;
            let rhs = state.reg(rm) as i64 as i128;
            (lhs.wrapping_mul(rhs) >> 64) as u64
        }
        5 => {
            // UMADDL / UMSUBL
            if !sf {
                return Err(unsupported(pc, word));
            }
            let lhs = (state.reg(rn) as u32) as u64;
            let rhs = (state.reg(rm) as u32) as u64;
            let acc = state.reg(ra);
            let product = lhs.wrapping_mul(rhs);
            if op {
                acc.wrapping_sub(product)
            } else {
                acc.wrapping_add(product)
            }
        }
        6 => {
            // UMULH
            if !sf || op || ra != 31 {
                return Err(unsupported(pc, word));
            }
            let lhs = state.reg(rn) as u128;
            let rhs = state.reg(rm) as u128;
            (lhs.wrapping_mul(rhs) >> 64) as u64
        }
        _ => return Err(unsupported(pc, word)),
    };
    state.set_reg(rd, masked(result, sf));
    Ok(Step::Continue)
}

fn execute_simd_ext(
    state: &mut CpuState,
    pc: u64,
    word: u32,
) -> Result<Step, CpuError> {
    let q = (word >> 30) & 1 != 0;
    let rm = ((word >> 16) & 0x1F) as usize;
    let imm4 = (word >> 11) & 0xF;
    let rn = ((word >> 5) & 0x1F) as usize;
    let rd = (word & 0x1F) as usize;
    if !q && imm4 & 8 != 0 {
        return Err(unsupported(pc, word));
    }
    let position = (imm4 * 8) as usize;
    if q {
        let lo = state.v[rn];
        let hi = state.v[rm];
        state.v[rd] = if position == 0 {
            lo
        } else {
            (lo >> position) | (hi << (128 - position))
        };
    } else {
        let lo = state.v[rn] as u64;
        let hi = state.v[rm] as u64;
        let result = if position == 0 {
            lo
        } else {
            (lo >> position) | (hi << (64 - position))
        };
        state.v[rd] = u128::from(result);
    }
    Ok(Step::Continue)
}

fn execute_simd_permute(
    state: &mut CpuState,
    pc: u64,
    word: u32,
) -> Result<Step, CpuError> {
    let q = (word >> 30) & 1 != 0;
    let size = (word >> 22) & 0x3;
    let rm = ((word >> 16) & 0x1F) as usize;
    let opcode = (word >> 12) & 0xF;
    let rn = ((word >> 5) & 0x1F) as usize;
    let rd = (word & 0x1F) as usize;
    if size == 3 && !q {
        return Err(unsupported(pc, word));
    }
    let bits = 8u32 << size;
    let mask = if bits == 64 {
        u64::MAX
    } else {
        (1u64 << bits) - 1
    };
    let lane_count = (if q { 128 } else { 64 }) / bits as usize;
    let half = lane_count / 2;
    let lane = |vector: u128, index: usize| -> u64 {
        ((vector >> (index * bits as usize)) as u64) & mask
    };
    let a = state.v[rn];
    let b = state.v[rm];
    let mut result = 0u128;
    for i in 0..lane_count {
        let value = match opcode {
            // UZP1: even elements of each source, concatenated.
            0x1 => {
                if i < half {
                    lane(a, i * 2)
                } else {
                    lane(b, (i - half) * 2)
                }
            }
            // UZP2: odd elements of each source, concatenated.
            0x5 => {
                if i < half {
                    lane(a, i * 2 + 1)
                } else {
                    lane(b, (i - half) * 2 + 1)
                }
            }
            // TRN1: even elements interleaved from the two sources.
            0x2 => {
                if i % 2 == 0 {
                    lane(a, i)
                } else {
                    lane(b, i - 1)
                }
            }
            // TRN2: odd elements interleaved from the two sources.
            0x6 => {
                if i % 2 == 0 {
                    lane(a, i + 1)
                } else {
                    lane(b, i)
                }
            }
            // ZIP1: lower halves interleaved element by element.
            0x3 => {
                if i % 2 == 0 {
                    lane(a, i / 2)
                } else {
                    lane(b, i / 2)
                }
            }
            // ZIP2: upper halves interleaved element by element.
            0x7 => {
                if i % 2 == 0 {
                    lane(a, half + i / 2)
                } else {
                    lane(b, half + i / 2)
                }
            }
            _ => return Err(unsupported(pc, word)),
        };
        result |= u128::from(value) << (i * bits as usize);
    }
    state.v[rd] = result;
    Ok(Step::Continue)
}

fn shift_by_register_lane(
    lane: u64,
    shift_raw: i8,
    esize: u32,
    unsigned: bool,
    rounding: bool,
    saturating: bool,
) -> u64 {
    let mask = if esize == 64 {
        u64::MAX
    } else {
        (1u64 << esize) - 1
    };
    let lane = lane & mask;
    let esize_i = esize as i32;
    let shift = (shift_raw as i32).clamp(-(esize_i + 1), esize_i + 1);
    if unsigned {
        let max = if esize == 64 {
            u128::from(u64::MAX)
        } else {
            (1u128 << esize) - 1
        };
        let element = u128::from(lane);
        let value = if shift >= 0 {
            let sh = shift as u32;
            if saturating {
                if element == 0 {
                    0
                } else if sh >= esize || (element << sh) > max {
                    max
                } else {
                    element << sh
                }
            } else if sh >= esize {
                0
            } else {
                (element << sh) & max
            }
        } else {
            let sh = (-shift) as u32;
            let adjusted = if rounding {
                element + (1u128 << (sh - 1))
            } else {
                element
            };
            let shifted = adjusted >> sh;
            if saturating {
                shifted.min(max)
            } else {
                shifted & max
            }
        };
        (value & max) as u64
    } else {
        let element = if esize == 64 {
            (lane as i64) as i128
        } else {
            (((lane << (64 - esize)) as i64) >> (64 - esize)) as i128
        };
        let min = -(1i128 << (esize - 1));
        let max = (1i128 << (esize - 1)) - 1;
        let value = if shift >= 0 {
            let sh = shift as u32;
            if saturating {
                if element == 0 {
                    0
                } else if sh >= esize {
                    if element > 0 {
                        max
                    } else {
                        min
                    }
                } else {
                    (element << sh).clamp(min, max)
                }
            } else if sh >= esize {
                0
            } else {
                element << sh
            }
        } else {
            let sh = (-shift) as u32;
            let adjusted = if rounding {
                element + (1i128 << (sh - 1))
            } else {
                element
            };
            let shifted = adjusted >> sh;
            if saturating {
                shifted.clamp(min, max)
            } else {
                shifted
            }
        };
        (value as u64) & mask
    }
}

fn execute_simd_shift_by_register(
    state: &mut CpuState,
    pc: u64,
    word: u32,
) -> Result<Step, CpuError> {
    let scalar = (word >> 28) & 1 != 0;
    let q = (word >> 30) & 1 != 0;
    let unsigned = (word >> 29) & 1 != 0;
    let size = (word >> 22) & 0x3;
    let rm = ((word >> 16) & 0x1F) as usize;
    let rounding = (word >> 12) & 1 != 0;
    let saturating = (word >> 11) & 1 != 0;
    let rn = ((word >> 5) & 0x1F) as usize;
    let rd = (word & 0x1F) as usize;
    if scalar {
        if !q || (!saturating && size != 3) {
            return Err(unsupported(pc, word));
        }
    } else if size == 3 && !q {
        return Err(unsupported(pc, word));
    }
    let esize = 8u32 << size;
    let elements = if scalar { 1u32 } else { (64u32 << q as u32) / esize };
    let operand1 = state.v[rn];
    let operand2 = state.v[rm];
    let mut result = 0u128;
    for lane in 0..elements {
        let shift = lane * esize;
        let lhs = ((operand1 >> shift) as u64) & if esize == 64 { u64::MAX } else { (1u64 << esize) - 1 };
        let shift_raw = (operand2 >> shift) as u8 as i8;
        let value = shift_by_register_lane(
            lhs,
            shift_raw,
            esize,
            unsigned,
            rounding,
            saturating,
        );
        result |= u128::from(value) << shift;
    }
    state.v[rd] = result;
    Ok(Step::Continue)
}

fn execute_simd_three_same(
    state: &mut CpuState,
    pc: u64,
    word: u32,
) -> Result<Step, CpuError> {
    let scalar = (word >> 28) & 1 != 0;
    let q = (word >> 30) & 1 != 0;
    let u = (word >> 29) & 1 != 0;
    let size = (word >> 22) & 0x3;
    let rm = ((word >> 16) & 0x1F) as usize;
    let opcode = (word >> 11) & 0x1F;
    let rn = ((word >> 5) & 0x1F) as usize;
    let rd = (word & 0x1F) as usize;
    if scalar {
        if !q || size != 3 || (opcode != 0x10 && opcode != 0x11) {
            return Err(unsupported(pc, word));
        }
    } else if opcode != 3 && size == 3 && !q {
        return Err(unsupported(pc, word));
    }
    match (u, opcode) {
        (_, 3) => {
            // Logical vector instructions: AND/BIC/ORR/ORN and EOR/BSL/BIT/BIF.
            let mask = if q { u128::MAX } else { u128::from(u64::MAX) };
            let rn_val = state.v[rn] & mask;
            let rm_val = state.v[rm] & mask;
            let old_dest = state.v[rd] & mask;
            let result = match (u, size) {
                (false, 0) => rn_val & rm_val,
                (false, 1) => rn_val & !rm_val,
                (false, 2) => rn_val | rm_val,
                (false, 3) => rn_val | !rm_val,
                (true, 0) => rn_val ^ rm_val,
                (true, 1) => (rn_val & old_dest) | (rm_val & !old_dest),
                (true, 2) => (old_dest & !rm_val) | (rn_val & rm_val),
                (true, 3) => (old_dest & rm_val) | (rn_val & !rm_val),
                _ => unreachable!("logical op2 is 2 bits"),
            };
            state.v[rd] = result & mask;
            Ok(Step::Continue)
        }
        (false, 0x11) | (true, 0x11) => {
            // CMTST / CMEQ (vector, register).
            let bits = 8u32 << size;
            let mask = if bits == 64 {
                u64::MAX
            } else {
                (1u64 << bits) - 1
            };
            let lane_count = if scalar {
                1
            } else {
                (if q { 128 } else { 64 }) / bits as usize
            };
            let lhs = state.v[rn];
            let rhs = state.v[rm];
            let mut result = 0u128;
            for lane in 0..lane_count {
                let shift = lane * bits as usize;
                let a = ((lhs >> shift) as u64) & mask;
                let b = ((rhs >> shift) as u64) & mask;
                let value = if u {
                    if a == b { mask } else { 0 }
                } else if a & b != 0 {
                    mask
                } else {
                    0
                };
                result |= u128::from(value) << shift;
            }
            state.v[rd] = result;
            Ok(Step::Continue)
        }
        (false, 0x10) | (true, 0x10) => {
            // ADD / SUB (vector)
            let bits = 8u32 << size;
            let mask = if bits == 64 {
                u64::MAX
            } else {
                (1u64 << bits) - 1
            };
            let lane_count = 128 / bits;
            let lanes = if scalar {
                1
            } else if q {
                lane_count
            } else {
                lane_count / 2
            } as usize;
            let lhs = state.v[rn];
            let rhs = state.v[rm];
            let mut result = 0u128;
            for lane in 0..lanes {
                let shift = lane * bits as usize;
                let a = ((lhs >> shift) as u64) & mask;
                let b = ((rhs >> shift) as u64) & mask;
                let value = if u {
                    a.wrapping_sub(b) & mask
                } else {
                    a.wrapping_add(b) & mask
                };
                result |= u128::from(value) << shift;
            }
            state.v[rd] = result;
            Ok(Step::Continue)
        }
        (false, 0x13) => {
            // MUL (vector): lane-wise wrapping multiply.
            let bits = 8u32 << size;
            let mask = if bits == 64 {
                u64::MAX
            } else {
                (1u64 << bits) - 1
            };
            let lane_count = (if q { 128 } else { 64 }) / bits as usize;
            let lhs = state.v[rn];
            let rhs = state.v[rm];
            let mut result = 0u128;
            for lane in 0..lane_count {
                let shift = lane * bits as usize;
                let a = ((lhs >> shift) as u64) & mask;
                let b = ((rhs >> shift) as u64) & mask;
                let product = a.wrapping_mul(b) & mask;
                result |= u128::from(product) << shift;
            }
            state.v[rd] = result;
            Ok(Step::Continue)
        }
        (false, 20) | (true, 20) | (false, 21) | (true, 21) | (false, 23) => {
            // SMAXP/UMAXP, SMINP/UMINP, ADDP (vector pairwise).
            let bits = 8u32 << size;
            let mask = if bits == 64 {
                u64::MAX
            } else {
                (1u64 << bits) - 1
            };
            let lane_count = (if q { 128 } else { 64 }) / bits as usize;
            let lanes_per_source = lane_count / 2;
            let lhs = state.v[rn];
            let rhs = state.v[rm];
            let lane = |vector: u128, index: usize| -> u64 {
                ((vector >> (index * bits as usize)) as u64) & mask
            };
            let signed_lane = |value: u64| -> i64 {
                if bits == 64 {
                    value as i64
                } else {
                    let sign = 1u64 << (bits - 1);
                    if value & sign != 0 {
                        (value | !mask) as i64
                    } else {
                        value as i64
                    }
                }
            };
            let mut result = 0u128;
            for i in 0..lane_count {
                let source = if i < lanes_per_source { lhs } else { rhs };
                let base = (if i < lanes_per_source { i } else { i - lanes_per_source }) * 2;
                let a = lane(source, base);
                let b = lane(source, base + 1);
                let value = match (u, opcode) {
                    (_, 23) => a.wrapping_add(b) & mask,
                    (false, 20) => {
                        if signed_lane(a) >= signed_lane(b) { a } else { b }
                    }
                    (true, 20) => a.max(b),
                    (false, 21) => {
                        if signed_lane(a) <= signed_lane(b) { a } else { b }
                    }
                    (true, 21) => a.min(b),
                    _ => unreachable!("pairwise opcode matched above"),
                };
                result |= u128::from(value) << (i * bits as usize);
            }
            state.v[rd] = result;
            Ok(Step::Continue)
        }
        _ => Err(unsupported(pc, word)),
    }
}

fn execute_simd_three_different(
    state: &mut CpuState,
    pc: u64,
    word: u32,
) -> Result<Step, CpuError> {
    let q = (word >> 30) & 1 != 0;
    let u = (word >> 29) & 1 != 0;
    let size = (word >> 22) & 0x3;
    let rm = ((word >> 16) & 0x1F) as usize;
    let opcode = (word >> 11) & 0x1F;
    let rn = ((word >> 5) & 0x1F) as usize;
    let rd = (word & 0x1F) as usize;
    if size == 3 {
        return Err(unsupported(pc, word));
    }
    let esize = 8u32 << size;
    let wide = esize * 2;
    let lanes = (64 / esize) as usize;
    let narrow_mask = (1u64 << esize) - 1;
    let wide_mask_u128 = (1u128 << wide) - 1;
    let half_shift = if q { 64 } else { 0 };
    let extend = |value: u64, signed: bool| -> u128 {
        if signed && value & (1u64 << (esize - 1)) != 0 {
            (!0u128 << esize) | u128::from(value)
        } else {
            u128::from(value)
        }
    };
    let narrow_lane = |vector: u128, lane: usize| -> u64 {
        ((vector >> (half_shift + lane * esize as usize)) as u64) & narrow_mask
    };
    let wide_lane = |vector: u128, lane: usize| -> u64 {
        ((vector >> (lane * wide as usize)) as u64) & (wide_mask_u128 as u64)
    };

    match opcode {
        0x00 | 0x04 => {
            // SADDL/UADDL and SSUBL/USUBL (long, non-widening operands).
            let lhs = state.v[rn];
            let rhs = state.v[rm];
            let signed = !u;
            let mut result = 0u128;
            for lane in 0..lanes {
                let a = extend(narrow_lane(lhs, lane), signed);
                let b = extend(narrow_lane(rhs, lane), signed);
                let value = if opcode == 0x00 {
                    a.wrapping_add(b)
                } else {
                    a.wrapping_sub(b)
                } & wide_mask_u128;
                result |= value << (lane * wide as usize);
            }
            state.v[rd] = result;
            Ok(Step::Continue)
        }
        0x02 | 0x06 => {
            // SADDW/UADDW and SSUBW/USUBW (wide first source).
            let lhs = state.v[rn];
            let rhs = state.v[rm];
            let signed = !u;
            let mut result = 0u128;
            for lane in 0..lanes {
                let a = u128::from(wide_lane(lhs, lane));
                let b = extend(narrow_lane(rhs, lane), signed);
                let value = if opcode == 0x02 {
                    a.wrapping_add(b)
                } else {
                    a.wrapping_sub(b)
                } & wide_mask_u128;
                result |= value << (lane * wide as usize);
            }
            state.v[rd] = result;
            Ok(Step::Continue)
        }
        0x0E | 0x0A => {
            // SABDL/UABDL and SABAL/UABAL (absolute difference, optionally accumulating).
            let lhs = state.v[rn];
            let rhs = state.v[rm];
            let old = state.v[rd];
            let signed = !u;
            let mut result = 0u128;
            for lane in 0..lanes {
                let a = extend(narrow_lane(lhs, lane), signed);
                let b = extend(narrow_lane(rhs, lane), signed);
                let diff = if opcode == 0x0E {
                    if signed {
                        let (a, b) = (a as i128, b as i128);
                        a.wrapping_sub(b).unsigned_abs()
                    } else if a >= b {
                        a - b
                    } else {
                        b - a
                    }
                } else {
                    let old_lane = u128::from(wide_lane(old, lane));
                    let diff = if signed {
                        let (a, b) = (a as i128, b as i128);
                        a.wrapping_sub(b).unsigned_abs()
                    } else if a >= b {
                        a - b
                    } else {
                        b - a
                    };
                    old_lane.wrapping_add(diff) & wide_mask_u128
                };
                result |= (diff & wide_mask_u128) << (lane * wide as usize);
            }
            state.v[rd] = result;
            Ok(Step::Continue)
        }
        0x18 | 0x10 | 0x14 => {
            // SMULL/UMULL, SMLAL/UMLAL and SMLSL/UMLSL (multiply long).
            let lhs = state.v[rn];
            let rhs = state.v[rm];
            let old = state.v[rd];
            let signed = !u;
            let mut result = 0u128;
            for lane in 0..lanes {
                let a = narrow_lane(lhs, lane);
                let b = narrow_lane(rhs, lane);
                let product = if signed {
                    let (a, b) = (extend(a, true) as i128, extend(b, true) as i128);
                    (a.wrapping_mul(b) as u128) & wide_mask_u128
                } else {
                    u128::from(a).wrapping_mul(u128::from(b)) & wide_mask_u128
                };
                let value = match opcode {
                    0x18 => product,
                    0x10 => (product + u128::from(wide_lane(old, lane))) & wide_mask_u128,
                    _ => (u128::from(wide_lane(old, lane)).wrapping_sub(product)) & wide_mask_u128,
                };
                result |= value << (lane * wide as usize);
            }
            state.v[rd] = result;
            Ok(Step::Continue)
        }
        _ => Err(unsupported(pc, word)),
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ScalarPairwiseFpOp {
    Add,
    Max,
    Min,
    MaxNum,
    MinNum,
}

fn execute_simd_scalar_pairwise(
    state: &mut CpuState,
    pc: u64,
    word: u32,
) -> Result<Step, CpuError> {
    let u = (word >> 29) & 1 != 0;
    let o1 = (word >> 23) & 1 != 0;
    let sz = (word >> 22) & 1 != 0;
    let opcode = (word >> 12) & 0x1F;
    let rn = ((word >> 5) & 0x1F) as usize;
    let rd = (word & 0x1F) as usize;

    if !u && o1 && sz {
        if opcode != 0x1B {
            return Err(unsupported(pc, word));
        }
        // ADDP (scalar): add the two 64-bit lanes of Vn.
        let operand = state.v[rn];
        let low = operand as u64;
        let high = (operand >> 64) as u64;
        state.v[rd] = u128::from(low.wrapping_add(high));
        return Ok(Step::Continue);
    }

    let (width, op) = if !u {
        if sz {
            return Err(unsupported(pc, word));
        }
        let op = match (opcode, o1) {
            (0x0C, false) => ScalarPairwiseFpOp::MaxNum,
            (0x0C, true) => ScalarPairwiseFpOp::MinNum,
            (0x0D, false) => ScalarPairwiseFpOp::Add,
            (0x0F, false) => ScalarPairwiseFpOp::Max,
            (0x0F, true) => ScalarPairwiseFpOp::Min,
            _ => return Err(unsupported(pc, word)),
        };
        (16u32, op)
    } else {
        let width = if sz { 64 } else { 32 };
        let op = match (opcode, o1) {
            (0x0C, false) => ScalarPairwiseFpOp::MaxNum,
            (0x0C, true) => ScalarPairwiseFpOp::MinNum,
            (0x0D, false) => ScalarPairwiseFpOp::Add,
            (0x0F, false) => ScalarPairwiseFpOp::Max,
            (0x0F, true) => ScalarPairwiseFpOp::Min,
            _ => return Err(unsupported(pc, word)),
        };
        (width, op)
    };

    let operand = state.v[rn];
    let (element1, element2) = match width {
        16 => (
            (operand & 0xFFFF) as u64,
            ((operand >> 16) & 0xFFFF) as u64,
        ),
        32 => (
            (operand & 0xFFFF_FFFF) as u64,
            ((operand >> 32) & 0xFFFF_FFFF) as u64,
        ),
        64 => (operand as u64, (operand >> 64) as u64),
        _ => unreachable!("validated element width"),
    };
    let result = scalar_pairwise_fp(element1, element2, width, op);
    state.v[rd] = u128::from(result);
    Ok(Step::Continue)
}

fn scalar_pairwise_fp(bits1: u64, bits2: u64, width: u32, op: ScalarPairwiseFpOp) -> u64 {
    match op {
        ScalarPairwiseFpOp::Add => match width {
            16 => u64::from(f64_to_half_bits(
                half_bits_to_f64(bits1 as u16) + half_bits_to_f64(bits2 as u16),
            )),
            32 => u64::from((f32::from_bits(bits1 as u32) + f32::from_bits(bits2 as u32)).to_bits()),
            64 => (f64::from_bits(bits1) + f64::from_bits(bits2)).to_bits(),
            _ => unreachable!("validated element width"),
        },
        ScalarPairwiseFpOp::Max
        | ScalarPairwiseFpOp::Min
        | ScalarPairwiseFpOp::MaxNum
        | ScalarPairwiseFpOp::MinNum => {
            let mask = match width {
                16 => 0xFFFF,
                32 => 0xFFFF_FFFF,
                64 => u64::MAX,
                _ => unreachable!("validated element width"),
            };
            let bits1 = bits1 & mask;
            let bits2 = bits2 & mask;
            let nan1 = fp_lane_is_nan(bits1, width);
            let nan2 = fp_lane_is_nan(bits2, width);
            let is_min = matches!(
                op,
                ScalarPairwiseFpOp::Min | ScalarPairwiseFpOp::MinNum
            );
            let numeric = matches!(
                op,
                ScalarPairwiseFpOp::MaxNum | ScalarPairwiseFpOp::MinNum
            );
            if numeric {
                if nan1 && nan2 {
                    return fp_nan_bits(width);
                }
                if nan1 {
                    return bits2;
                }
                if nan2 {
                    return bits1;
                }
            } else if nan1 || nan2 {
                return fp_nan_bits(width);
            }
            let a = fp_lane_to_f64(bits1, width);
            let b = fp_lane_to_f64(bits2, width);
            let choose_first = if is_min {
                a < b || (a == b && a == 0.0 && a.is_sign_negative())
            } else {
                a > b || (a == b && a == 0.0 && a.is_sign_positive())
            };
            if choose_first {
                bits1
            } else {
                bits2
            }
        }
    }
}

fn fp_lane_is_nan(bits: u64, width: u32) -> bool {
    match width {
        16 => {
            let value = bits as u16;
            value & 0x7C00 == 0x7C00 && value & 0x03FF != 0
        }
        32 => f32::from_bits(bits as u32).is_nan(),
        64 => f64::from_bits(bits).is_nan(),
        _ => unreachable!("validated element width"),
    }
}

fn fp_lane_to_f64(bits: u64, width: u32) -> f64 {
    match width {
        16 => half_bits_to_f64(bits as u16),
        32 => f64::from(f32::from_bits(bits as u32)),
        64 => f64::from_bits(bits),
        _ => unreachable!("validated element width"),
    }
}

fn fp_nan_bits(width: u32) -> u64 {
    match width {
        16 => 0x7E00,
        32 => u64::from(f32::NAN.to_bits()),
        64 => f64::NAN.to_bits(),
        _ => unreachable!("validated element width"),
    }
}

fn round_shift_right(value: u64, shift: u32) -> u64 {
    if shift == 0 {
        return value;
    }
    if shift > 53 {
        return 0;
    }
    let quotient = value >> shift;
    let remainder = value & ((1u64 << shift) - 1);
    let half = 1u64 << (shift - 1);
    if remainder > half || (remainder == half && quotient & 1 != 0) {
        quotient + 1
    } else {
        quotient
    }
}

fn f64_to_half_bits(value: f64) -> u16 {
    let bits = value.to_bits();
    let sign = ((bits >> 48) as u16) & 0x8000;
    let exponent = ((bits >> 52) & 0x7FF) as i32;
    let fraction = bits & 0x000F_FFFF_FFFF_FFFF;
    if exponent == 0x7FF {
        if fraction != 0 {
            return sign | 0x7E00;
        }
        return sign | 0x7C00;
    }
    if exponent == 0 {
        return sign;
    }
    let unbiased = exponent - 1023;
    if unbiased > 15 {
        return sign | 0x7C00;
    }
    let mantissa = fraction | (1u64 << 52);
    if unbiased >= -14 {
        let mut rounded = round_shift_right(mantissa, 42);
        let mut exp_field = unbiased + 15;
        if rounded >= 0x800 {
            rounded >>= 1;
            exp_field += 1;
        }
        if exp_field >= 31 {
            return sign | 0x7C00;
        }
        sign | ((exp_field as u16) << 10) | ((rounded as u16) & 0x03FF)
    } else {
        let shift = (28 - unbiased) as u32;
        let rounded = round_shift_right(mantissa, shift) as u16;
        if rounded >= 0x0400 {
            sign | 0x0400
        } else {
            sign | rounded
        }
    }
}

fn execute_simd_two_register_misc(
    state: &mut CpuState,
    pc: u64,
    word: u32,
) -> Result<Step, CpuError> {
    let scalar = (word >> 28) & 1 != 0;
    let q = (word >> 30) & 1 != 0;
    let u = (word >> 29) & 1 != 0;
    let size = (word >> 22) & 0x3;
    let opcode = (word >> 12) & 0x1F;
    let rn = ((word >> 5) & 0x1F) as usize;
    let rd = (word & 0x1F) as usize;
    if scalar {
        if !q || size != 3 || !(0x08..=0x0B).contains(&opcode) {
            return Err(unsupported(pc, word));
        }
    } else if size == 3 && !q {
        return Err(unsupported(pc, word));
    }
    if opcode == 0x02 || opcode == 0x06 {
        // Pairwise long add: SADDLP/UADDLP (0x02) and SADALP/UADALP (0x06).
        // Source lanes are half the destination width; the optional
        // accumulate adds the widened pairwise sum to the destination lanes.
        if scalar || size == 3 {
            return Err(unsupported(pc, word));
        }
        let src_bits = 8u32 << size;
        let dst_bits = src_bits * 2;
        let src_mask = (1u64 << src_bits) - 1;
        let dst_mask = if dst_bits == 64 {
            u128::from(u64::MAX)
        } else {
            (1u128 << dst_bits) - 1
        };
        let dst_lanes = (if q { 128usize } else { 64 }) / dst_bits as usize;
        let operand = state.v[rn];
        let old = state.v[rd];
        let sign_bit = 1u64 << (src_bits - 1);
        let extend = |value: u64| -> i128 {
            if u {
                i128::from(value)
            } else if value & sign_bit != 0 {
                i128::from((value | !src_mask) as i64)
            } else {
                i128::from(value)
            }
        };
        let mut result = 0u128;
        for i in 0..dst_lanes {
            let shift = i * dst_bits as usize;
            let first = ((operand >> shift) as u64) & src_mask;
            let second = ((operand >> (shift + src_bits as usize)) as u64) & src_mask;
            let mut value = extend(first) + extend(second);
            if opcode == 0x06 {
                let current = i128::from((old >> shift) as u64) & dst_mask as i128;
                value += current;
            }
            let bits = (value as u128) & dst_mask;
            result |= bits << shift;
        }
        state.v[rd] = result;
        return Ok(Step::Continue);
    }
    if opcode == 0x12 || opcode == 0x14 {
        // Narrowing extract: XTN/SQXTUN (0x12) and SQXTN/UQXTN (0x14).
        if scalar || size == 3 {
            return Err(unsupported(pc, word));
        }
        let src_bits = 16u32 << size;
        let dst_bits = 8u32 << size;
        let dst_mask = if dst_bits == 64 {
            u64::MAX
        } else {
            (1u64 << dst_bits) - 1
        };
        let src_mask = if src_bits == 64 {
            u64::MAX
        } else {
            (1u64 << src_bits) - 1
        };
        let src_lanes = (64 / dst_bits) as usize;
        let dst_base = if q { src_lanes } else { 0 };
        let operand = state.v[rn];
        let mut result = if q { state.v[rd] } else { 0 };
        for i in 0..src_lanes {
            let src = ((operand >> (i * src_bits as usize)) as u64) & src_mask;
            let signed = sign_extend(src, src_bits) as i64 as i128;
            let value = match (u, opcode) {
                (false, 0x12) => src & dst_mask,
                (true, 0x12) => {
                    // SQXTUN: signed input saturated to unsigned range.
                    let max = i128::from(dst_mask);
                    signed.clamp(0, max) as u64
                }
                (false, 0x14) => {
                    // SQXTN: signed input saturated to signed range.
                    let max = (1i128 << (dst_bits - 1)) - 1;
                    let min = -(1i128 << (dst_bits - 1));
                    (signed.clamp(min, max) as u64) & dst_mask
                }
                (true, 0x14) => {
                    // UQXTN: unsigned input saturated to unsigned range.
                    src.min(dst_mask)
                }
                _ => unreachable!("narrow opcode matched above"),
            };
            let shift = (dst_base + i) * dst_bits as usize;
            let lane_mask = u128::from(dst_mask) << shift;
            result = (result & !lane_mask) | (u128::from(value) << shift);
        }
        state.v[rd] = result;
        return Ok(Step::Continue);
    }
    if !scalar && opcode <= 0x01 {
        let datasize = if q { 128u32 } else { 64u32 };
        let (container_bits, element_bits) = match (u, opcode, size) {
            (false, 0x00, 1..=2) => (64u32, 8u32 << size), // REV64 (4H/8H, 2S/4S)
            (false, 0x00, 0) if !q => (64u32, 8u32),       // REV64 8B
            (true, 0x00, 0..=1) => (32u32, 8u32 << size),  // REV32 (8B/16B, 4H/8H)
            (false, 0x01, 0) => (16u32, 8u32),             // REV16 (8B/16B)
            _ => return Err(unsupported(pc, word)),
        };
        let element_mask = (1u64 << element_bits) - 1;
        let container_mask = if container_bits == 64 {
            u64::MAX
        } else {
            (1u64 << container_bits) - 1
        };
        let elements_per_container = container_bits / element_bits;
        let containers = datasize / container_bits;
        let operand = state.v[rn];
        let mut result = 0u128;
        for container in 0..containers {
            let shift = container * container_bits;
            let mut container_value = ((operand >> shift) as u64) & container_mask;
            let mut reversed = 0u64;
            for element in 0..elements_per_container {
                reversed |= (container_value & element_mask)
                    << ((elements_per_container - 1 - element) * element_bits);
                container_value >>= element_bits;
            }
            result |= u128::from(reversed) << shift;
        }
        state.v[rd] = result;
        return Ok(Step::Continue);
    }
    if !scalar && (word >> 23) & 1 == 0 && opcode == 0x05 {
        // Vector per-byte bit operations: CNT, NOT (MVN), RBIT.
        let rbit = (word >> 22) & 1 != 0;
        if !u && rbit {
            return Err(unsupported(pc, word));
        }
        let bytes = if q { 16 } else { 8 };
        let operand = state.v[rn];
        let mut result = 0u128;
        for index in 0..bytes {
            let byte = (operand >> (index * 8)) as u8;
            let value = match (u, rbit) {
                (false, false) => byte.count_ones() as u8,
                (true, false) => !byte,
                (true, true) => byte.reverse_bits(),
                (false, true) => unreachable!("rejected above"),
            };
            result |= u128::from(value) << (index * 8);
        }
        state.v[rd] = result;
        return Ok(Step::Continue);
    }
    let bits = 8u32 << size;
    let mask = if bits == 64 {
        u64::MAX
    } else {
        (1u64 << bits) - 1
    };
    let lanes = if scalar {
        1
    } else {
        (if q { 128 } else { 64 }) / bits as usize
    };
    let operand = state.v[rn];
    let lane = |index: usize| -> u64 {
        ((operand >> (index * bits as usize)) as u64) & mask
    };
    let signed = |value: u64| -> i64 {
        if bits == 64 {
            value as i64
        } else {
            let sign = 1u64 << (bits - 1);
            if value & sign != 0 {
                (value | !mask) as i64
            } else {
                value as i64
            }
        }
    };
    let mut result = 0u128;
    for i in 0..lanes {
        let value = match (u, opcode) {
            (false, 0x08) => {
                if signed(lane(i)) > 0 { mask } else { 0 }
            }
            (false, 0x09) => {
                if lane(i) == 0 { mask } else { 0 }
            }
            (false, 0x0A) => {
                if signed(lane(i)) < 0 { mask } else { 0 }
            }
            (true, 0x08) => {
                if signed(lane(i)) >= 0 { mask } else { 0 }
            }
            (true, 0x09) => {
                if signed(lane(i)) <= 0 { mask } else { 0 }
            }
            (false, 0x0B) => {
                // ABS (vector)
                (signed(lane(i)).wrapping_abs() as u64) & mask
            }
            (true, 0x0B) => {
                // NEG (vector)
                0u64.wrapping_sub(lane(i)) & mask
            }
            _ => return Err(unsupported(pc, word)),
        };
        result |= u128::from(value) << (i * bits as usize);
    }
    state.v[rd] = result;
    Ok(Step::Continue)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SimdAcrossLanesOp {
    Add,
    AddLong,
    Max,
    Min,
}

fn execute_simd_across_lanes(
    state: &mut CpuState,
    pc: u64,
    word: u32,
) -> Result<Step, CpuError> {
    let q = (word >> 30) & 1 != 0;
    let u = (word >> 29) & 1 != 0;
    let size = (word >> 22) & 3;
    let opcode = (word >> 12) & 0x1F;
    let rn = ((word >> 5) & 0x1F) as usize;
    let rd = (word & 0x1F) as usize;
    if size == 3 || (size == 2 && !q) {
        return Err(unsupported(pc, word));
    }
    let op = match opcode {
        0x1B if !u => SimdAcrossLanesOp::Add,
        0x03 => SimdAcrossLanesOp::AddLong,
        0x0A => SimdAcrossLanesOp::Max,
        0x1A => SimdAcrossLanesOp::Min,
        _ => return Err(unsupported(pc, word)),
    };
    let element_bits = 8u32 << size;
    let lane_mask = if element_bits == 64 {
        u64::MAX
    } else {
        (1u64 << element_bits) - 1
    };
    let lanes = (if q { 128 } else { 64 }) / element_bits as usize;
    let operand = state.v[rn];
    let signed = |raw: u64| -> i128 {
        let shift = 64 - element_bits;
        ((raw << shift) as i64 >> shift) as i128
    };
    let result = match op {
        SimdAcrossLanesOp::Add => {
            let mut sum = 0u64;
            for lane in 0..lanes {
                let raw = ((operand >> (lane * element_bits as usize)) as u64) & lane_mask;
                sum = sum.wrapping_add(raw) & lane_mask;
            }
            sum
        }
        SimdAcrossLanesOp::AddLong => {
            let wide_bits = element_bits * 2;
            let wide_mask = if wide_bits == 64 {
                u64::MAX
            } else {
                (1u64 << wide_bits) - 1
            };
            if u {
                let mut sum = 0u64;
                for lane in 0..lanes {
                    let raw =
                        ((operand >> (lane * element_bits as usize)) as u64) & lane_mask;
                    sum = sum.wrapping_add(raw) & wide_mask;
                }
                sum
            } else {
                let mut sum = 0i128;
                for lane in 0..lanes {
                    let raw =
                        ((operand >> (lane * element_bits as usize)) as u64) & lane_mask;
                    sum += signed(raw);
                }
                (sum as u64) & wide_mask
            }
        }
        SimdAcrossLanesOp::Max | SimdAcrossLanesOp::Min => {
            let max = matches!(op, SimdAcrossLanesOp::Max);
            let mut best = (operand as u64) & lane_mask;
            for lane in 1..lanes {
                let raw = ((operand >> (lane * element_bits as usize)) as u64) & lane_mask;
                let replace = if u {
                    if max { raw > best } else { raw < best }
                } else if max {
                    signed(raw) > signed(best)
                } else {
                    signed(raw) < signed(best)
                };
                if replace {
                    best = raw;
                }
            }
            best
        }
    };
    state.v[rd] = u128::from(result);
    Ok(Step::Continue)
}

fn execute_simd_ls_single(
    state: &mut CpuState,
    memory: &mut AddressSpace,
    pc: u64,
    word: u32,
) -> Result<Step, CpuError> {
    let q = (word >> 30) & 1 != 0;
    let post_index = (word >> 23) & 1 != 0;
    let load = (word >> 22) & 1 != 0;
    let r = (word >> 21) & 1 != 0;
    let opcode = (word >> 13) & 7;
    let s = (word >> 12) & 1 != 0;
    let size = (word >> 10) & 3;
    let rn = ((word >> 5) & 0x1F) as u8;
    let rt = (word & 0x1F) as u8;
    let selem = ((((opcode & 1) << 1) | u32::from(r)) + 1) as u8;
    let scale_field = (opcode >> 1) & 3;
    let mut replicate = false;
    let esize: u32;
    let mut index = 0usize;
    match scale_field {
        0 => {
            index = ((q as usize) << 3) | ((s as usize) << 2) | size as usize;
            esize = 8;
        }
        1 => {
            if size & 1 != 0 {
                return Err(unsupported(pc, word));
            }
            index = ((q as usize) << 2)
                | ((s as usize) << 1)
                | ((size >> 1) as usize);
            esize = 16;
        }
        2 => {
            if size & 2 != 0 {
                return Err(unsupported(pc, word));
            }
            if size & 1 == 0 {
                index = ((q as usize) << 1) | (s as usize);
                esize = 32;
            } else {
                if s {
                    return Err(unsupported(pc, word));
                }
                index = q as usize;
                esize = 64;
            }
        }
        3 => {
            if !load || s {
                return Err(unsupported(pc, word));
            }
            replicate = true;
            esize = 8 << size;
        }
        _ => unreachable!("2-bit scale field"),
    }

    let rm = ((word >> 16) & 0x1F) as u8;
    if !post_index && rm != 0 {
        return Err(unsupported(pc, word));
    }

    let base = state.reg_or_sp(rn);
    let ebytes = esize / 8;
    let mut offs = 0u64;
    let mut t = rt;
    for _ in 0..selem {
        let addr = base.wrapping_add(offs);
        if replicate {
            let element = read_memory(memory, addr, ebytes, pc)?;
            let datasize = if q { 128 } else { 64 };
            let mut replicated = 0u128;
            let copies = datasize / esize;
            for lane in 0..copies {
                replicated |= u128::from(element) << (lane * esize);
            }
            state.v[t as usize] = replicated;
        } else if load {
            let element = read_memory(memory, addr, ebytes, pc)?;
            let shift = index * esize as usize;
            let lane_mask = (if esize == 64 {
                u128::from(u64::MAX)
            } else {
                (1u128 << esize) - 1
            }) << shift;
            state.v[t as usize] = (state.v[t as usize] & !lane_mask)
                | (u128::from(element) << shift);
        } else {
            let shift = index * esize as usize;
            let mask = if esize == 64 {
                u64::MAX
            } else {
                (1u64 << esize) - 1
            };
            let value = ((state.v[t as usize] >> shift) as u64) & mask;
            write_memory(memory, addr, ebytes, value, pc)?;
        }
        offs = offs.wrapping_add(u64::from(ebytes));
        t = (t + 1) & 31;
    }

    if post_index {
        let delta = if rm == 31 {
            offs
        } else {
            state.reg(rm)
        };
        state.set_reg_or_sp(rn, base.wrapping_add(delta));
    }
    Ok(Step::Continue)
}

fn execute_simd_vector_indexed_element(
    state: &mut CpuState,
    pc: u64,
    word: u32,
) -> Result<Step, CpuError> {
    let q = (word >> 30) & 1 != 0;
    let u = (word >> 29) & 1 != 0;
    let size = (word >> 22) & 0x3;
    let l = (word >> 21) & 1 != 0;
    let m = (word >> 20) & 1 != 0;
    let rm = ((word >> 16) & 0xF) as usize;
    let opcode = (word >> 12) & 0xF;
    let h = (word >> 11) & 1 != 0;
    let rn = ((word >> 5) & 0x1F) as usize;
    let rd = (word & 0x1F) as usize;
    if u || opcode != 0x8 {
        // Only MUL (vector, by element) is implemented so far.
        return Err(unsupported(pc, word));
    }
    let (element_bits, index, vm) = match size {
        1 => {
            // 16-bit elements: 3-bit index; Vm only uses the Rm field.
            let index = (u32::from(h) << 2) | (u32::from(l) << 1) | u32::from(m);
            (16u32, index, rm)
        }
        2 => {
            // 32-bit elements: 2-bit index; M is the high bit of Vm.
            let index = (u32::from(h) << 1) | u32::from(l);
            (32u32, index, rm | (usize::from(m) << 4))
        }
        _ => return Err(unsupported(pc, word)),
    };
    let mask = if element_bits == 32 {
        u64::from(u32::MAX)
    } else {
        0xFFFF
    };
    let lanes = (if q { 128usize } else { 64 }) / element_bits as usize;
    let element = ((state.v[vm] >> (index * element_bits)) as u64) & mask;
    let source = state.v[rn];
    let mut result = 0u128;
    for lane in 0..lanes {
        let shift = lane * element_bits as usize;
        let value = ((source >> shift) as u64) & mask;
        let product = value.wrapping_mul(element) & mask;
        result |= u128::from(product) << shift;
    }
    state.v[rd] = result;
    Ok(Step::Continue)
}

fn execute_simd_shift_immediate(
    state: &mut CpuState,
    pc: u64,
    word: u32,
) -> Result<Step, CpuError> {
    let scalar = (word >> 28) & 1 != 0;
    let q = (word >> 30) & 1 != 0;
    let unsigned = (word >> 29) & 1 != 0;
    let op = (word >> 12) & 7;
    let imm6 = (word >> 16) & 0x7F;
    let immh = imm6 >> 3;
    if immh == 0 {
        return Err(unsupported(pc, word));
    }
    if scalar && immh & 8 == 0 {
        return Err(unsupported(pc, word));
    }
    if (op == 4 && !unsigned) || (op == 6 && !unsigned) {
        return Err(unsupported(pc, word));
    }
    let esize = if scalar {
        64u32
    } else {
        let highest = 31 - immh.leading_zeros();
        8u32 << highest
    };
    if !scalar && esize == 64 && !q {
        return Err(unsupported(pc, word));
    }
    let datasize = if scalar || !q { 64u32 } else { 128u32 };
    let shift = if op <= 4 {
        2 * esize - imm6
    } else {
        imm6 - esize
    };
    if op <= 4 && (shift == 0 || shift > esize) {
        return Err(unsupported(pc, word));
    }
    if op >= 5 && shift >= esize {
        return Err(unsupported(pc, word));
    }

    let rn = ((word >> 5) & 0x1F) as usize;
    let rd = (word & 0x1F) as usize;
    let operand = state.v[rn];
    let old_dest = state.v[rd];
    let lane_mask = if esize == 64 {
        u128::from(u64::MAX)
    } else {
        (1u128 << esize) - 1
    };
    let sign_bit = 1u128 << (esize - 1);
    let signed_lane = |lane: u128| -> i128 {
        if lane & sign_bit != 0 {
            lane as i128 - (1i128 << esize)
        } else {
            lane as i128
        }
    };
    let shifted_right = |lane: u128, round: bool| -> u128 {
        if unsigned {
            let mut value = lane;
            if round {
                value += 1u128 << (shift - 1);
            }
            (value >> shift) & lane_mask
        } else {
            let mut value = signed_lane(lane);
            if round {
                value += 1i128 << (shift - 1);
            }
            ((value >> shift) as u128) & lane_mask
        }
    };

    let elements = datasize / esize;
    let mut result = 0u128;
    for i in 0..elements as usize {
        let offset = i * esize as usize;
        let operand_lane = (operand >> offset) & lane_mask;
        let dest_lane = (old_dest >> offset) & lane_mask;
        let value = match op {
            0 => shifted_right(operand_lane, false),
            1 => dest_lane.wrapping_add(shifted_right(operand_lane, false)) & lane_mask,
            2 => shifted_right(operand_lane, true),
            3 => dest_lane.wrapping_add(shifted_right(operand_lane, true)) & lane_mask,
            4 => {
                // SRI (U=1): shift right and insert the unaffected destination bits.
                let mask = if shift >= esize {
                    0
                } else {
                    lane_mask >> shift
                };
                let shifted = if shift >= esize {
                    0
                } else {
                    operand_lane >> shift
                };
                ((dest_lane & !mask) | shifted) & lane_mask
            }
            5 => {
                if unsigned {
                    // SLI
                    let mask = (lane_mask << shift) & lane_mask;
                    let shifted = (operand_lane << shift) & lane_mask;
                    ((dest_lane & !mask) | shifted) & lane_mask
                } else {
                    // SHL
                    (operand_lane << shift) & lane_mask
                }
            }
            6 => {
                // SQSHLU (U=1): signed input, unsigned saturating result.
                let value = signed_lane(operand_lane) << shift;
                let max = (1i128 << esize) - 1;
                let saturated = value.clamp(0, max);
                (saturated as u128) & lane_mask
            }
            7 => {
                if unsigned {
                    // UQSHL
                    let max = (1u128 << esize) - 1;
                    let shifted = operand_lane << shift;
                    shifted.min(max) & lane_mask
                } else {
                    // SQSHL
                    let value = signed_lane(operand_lane) << shift;
                    let max = (1i128 << (esize - 1)) - 1;
                    let min = -(1i128 << (esize - 1));
                    let saturated = value.clamp(min, max);
                    (saturated as u128) & lane_mask
                }
            }
            _ => unreachable!("3-bit shift opcode"),
        };
        result |= (value & lane_mask) << offset;
    }
    state.v[rd] = result;
    Ok(Step::Continue)
}

fn execute_simd_shift_left_long(
    state: &mut CpuState,
    pc: u64,
    word: u32,
) -> Result<Step, CpuError> {
    let q = (word >> 30) & 1 != 0;
    let is_long_shift = word & 0xBF3F_FC00 == 0x2E21_3800;
    let (esize, shift, unsigned) = if is_long_shift {
        let size = (word >> 22) & 3;
        if size == 3 {
            return Err(unsupported(pc, word));
        }
        let esize = 8u32 << size;
        (esize, esize, false)
    } else {
        let unsigned = (word >> 29) & 1 != 0;
        let imm6 = (word >> 16) & 0x7F;
        let immh = imm6 >> 3;
        if immh == 0 || immh & 8 != 0 {
            return Err(unsupported(pc, word));
        }
        let highest = 31 - immh.leading_zeros();
        let esize = 8u32 << highest;
        let shift = imm6 - esize;
        (esize, shift, unsigned)
    };
    let rn = ((word >> 5) & 0x1F) as usize;
    let rd = (word & 0x1F) as usize;
    let elements = 64 / esize;
    let source = state.v[rn] >> if q { 64 } else { 0 };
    let lane_mask = (1u128 << esize) - 1;
    let out_esize = 2 * esize;
    let out_mask = (1u128 << out_esize) - 1;
    let sign_bit = 1u128 << (esize - 1);
    let mut result = 0u128;
    for i in 0..elements as usize {
        let raw = (source >> (i * esize as usize)) & lane_mask;
        let value = if unsigned {
            (raw << shift) & out_mask
        } else {
            let signed = if raw & sign_bit != 0 {
                raw as i128 - (1i128 << esize)
            } else {
                raw as i128
            };
            ((signed << shift) as u128) & out_mask
        };
        result |= value << (i * out_esize as usize);
    }
    state.v[rd] = result;
    Ok(Step::Continue)
}

fn execute_simd_dup_element(
    state: &mut CpuState,
    pc: u64,
    word: u32,
) -> Result<Step, CpuError> {
    let scalar = (word >> 28) & 1 != 0;
    let q = (word >> 30) & 1 != 0;
    let imm5 = (word >> 16) & 0x1F;
    let esz = if imm5 == 0 {
        None
    } else {
        Some(imm5.trailing_zeros())
    };
    let esz = match esz {
        Some(esz) if esz <= 3 => esz,
        _ => return Err(unsupported(pc, word)),
    };
    if !scalar && esz == 3 && !q {
        return Err(unsupported(pc, word));
    }
    let bits = 8u32 << esz;
    let lane_mask = if bits == 64 {
        u128::from(u64::MAX)
    } else {
        (1u128 << bits) - 1
    };
    let rn = ((word >> 5) & 0x1F) as usize;
    let rd = (word & 0x1F) as usize;
    let idx = imm5 >> (esz + 1);
    let element = (state.v[rn] >> ((idx * bits) as usize)) & lane_mask;
    let result = if scalar {
        element
    } else {
        let mut low = 0u64;
        let mut offset = 0;
        while offset < 64 {
            low |= (element as u64) << offset;
            offset += bits;
        }
        let high = if q { low } else { 0 };
        u128::from(low) | (u128::from(high) << 64)
    };
    state.v[rd] = result;
    Ok(Step::Continue)
}

fn execute_simd_ins_element(
    state: &mut CpuState,
    pc: u64,
    word: u32,
) -> Result<Step, CpuError> {
    let imm5 = (word >> 16) & 0x1F;
    let imm4 = (word >> 11) & 0xF;
    if imm5 & 0xF == 0 {
        return Err(unsupported(pc, word));
    }
    let size = (imm5 & 0xF).trailing_zeros();
    let esize = 8u32 << size;
    let rn = ((word >> 5) & 0x1F) as usize;
    let rd = (word & 0x1F) as usize;
    let dst_index = (imm5 >> (size + 1)) as usize;
    let src_index =
        ((imm4 >> size) as usize) & ((1usize << (4 - size)) - 1);
    let lane_mask = if esize == 64 {
        u128::from(u64::MAX)
    } else {
        (1u128 << esize) - 1
    };
    let src = (state.v[rn] >> (src_index * esize as usize)) & lane_mask;
    let shift = dst_index * esize as usize;
    let dst_mask = lane_mask << shift;
    state.v[rd] = (state.v[rd] & !dst_mask) | (src << shift);
    Ok(Step::Continue)
}

fn execute_simd_int_to_fp(
    state: &mut CpuState,
    pc: u64,
    word: u32,
) -> Result<Step, CpuError> {
    let q = (word >> 30) & 1 != 0;
    let unsigned = (word >> 29) & 1 != 0;
    let scalar = (word >> 28) & 1 != 0;
    if scalar && !q {
        return Err(unsupported(pc, word));
    }
    let bit20 = (word >> 20) & 1;
    let bit19 = (word >> 19) & 1;
    if bit20 != bit19 {
        return Err(unsupported(pc, word));
    }
    let esize = if bit20 == 1 {
        if (word >> 22) & 1 == 0 {
            return Err(unsupported(pc, word));
        }
        16u32
    } else if (word >> 22) & 1 != 0 {
        64u32
    } else {
        32u32
    };
    if !scalar && esize == 64 && !q {
        return Err(unsupported(pc, word));
    }
    let rn = ((word >> 5) & 0x1F) as usize;
    let rd = (word & 0x1F) as usize;
    let source = state.v[rn];
    let lanes = if scalar {
        1
    } else {
        (if q { 128 } else { 64 }) / esize as usize
    };
    let mut result = 0u128;
    for lane in 0..lanes {
        let bits = (source >> (lane * esize as usize)) as u64;
        let converted = integer_to_float_bits(bits, esize, unsigned);
        result |= u128::from(converted) << (lane * esize as usize);
    }
    state.v[rd] = result;
    Ok(Step::Continue)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum FpToIntRounding {
    NearestEven,
    PlusInf,
    MinusInf,
    Zero,
    NearestAway,
}

fn execute_simd_fp_to_int_scalar(
    state: &mut CpuState,
    pc: u64,
    word: u32,
) -> Result<Step, CpuError> {
    let unsigned = (word >> 29) & 1 != 0;
    let high_op = (word >> 23) & 1 != 0;
    let size22 = (word >> 22) & 1 != 0;
    let precision = (word >> 19) & 0x3;
    let width = match (precision, size22) {
        (3, true) => 16,
        (0, false) => 32,
        (0, true) => 64,
        _ => return Err(unsupported(pc, word)),
    };
    let op4 = (word >> 12) & 0xF;
    let rounding = match (op4, high_op) {
        (0xA, false) => FpToIntRounding::NearestEven,
        (0xA, true) => FpToIntRounding::PlusInf,
        (0xB, false) => FpToIntRounding::MinusInf,
        (0xB, true) => FpToIntRounding::Zero,
        (0xC, false) => FpToIntRounding::NearestAway,
        _ => return Err(unsupported(pc, word)),
    };
    let rn = ((word >> 5) & 0x1F) as usize;
    let rd = (word & 0x1F) as usize;
    let source = (state.v[rn] as u64) & fp_width_mask(width);
    let value = fp_lane_to_f64(source, width);
    let rounded = match rounding {
        FpToIntRounding::NearestEven => value.round_ties_even(),
        FpToIntRounding::PlusInf => value.ceil(),
        FpToIntRounding::MinusInf => value.floor(),
        FpToIntRounding::Zero => value.trunc(),
        FpToIntRounding::NearestAway => value.round(),
    };
    let result = fp_to_int_bits(rounded, width, unsigned);
    state.v[rd] = u128::from(result);
    Ok(Step::Continue)
}

fn fp_width_mask(width: u32) -> u64 {
    match width {
        16 => 0xFFFF,
        32 => 0xFFFF_FFFF,
        64 => u64::MAX,
        _ => unreachable!("validated floating-point width"),
    }
}

fn fp_to_int_bits(rounded: f64, width: u32, unsigned: bool) -> u64 {
    let mask = fp_width_mask(width);
    if rounded.is_nan() {
        return 0;
    }
    if unsigned {
        if rounded <= 0.0 {
            return 0;
        }
        (rounded as u64).min(mask)
    } else {
        let value = rounded as i64;
        let clamped = if width == 64 {
            value
        } else {
            let min = -(1i64 << (width - 1));
            let max = (1i64 << (width - 1)) - 1;
            value.clamp(min, max)
        };
        (clamped as u64) & mask
    }
}

fn integer_to_float_bits(value: u64, esize: u32, unsigned: bool) -> u64 {
    match esize {
        64 => {
            if unsigned {
                (value as f64).to_bits()
            } else {
                ((value as i64) as f64).to_bits()
            }
        }
        32 => {
            let bits = if unsigned {
                (value as u32 as f32).to_bits()
            } else {
                ((value as u32 as i32) as f32).to_bits()
            };
            u64::from(bits)
        }
        16 => integer_to_half_bits(value, unsigned),
        _ => unreachable!("validated element size"),
    }
}

fn integer_to_half_bits(value: u64, unsigned: bool) -> u64 {
    let raw = value & 0xFFFF;
    let (sign, magnitude) = if !unsigned && raw & 0x8000 != 0 {
        (0x8000u64, (0x1_0000u64 - raw) & 0xFFFF)
    } else {
        (0u64, if unsigned { raw } else { raw & 0x7FFF })
    };
    if magnitude == 0 {
        return sign;
    }
    let exponent = 63 - magnitude.leading_zeros();
    if exponent > 15 {
        return sign | 0x7C00;
    }
    let shift = exponent.saturating_sub(10);
    let mut significand = if shift > 0 {
        magnitude >> shift
    } else {
        magnitude << (10 - exponent)
    };
    let mut biased_exponent = exponent;
    if shift > 0 {
        let remainder = magnitude & ((1u64 << shift) - 1);
        let halfway = 1u64 << (shift - 1);
        if remainder > halfway || (remainder == halfway && significand & 1 != 0) {
            significand += 1;
            if significand == 0x800 {
                significand >>= 1;
                biased_exponent += 1;
            }
        }
    }
    if biased_exponent > 15 {
        return sign | 0x7C00;
    }
    sign | ((u64::from(biased_exponent as u16) + 15) << 10) | (significand & 0x3FF)
}

fn half_bits_to_f64(bits: u16) -> f64 {
    let sign = if bits & 0x8000 != 0 { -1.0 } else { 1.0 };
    let exponent = (bits >> 10) & 0x1F;
    let fraction = bits & 0x3FF;
    match exponent {
        0 => {
            if fraction == 0 {
                sign * 0.0
            } else {
                sign * f64::from(fraction) * 2f64.powi(-24)
            }
        }
        0x1F => {
            if fraction == 0 {
                sign * f64::INFINITY
            } else {
                f64::NAN
            }
        }
        _ => {
            sign * (1.0 + f64::from(fraction) / 1024.0)
                * 2f64.powi(i32::from(exponent) - 15)
        }
    }
}

fn fp_scalar_value(state: &CpuState, reg: usize, width: u32) -> f64 {
    match width {
        16 => half_bits_to_f64(state.v[reg] as u16),
        32 => f32::from_bits(state.v[reg] as u32) as f64,
        64 => f64::from_bits(state.v[reg] as u64),
        _ => unreachable!("validated floating-point width"),
    }
}

fn fp_compare_flags(lhs: f64, rhs: f64) -> u32 {
    if lhs.is_nan() || rhs.is_nan() {
        NZCV_C | NZCV_V
    } else if lhs == rhs {
        NZCV_Z | NZCV_C
    } else if lhs < rhs {
        NZCV_N
    } else {
        NZCV_C
    }
}

fn execute_fp_immediate(
    state: &mut CpuState,
    pc: u64,
    word: u32,
) -> Result<Step, CpuError> {
    let ftype = (word >> 22) & 0x3;
    let width = match ftype {
        0 => 32,
        1 => 64,
        3 => 16,
        _ => return Err(unsupported(pc, word)),
    };
    let imm8 = ((word >> 13) & 0xFF) as u8;
    let rd = (word & 0x1F) as usize;
    state.v[rd] = u128::from(fp_expand_imm(imm8, width));
    Ok(Step::Continue)
}

fn fp_expand_imm(imm8: u8, width: u32) -> u64 {
    let exponent_bits = match width {
        16 => 5,
        32 => 8,
        64 => 11,
        _ => unreachable!("validated floating-point width"),
    };
    let fraction_bits = width - exponent_bits - 1;
    let sign = u64::from(imm8 >> 7) << (width - 1);
    let bit6 = u64::from((imm8 >> 6) & 1);
    let mut exponent = ((bit6 ^ 1) << (exponent_bits - 1))
        | ((if bit6 == 1 {
            (1u64 << (exponent_bits - 3)) - 1
        } else {
            0
        }) << 2);
    exponent |= u64::from((imm8 >> 4) & 0x3);
    let fraction = u64::from(imm8 & 0xF) << (fraction_bits - 4);
    sign | (exponent << fraction_bits) | fraction
}

#[derive(Clone, Copy, Debug)]
enum ScalarFpArithOp {
    Add,
    Sub,
    Mul,
    Div,
    NMul,
}

fn execute_fp_two_source(
    state: &mut CpuState,
    pc: u64,
    word: u32,
) -> Result<Step, CpuError> {
    let ftype = (word >> 22) & 0x3;
    let width = match ftype {
        0 => 32,
        1 => 64,
        3 => 16,
        _ => return Err(unsupported(pc, word)),
    };
    let opcode = (word >> 10) & 0x3F;
    let rm = ((word >> 16) & 0x1F) as usize;
    let rn = ((word >> 5) & 0x1F) as usize;
    let rd = (word & 0x1F) as usize;
    let mask = match width {
        16 => 0xFFFF,
        32 => 0xFFFF_FFFF,
        64 => u64::MAX,
        _ => unreachable!("validated floating-point width"),
    };
    let lhs = (state.v[rn] as u64) & mask;
    let rhs = (state.v[rm] as u64) & mask;
    let result = match opcode {
        0x02 => fp_two_source_arith(ScalarFpArithOp::Mul, lhs, rhs, width),
        0x22 => fp_two_source_arith(ScalarFpArithOp::NMul, lhs, rhs, width),
        0x06 => fp_two_source_arith(ScalarFpArithOp::Div, lhs, rhs, width),
        0x0A => fp_two_source_arith(ScalarFpArithOp::Add, lhs, rhs, width),
        0x0E => fp_two_source_arith(ScalarFpArithOp::Sub, lhs, rhs, width),
        0x12 => scalar_pairwise_fp(lhs, rhs, width, ScalarPairwiseFpOp::Max),
        0x16 => scalar_pairwise_fp(lhs, rhs, width, ScalarPairwiseFpOp::Min),
        0x1A => scalar_pairwise_fp(lhs, rhs, width, ScalarPairwiseFpOp::MaxNum),
        0x1E => scalar_pairwise_fp(lhs, rhs, width, ScalarPairwiseFpOp::MinNum),
        _ => return Err(unsupported(pc, word)),
    };
    state.v[rd] = u128::from(result);
    Ok(Step::Continue)
}

fn execute_fp_one_source(
    state: &mut CpuState,
    pc: u64,
    word: u32,
) -> Result<Step, CpuError> {
    let ftype = (word >> 22) & 0x3;
    let width = match ftype {
        0 => 32u32,
        1 => 64,
        3 => 16,
        _ => return Err(unsupported(pc, word)),
    };
    let opcode = (word >> 15) & 0x3F;
    let rn = ((word >> 5) & 0x1F) as usize;
    let rd = (word & 0x1F) as usize;
    let mask = fp_width_mask(width);
    let src = (state.v[rn] as u64) & mask;
    let result = match opcode {
        0x00 => src,
        0x01 => src & !(1u64 << (width - 1)),
        0x02 => src ^ (1u64 << (width - 1)),
        0x03 => {
            let value = fp_lane_to_f64(src, width);
            match width {
                16 => u64::from(f64_to_half_bits(value.sqrt())),
                32 => {
                    let value = f32::from_bits(src as u32).sqrt();
                    u64::from(value.to_bits())
                }
                64 => value.sqrt().to_bits(),
                _ => unreachable!("validated floating-point width"),
            }
        }
        0x04 | 0x05 | 0x07 => {
            let dst_width = match (ftype, opcode) {
                (0, 0x05) | (3, 0x05) => 64u32,
                (1, 0x04) | (3, 0x04) => 32,
                (0, 0x07) | (1, 0x07) => 16,
                _ => return Err(unsupported(pc, word)),
            };
            let value = fp_lane_to_f64(src, width);
            match dst_width {
                16 => u64::from(f64_to_half_bits(value)),
                32 => u64::from((value as f32).to_bits()),
                64 => value.to_bits(),
                _ => unreachable!("validated conversion width"),
            }
        }
        0x08..=0x0F => {
            if opcode == 0x0D {
                return Err(unsupported(pc, word));
            }
            let value = fp_lane_to_f64(src, width);
            let rounded = match opcode {
                0x08 | 0x0E | 0x0F => value.round_ties_even(),
                0x09 => value.ceil(),
                0x0A => value.floor(),
                0x0B => value.trunc(),
                0x0C => value.round(),
                _ => unreachable!("matched FRINT opcode"),
            };
            match width {
                16 => u64::from(f64_to_half_bits(rounded)),
                32 => u64::from((rounded as f32).to_bits()),
                64 => rounded.to_bits(),
                _ => unreachable!("validated floating-point width"),
            }
        }
        _ => return Err(unsupported(pc, word)),
    };
    state.v[rd] = u128::from(result);
    Ok(Step::Continue)
}

fn fp_two_source_arith(op: ScalarFpArithOp, lhs: u64, rhs: u64, width: u32) -> u64 {
    match width {
        16 => {
            let lhs = half_bits_to_f64(lhs as u16);
            let rhs = half_bits_to_f64(rhs as u16);
            let result = match op {
                ScalarFpArithOp::Add => lhs + rhs,
                ScalarFpArithOp::Sub => lhs - rhs,
                ScalarFpArithOp::Mul => lhs * rhs,
                ScalarFpArithOp::Div => lhs / rhs,
                ScalarFpArithOp::NMul => -(lhs * rhs),
            };
            u64::from(f64_to_half_bits(result))
        }
        32 => {
            let lhs = f32::from_bits(lhs as u32);
            let rhs = f32::from_bits(rhs as u32);
            let result = match op {
                ScalarFpArithOp::Add => lhs + rhs,
                ScalarFpArithOp::Sub => lhs - rhs,
                ScalarFpArithOp::Mul => lhs * rhs,
                ScalarFpArithOp::Div => lhs / rhs,
                ScalarFpArithOp::NMul => -(lhs * rhs),
            };
            u64::from(result.to_bits())
        }
        64 => {
            let lhs = f64::from_bits(lhs);
            let rhs = f64::from_bits(rhs);
            let result = match op {
                ScalarFpArithOp::Add => lhs + rhs,
                ScalarFpArithOp::Sub => lhs - rhs,
                ScalarFpArithOp::Mul => lhs * rhs,
                ScalarFpArithOp::Div => lhs / rhs,
                ScalarFpArithOp::NMul => -(lhs * rhs),
            };
            result.to_bits()
        }
        _ => unreachable!("validated floating-point width"),
    }
}

fn execute_fp_int_to_float(
    state: &mut CpuState,
    pc: u64,
    word: u32,
) -> Result<Step, CpuError> {
    let sf = (word >> 31) & 1 != 0;
    let ftype = (word >> 22) & 0x3;
    let width = match ftype {
        0 => 32,
        1 => 64,
        3 => 16,
        _ => return Err(unsupported(pc, word)),
    };
    let (unsigned, fixed) = match (word >> 16) & 0x3F {
        0x22 => (false, false),
        0x23 => (true, false),
        0x02 => (false, true),
        0x03 => (true, true),
        _ => return Err(unsupported(pc, word)),
    };
    let scale = (word >> 10) & 0x3F;
    let fracbits = if fixed {
        if !sf && scale & 0x20 == 0 {
            return Err(unsupported(pc, word));
        }
        64 - scale
    } else {
        if scale != 0 {
            return Err(unsupported(pc, word));
        }
        0
    };
    let rn = ((word >> 5) & 0x1F) as usize;
    let rd = (word & 0x1F) as usize;
    let intsize = if sf { 64 } else { 32 };
    let result = int_to_fp_bits(state.x[rn], intsize, width, unsigned, fracbits);
    state.v[rd] = u128::from(result);
    Ok(Step::Continue)
}

fn int_to_fp_bits(
    raw: u64,
    intsize: u32,
    width: u32,
    unsigned: bool,
    fracbits: u32,
) -> u64 {
    let as_f64 = || match (intsize, unsigned) {
        (32, true) => f64::from(raw as u32),
        (32, false) => f64::from(raw as u32 as i32),
        (64, true) => raw as f64,
        (64, false) => (raw as i64) as f64,
        _ => unreachable!("validated integer width"),
    };
    if fracbits != 0 {
        let scaled = as_f64() * f64::from_bits((1023 - u64::from(fracbits)) << 52);
        return match width {
            16 => u64::from(f64_to_half_bits(scaled)),
            32 => u64::from((scaled as f32).to_bits()),
            64 => scaled.to_bits(),
            _ => unreachable!("validated floating-point width"),
        };
    }
    match width {
        16 => u64::from(f64_to_half_bits(as_f64())),
        32 => u64::from(match (intsize, unsigned) {
            (32, true) => (raw as u32 as f32).to_bits(),
            (32, false) => (raw as u32 as i32 as f32).to_bits(),
            (64, true) => (raw as f32).to_bits(),
            (64, false) => (raw as i64 as f32).to_bits(),
            _ => unreachable!("validated integer width"),
        }),
        64 => as_f64().to_bits(),
        _ => unreachable!("validated floating-point width"),
    }
}

fn execute_fp_to_int_general(
    state: &mut CpuState,
    pc: u64,
    word: u32,
) -> Result<Step, CpuError> {
    let sf = (word >> 31) & 1 != 0;
    let ftype = (word >> 22) & 3;
    let fp_width = match ftype {
        0 => 32,
        1 => 64,
        3 => 16,
        _ => return Err(unsupported(pc, word)),
    };
    let opcode = (word >> 16) & 0x3F;
    let (rounding, unsigned) = match opcode {
        0x20 => (FpToIntRounding::NearestEven, false),
        0x21 => (FpToIntRounding::NearestEven, true),
        0x24 => (FpToIntRounding::NearestAway, false),
        0x25 => (FpToIntRounding::NearestAway, true),
        0x28 => (FpToIntRounding::PlusInf, false),
        0x29 => (FpToIntRounding::PlusInf, true),
        0x30 => (FpToIntRounding::MinusInf, false),
        0x31 => (FpToIntRounding::MinusInf, true),
        0x38 => (FpToIntRounding::Zero, false),
        0x39 => (FpToIntRounding::Zero, true),
        _ => return Err(unsupported(pc, word)),
    };
    let rn = ((word >> 5) & 0x1F) as usize;
    let rd = (word & 0x1F) as u8;
    let source = (state.v[rn] as u64) & fp_width_mask(fp_width);
    let value = fp_lane_to_f64(source, fp_width);
    let rounded = match rounding {
        FpToIntRounding::NearestEven => value.round_ties_even(),
        FpToIntRounding::PlusInf => value.ceil(),
        FpToIntRounding::MinusInf => value.floor(),
        FpToIntRounding::Zero => value.trunc(),
        FpToIntRounding::NearestAway => value.round(),
    };
    let width = if sf { 64 } else { 32 };
    let result = fp_to_int_bits(rounded, width, unsigned);
    state.set_reg(rd, result);
    Ok(Step::Continue)
}

fn execute_fp_compare(
    state: &mut CpuState,
    pc: u64,
    word: u32,
) -> Result<Step, CpuError> {
    let ftype = (word >> 22) & 0x3;
    let width = match ftype {
        0 => 32,
        1 => 64,
        3 => 16,
        _ => return Err(unsupported(pc, word)),
    };
    let cmp_with_zero = (word >> 3) & 1 != 0;
    let rn = ((word >> 5) & 0x1F) as usize;
    let rm = ((word >> 16) & 0x1F) as usize;
    let lhs = fp_scalar_value(state, rn, width);
    let rhs = if cmp_with_zero {
        0.0
    } else {
        fp_scalar_value(state, rm, width)
    };
    state.nzcv = fp_compare_flags(lhs, rhs);
    Ok(Step::Continue)
}

fn execute_fmov_general(
    state: &mut CpuState,
    pc: u64,
    word: u32,
) -> Result<Step, CpuError> {
    let sf = word >> 31 != 0;
    let type_bits = (word >> 22) & 0x3;
    let from_fp = (word >> 16) & 1 == 0;
    let rn = ((word >> 5) & 0x1F) as u8;
    let rd = (word & 0x1F) as u8;
    let width = match (sf, type_bits) {
        (false, 0) => 32,
        (true, 1) => 64,
        (_, 3) => 16,
        _ => return Err(unsupported(pc, word)),
    };
    let mask = if width == 64 {
        u64::MAX
    } else {
        (1u64 << width) - 1
    };
    if from_fp {
        let value = (state.v[rn as usize] as u64) & mask;
        state.set_reg(rd, value);
    } else {
        let value = state.reg(rn) & mask;
        state.v[rd as usize] = u128::from(value);
    }
    Ok(Step::Continue)
}

fn fp_access_info(pc: u64, word: u32) -> Result<(u32, bool), CpuError> {
    let sz = (word >> 30) & 0x3;
    let opc = (word >> 22) & 0x3;
    match (sz, opc) {
        (0, 0) => Ok((1, false)),
        (0, 1) => Ok((1, true)),
        (1, 0) => Ok((2, false)),
        (1, 1) => Ok((2, true)),
        (2, 0) => Ok((4, false)),
        (2, 1) => Ok((4, true)),
        (3, 0) => Ok((8, false)),
        (3, 1) => Ok((8, true)),
        (0, 2) => Ok((16, false)),
        (0, 3) => Ok((16, true)),
        _ => Err(unsupported(pc, word)),
    }
}

fn execute_fp_load_store(
    state: &mut CpuState,
    memory: &mut AddressSpace,
    pc: u64,
    word: u32,
    bytes: u32,
    load: bool,
    addr: u64,
) -> Result<(), CpuError> {
    let rt = (word & 0x1F) as usize;
    if load {
        state.v[rt] = read_vector(memory, addr, bytes, pc)?;
    } else {
        write_vector(memory, addr, bytes, state.v[rt], pc)?;
    }
    Ok(())
}

fn execute_fp_pair(
    state: &mut CpuState,
    memory: &mut AddressSpace,
    pc: u64,
    word: u32,
) -> Result<Step, CpuError> {
    let bytes: u32 = match (word >> 30) & 0x3 {
        0 => 4,
        1 => 8,
        2 => 16,
        _ => return Err(unsupported(pc, word)),
    };
    let mode = (word >> 23) & 0x7;
    if mode > 3 {
        return Err(unsupported(pc, word));
    }
    let load = (word >> 22) & 1 != 0;
    let offset = sign_extend(((word >> 15) & 0x7F) as u64, 7) << bytes.trailing_zeros();
    let rt = (word & 0x1F) as usize;
    let rt2 = ((word >> 10) & 0x1F) as usize;
    let rn = ((word >> 5) & 0x1F) as u8;
    let base = state.reg_or_sp(rn);
    let addr = match mode {
        1 => base,
        _ => base.wrapping_add(offset),
    };
    if load {
        let first = read_vector(memory, addr, bytes, pc)?;
        let second = read_vector(memory, addr + bytes as u64, bytes, pc)?;
        state.v[rt] = first;
        state.v[rt2] = second;
    } else {
        write_vector(memory, addr, bytes, state.v[rt], pc)?;
        write_vector(memory, addr + bytes as u64, bytes, state.v[rt2], pc)?;
    }
    match mode {
        1 => state.set_reg_or_sp(rn, base.wrapping_add(offset)),
        3 => state.set_reg_or_sp(rn, addr),
        _ => {}
    }
    Ok(Step::Continue)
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

fn read_vector(
    memory: &AddressSpace,
    addr: u64,
    bytes: u32,
    pc: u64,
) -> Result<u128, CpuError> {
    let mut buf = [0u8; 16];
    memory
        .read(addr, &mut buf[..bytes as usize])
        .map_err(|source| CpuError::Memory { pc, source })?;
    Ok(u128::from_le_bytes(buf))
}

fn write_vector(
    memory: &mut AddressSpace,
    addr: u64,
    bytes: u32,
    value: u128,
    pc: u64,
) -> Result<(), CpuError> {
    let buf = value.to_le_bytes();
    memory
        .write(addr, &buf[..bytes as usize])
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

    fn run_mem(
        code: &[u32],
        setup: impl FnOnce(&mut CpuState, &mut AddressSpace),
    ) -> (CpuState, AddressSpace) {
        let mut space = space_with(code);
        space
            .map(0x8000, PAGE_SIZE, Permissions::READ_WRITE)
            .unwrap();
        let mut state = CpuState::new(CODE, 0x8000);
        setup(&mut state, &mut space);
        for _ in 0..code.len() {
            step(&mut state, &mut space).expect("instruction executes");
        }
        (state, space)
    }

    fn read_vec(space: &AddressSpace, addr: u64) -> u128 {
        let mut bytes = [0u8; 16];
        space.read(addr, &mut bytes).unwrap();
        u128::from_le_bytes(bytes)
    }

    fn assert_unsupported(word: u32) {
        let mut space = space_with(&[word]);
        let mut state = CpuState::new(CODE, 0x8000);
        assert_eq!(
            step(&mut state, &mut space),
            Err(CpuError::UnsupportedInstruction {
                pc: CODE,
                word
            })
        );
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
    fn adc_sbc_with_carry_and_flags() {
        let enc = |sf: bool, subtract: bool, set_flags: bool, rm: u32, rn: u32, rd: u32| {
            0x1A00_0000
                | ((sf as u32) << 31)
                | ((subtract as u32) << 30)
                | ((set_flags as u32) << 29)
                | (rm << 16)
                | (rn << 5)
                | rd
        };
        assert_eq!(enc(false, false, false, 1, 2, 1), 0x1A01_0041);
        assert_eq!(enc(false, true, true, 5, 4, 3), 0x7A05_0083);

        // adc w1, w2, w1 with carry set, ignoring upper bits and preserving flags.
        let (state, _) = run_mem(&[0x1A01_0041], |state, _| {
            state.x[1] = 0xFFFF_FFFF_0000_0005;
            state.x[2] = 10;
            state.nzcv = NZCV_C | NZCV_N | NZCV_V;
        });
        assert_eq!(state.x[1], 16);
        assert_eq!(state.nzcv, NZCV_C | NZCV_N | NZCV_V);

        // Same encoding with carry clear.
        let (state, _) = run_mem(&[0x1A01_0041], |state, _| {
            state.x[1] = 5;
            state.x[2] = 10;
            state.nzcv = 0;
        });
        assert_eq!(state.x[1], 15);
        assert_eq!(state.nzcv, 0);

        // adc x1, x2, x1 wraparound with carry set.
        let (state, _) = run_mem(&[0x9A01_0041], |state, _| {
            state.x[1] = 1;
            state.x[2] = u64::MAX;
            state.nzcv = NZCV_C;
        });
        assert_eq!(state.x[1], 1);
        assert_eq!(state.nzcv, NZCV_C);

        // adcs w1, w2, w1 zero result with carry out.
        let (state, _) = run_mem(&[0x3A01_0041], |state, _| {
            state.x[1] = 0;
            state.x[2] = 0xFFFF_FFFF;
            state.nzcv = NZCV_C;
        });
        assert_eq!(state.x[1], 0);
        assert_eq!(state.nzcv, NZCV_Z | NZCV_C);

        // adcs w1, w2, w1 no carry out.
        let (state, _) = run_mem(&[0x3A01_0041], |state, _| {
            state.x[1] = 0;
            state.x[2] = 0xFFFF_FFFF;
            state.nzcv = 0;
        });
        assert_eq!(state.x[1], 0xFFFF_FFFF);
        assert_eq!(state.nzcv, NZCV_N);

        // adcs w1, w2, w1 positive signed overflow from carry input.
        let (state, _) = run_mem(&[0x3A01_0041], |state, _| {
            state.x[1] = 0;
            state.x[2] = 0x7FFF_FFFF;
            state.nzcv = NZCV_C;
        });
        assert_eq!(state.x[1], 0x8000_0000);
        assert_eq!(state.nzcv, NZCV_N | NZCV_V);

        // adcs w1, w2, w1 negative signed overflow.
        let (state, _) = run_mem(&[0x3A01_0041], |state, _| {
            state.x[1] = 0x8000_0000;
            state.x[2] = 0x8000_0000;
            state.nzcv = NZCV_C;
        });
        assert_eq!(state.x[1], 1);
        assert_eq!(state.nzcv, NZCV_C | NZCV_V);

        // adcs x1, x2, x1 64-bit wraparound and overflow.
        let (state, _) = run_mem(&[0xBA01_0041], |state, _| {
            state.x[1] = 0;
            state.x[2] = u64::MAX;
            state.nzcv = NZCV_C;
        });
        assert_eq!(state.x[1], 0);
        assert_eq!(state.nzcv, NZCV_Z | NZCV_C);

        let (state, _) = run_mem(&[0xBA01_0041], |state, _| {
            state.x[1] = 0x7FFF_FFFF_FFFF_FFFF;
            state.x[2] = 0x7FFF_FFFF_FFFF_FFFF;
            state.nzcv = NZCV_C;
        });
        assert_eq!(state.x[1], u64::MAX);
        assert_eq!(state.nzcv, NZCV_N | NZCV_V);

        // sbc w1, w2, w1 with and without carry, preserving flags.
        let (state, _) = run_mem(&[0x5A01_0041], |state, _| {
            state.x[1] = 3;
            state.x[2] = 10;
            state.nzcv = NZCV_C | NZCV_N;
        });
        assert_eq!(state.x[1], 7);
        assert_eq!(state.nzcv, NZCV_C | NZCV_N);

        let (state, _) = run_mem(&[0x5A01_0041], |state, _| {
            state.x[1] = 3;
            state.x[2] = 10;
            state.nzcv = 0;
        });
        assert_eq!(state.x[1], 6);
        assert_eq!(state.nzcv, 0);

        // sbcs w1, w2, w1 borrow cases.
        let (state, _) = run_mem(&[0x7A01_0041], |state, _| {
            state.x[1] = 5;
            state.x[2] = 3;
            state.nzcv = NZCV_C;
        });
        assert_eq!(state.x[1], 0xFFFF_FFFE);
        assert_eq!(state.nzcv, NZCV_N);

        let (state, _) = run_mem(&[0x7A01_0041], |state, _| {
            state.x[1] = 5;
            state.x[2] = 3;
            state.nzcv = 0;
        });
        assert_eq!(state.x[1], 0xFFFF_FFFD);
        assert_eq!(state.nzcv, NZCV_N);

        // sbcs w1, w2, w1 zero inputs with borrow/no borrow.
        let (state, _) = run_mem(&[0x7A01_0041], |state, _| {
            state.x[1] = 0;
            state.x[2] = 0;
            state.nzcv = 0;
        });
        assert_eq!(state.x[1], 0xFFFF_FFFF);
        assert_eq!(state.nzcv, NZCV_N);

        let (state, _) = run_mem(&[0x7A01_0041], |state, _| {
            state.x[1] = 0;
            state.x[2] = 0;
            state.nzcv = NZCV_C;
        });
        assert_eq!(state.x[1], 0);
        assert_eq!(state.nzcv, NZCV_Z | NZCV_C);

        // sbcs w1, w2, w1 signed overflow in both directions.
        let (state, _) = run_mem(&[0x7A01_0041], |state, _| {
            state.x[1] = 0;
            state.x[2] = 0x8000_0000;
            state.nzcv = 0;
        });
        assert_eq!(state.x[1], 0x7FFF_FFFF);
        assert_eq!(state.nzcv, NZCV_C | NZCV_V);

        let (state, _) = run_mem(&[0x7A01_0041], |state, _| {
            state.x[1] = 0x8000_0000;
            state.x[2] = 0x7FFF_FFFF;
            state.nzcv = 0;
        });
        assert_eq!(state.x[1], 0xFFFF_FFFE);
        assert_eq!(state.nzcv, NZCV_N | NZCV_V);

        // sbcs x3, x4, x5 64-bit borrow.
        let (state, _) = run_mem(&[0xFA05_0083], |state, _| {
            state.x[4] = 0;
            state.x[5] = 0;
            state.nzcv = 0;
        });
        assert_eq!(state.x[3], u64::MAX);
        assert_eq!(state.nzcv, NZCV_N);

        // Destination wzr is discarded and flags are still updated by adcs.
        let (state, _) = run_mem(&[enc(false, false, true, 1, 2, 31)], |state, _| {
            state.x[1] = 0;
            state.x[2] = 0xFFFF_FFFF;
            state.nzcv = NZCV_C;
            state.sp = 0x1234_5678;
        });
        assert_eq!(state.sp, 0x1234_5678);
        assert_eq!(state.nzcv, NZCV_Z | NZCV_C);

        assert_unsupported(0x1A01_0041 | (1 << 21));
        assert_unsupported(0x1A01_0041 | (1 << 22));
        assert_unsupported(0x1A01_0041 | (1 << 10));
        assert_unsupported(0x1A01_0041 | (1 << 15));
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
    fn add_sub_extended_register() {
        // add x0, x2, w1, sxtw #3 ; add x3, sp, x4 ; add w5, w6, w7, uxtb #2
        let mut space = space_with(&[
            0x8B21_CC40, // add x0, x2, w1, sxtw #3
            0x8B24_63E3, // add x3, sp, x4
            0x0B27_08C5, // add w5, w6, w7, uxtb #2
        ]);
        let mut state = CpuState::new(CODE, 0x8000);
        state.x[1] = 0x1234_5678_FFFF_FFFE;
        state.x[2] = 0x1000;
        state.x[4] = 0x123;
        state.x[6] = 0x1_0000_0100;
        state.x[7] = 0xFE;
        for _ in 0..3 {
            step(&mut state, &mut space).unwrap();
        }
        assert_eq!(state.x[0], 0xFF0);
        assert_eq!(state.x[3], 0x8123);
        assert_eq!(state.x[5], 0x4F8);
        // Re-run the flag-setting form from a clean state.
        let mut space = space_with(&[0x6B22_0821]);
        let mut state = CpuState::new(CODE, 0x8000);
        state.x[1] = 0x100;
        state.x[2] = 0xFE;
        step(&mut state, &mut space).unwrap();
        assert_eq!(state.x[1], 0x100u64.wrapping_sub(0x3F8) & 0xFFFF_FFFF);
        assert!(!state.flag(NZCV_C));
        assert!(state.flag(NZCV_N));
        assert!(!state.flag(NZCV_Z));
    }

    #[test]
    fn add_sub_extended_rejects_oversized_shift() {
        // add x0, x1, x2, uxtb #5 (imm3 == 5)
        let mut space = space_with(&[0x8B22_1420]);
        let mut state = CpuState::new(CODE, 0x8000);
        assert!(matches!(
            step(&mut state, &mut space),
            Err(CpuError::UnsupportedInstruction {
                pc: CODE,
                word: 0x8B22_1420
            })
        ));
    }

    #[test]
    fn logical_immediate_decodes_busybox_word() {
        // and xzr, x0, #0xfffffffffffffff0
        assert_eq!(
            decode_logical_immediate(true, 1, 0x3c, 0x3b),
            Some(0xffff_ffff_ffff_fff0)
        );
        let mut space = space_with(&[0x927C_EC1F, 0xD280_0021]);
        let mut state = CpuState::new(CODE, 0x8000);
        state.x[0] = 0x123F;
        state.nzcv = NZCV_N;
        step(&mut state, &mut space).unwrap();
        step(&mut state, &mut space).unwrap();
        assert_eq!(state.pc, CODE + 8);
        assert_eq!(state.x[0], 0x123F);
        assert_eq!(state.sp, 0x1230);
        assert_eq!(state.x[1], 1);
        assert_eq!(state.nzcv, NZCV_N);
    }

    #[test]
    fn logical_immediate_and_orr_eor_64() {
        // and x0, x1, #0xff ; orr x2, x1, #0xff ; eor x3, x1, #0xff
        let mut space = space_with(&[
            0x9240_1C20, // and x0, x1, #0xff
            0xB240_1C22, // orr x2, x1, #0xff
            0xD240_1C23, // eor x3, x1, #0xff
            0x9244_1C24, // and x4, x1, #0xf00000000000000f
        ]);
        let mut state = CpuState::new(CODE, 0x8000);
        state.x[1] = 0x0123_4567_89AB_CDEF;
        for _ in 0..4 {
            step(&mut state, &mut space).unwrap();
        }
        assert_eq!(state.x[0], 0xEF);
        assert_eq!(state.x[2], 0x0123_4567_89AB_CDFF);
        assert_eq!(state.x[3], 0x0123_4567_89AB_CD10);
        assert_eq!(state.x[4], 0x0000_0000_0000_000F);
    }

    #[test]
    fn logical_immediate_32_and_replicated_elements() {
        let mut space = space_with(&[
            0x1200_1C20, // and w0, w1, #0xff
            0x3200_9C22, // orr w2, w1, #0x00ff00ff
            0x5200_9C23, // eor w3, w1, #0x00ff00ff
        ]);
        let mut state = CpuState::new(CODE, 0x8000);
        state.x[1] = 0xFFFF_FFFF_FFFF_FF00;
        for _ in 0..3 {
            step(&mut state, &mut space).unwrap();
        }
        assert_eq!(state.x[0], 0);
        assert_eq!(state.x[2], 0xFFFF_FFFF);
        assert_eq!(state.x[3], 0xFF00_FFFF);
    }

    #[test]
    fn logical_immediate_ands_sets_flags() {
        // ands x0, x1, #0xfffffffffffffff0
        let mut space = space_with(&[0xF27C_EC20]);
        let mut state = CpuState::new(CODE, 0x8000);
        state.nzcv = NZCV_N | NZCV_Z | NZCV_C | NZCV_V;
        state.x[1] = 0x0F;
        step(&mut state, &mut space).unwrap();
        assert_eq!(state.x[0], 0);
        assert!(state.flag(NZCV_Z));
        assert!(!state.flag(NZCV_N));
        assert!(!state.flag(NZCV_C));
        assert!(!state.flag(NZCV_V));

        state.pc = CODE;
        state.x[1] = 0x8000_0000_0000_000F;
        step(&mut state, &mut space).unwrap();
        assert_eq!(state.x[0], 0x8000_0000_0000_0000);
        assert!(state.flag(NZCV_N));
        assert!(!state.flag(NZCV_Z));
    }

    #[test]
    fn logical_immediate_reserved_encodings_fault() {
        for word in [
            0x1240_0000, // N=1 with sf=0
            0x1200_7C00, // 32-bit all-ones run (S == levels)
            0x9240_FC00, // 64-bit all-ones run (S == levels)
            0x1200_F800, // N=0, imms=111110
            0x1200_FC00, // N=0, imms=111111
        ] {
            let mut space = space_with(&[word]);
            let mut state = CpuState::new(CODE, 0x8000);
            assert!(
                matches!(
                    step(&mut state, &mut space),
                    Err(CpuError::UnsupportedInstruction { pc: CODE, word: w }) if w == word
                ),
                "expected {word:#010x} to be rejected"
            );
        }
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
    fn load_store_immediate_sizes_and_signed_extension() {
        let mut space = space_with(&[
            0x3900_0020, // strb w0, [x1]
            0x3940_0022, // ldrb w2, [x1]
            0x3980_0023, // ldrsb x3, [x1]
            0x39C0_0024, // ldrsb w4, [x1]
            0x7900_0020, // strh w0, [x1, #0] (keys off x1=0x8000)
            0x79C0_0025, // ldrsh w5, [x1]
            0xB980_0026, // ldrsw x6, [x1]
        ]);
        space
            .map(0x8000, PAGE_SIZE, Permissions::READ_WRITE)
            .unwrap();
        space.write(0x8000, &[0x80]).unwrap();
        let mut state = CpuState::new(CODE, 0x8000);
        state.x[0] = 0x80;
        state.x[1] = 0x8000;
        step(&mut state, &mut space).unwrap();
        assert_eq!(space.read_u32(0x8000).unwrap(), 0x80);
        step(&mut state, &mut space).unwrap();
        assert_eq!(state.x[2], 0x80);
        // ldrsb/ldrsh/ldrsw from 0x8000 still see 0x80 (strh then writes 0x80,0x00)
        step(&mut state, &mut space).unwrap();
        assert_eq!(state.x[3], 0xffff_ffff_ffff_ff80);
        step(&mut state, &mut space).unwrap();
        assert_eq!(state.x[4], 0xffff_ff80);
        step(&mut state, &mut space).unwrap();
        assert_eq!(space.read_u32(0x8000).unwrap() & 0xFFFF, 0x80);
        step(&mut state, &mut space).unwrap();
        assert_eq!(state.x[5], 0x80);
        step(&mut state, &mut space).unwrap();
        assert_eq!(state.x[6], 0x80);
    }

    #[test]
    fn load_store_post_and_pre_index() {
        let mut space = space_with(&[
            0xF840_8441, // ldr x1, [x2], #8
            0xF81F_8C20, // str x0, [x1, #-8]!
        ]);
        space
            .map(0x8000, PAGE_SIZE, Permissions::READ_WRITE)
            .unwrap();
        space.write_u64(0x8010, 0x1122_3344_5566_7788).unwrap();
        let mut state = CpuState::new(CODE, 0x8000);
        state.x[2] = 0x8010;
        step(&mut state, &mut space).unwrap();
        assert_eq!(state.x[1], 0x1122_3344_5566_7788);
        assert_eq!(state.x[2], 0x8018);
        state.x[0] = 0xABCD;
        state.x[1] = 0x8008;
        step(&mut state, &mut space).unwrap();
        assert_eq!(state.x[1], 0x8000);
        assert_eq!(space.read_u64(0x8000).unwrap(), 0xABCD);
    }

    #[test]
    fn load_store_reserved_encodings_and_prefetch_hint() {
        for word in [0xB9C0_0020, 0xF9C0_0020] {
            let mut space = space_with(&[word]);
            let mut state = CpuState::new(CODE, 0x8000);
            assert!(matches!(
                step(&mut state, &mut space),
                Err(CpuError::UnsupportedInstruction { pc: CODE, word: w }) if w == word
            ));
        }
        let mut space = space_with(&[0xF980_0000]); // prfm pldl1keep, [x0]
        let mut state = CpuState::new(CODE, 0x8000);
        state.x[0] = 0; // unmapped; a hint must not fault
        assert_eq!(step(&mut state, &mut space), Ok(Step::Continue));
        assert_eq!(state.pc, CODE + 4);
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

    #[test]
    fn b_cond_branches_by_condition_flags() {
        let branch_pc = |word: u32, nzcv: u32| -> u64 {
            let mut state = CpuState::new(CODE, 0x8000);
            state.nzcv = nzcv;
            let mut space = space_with(&[word]);
            step(&mut state, &mut space).unwrap();
            state.pc
        };

        assert_eq!(branch_pc(0x5400_0040, 0), CODE + 4); // b.eq not taken
        assert_eq!(branch_pc(0x5400_0040, NZCV_Z), CODE + 8); // b.eq taken
        assert_eq!(branch_pc(0x5400_0041, 0), CODE + 8); // b.ne taken
        assert_eq!(branch_pc(0x5400_0041, NZCV_Z), CODE + 4); // b.ne not taken
        assert_eq!(branch_pc(0x5400_0048, NZCV_C | NZCV_Z), CODE + 4); // b.hi needs !Z
        assert_eq!(branch_pc(0x5400_0048, NZCV_C), CODE + 8);
        assert_eq!(branch_pc(0x5400_0048, 0), CODE + 4);
        assert_eq!(branch_pc(0x54FF_FFE0, NZCV_Z), CODE - 4); // b.eq -4

        assert_unsupported(0x5400_0050); // conditional branch with bit4 set
    }

    #[test]
    fn ccmp_and_ccmn_condition_and_fallback() {
        // ccmp w1, #0, #0, cs
        let (state, _) = run_mem(&[0x7A40_2820], |state, _| {
            state.x[1] = 0;
            state.nzcv = NZCV_C;
        });
        assert_eq!(state.nzcv, NZCV_Z | NZCV_C);

        let (state, _) = run_mem(&[0x7A40_2820], |state, _| {
            state.x[1] = 0;
            state.nzcv = 0;
        });
        assert_eq!(state.nzcv, 0);

        // ccmn w2, #5, #0xa, eq
        let (state, _) = run_mem(&[0x3A45_084A], |state, _| {
            state.x[2] = 0xFFFF_FFFB;
            state.nzcv = NZCV_N;
        });
        assert_eq!(state.nzcv, 0xA000_0000);

        let (state, _) = run_mem(&[0x3A45_084A], |state, _| {
            state.x[2] = 0xFFFF_FFFB;
            state.nzcv = NZCV_Z;
        });
        assert_eq!(state.nzcv, NZCV_Z | NZCV_C);

        // ccmp w3, w4, #7, ne
        let (state, _) = run_mem(&[0x7A44_1067], |state, _| {
            state.x[3] = 10;
            state.x[4] = 10;
            state.nzcv = 0;
        });
        assert_eq!(state.nzcv, NZCV_Z | NZCV_C);

        let (state, _) = run_mem(&[0x7A44_1067], |state, _| {
            state.x[3] = 10;
            state.x[4] = 10;
            state.nzcv = NZCV_Z;
        });
        assert_eq!(state.nzcv, 0x7000_0000);

        // ccmp x1, x2, #3, lt
        let (state, _) = run_mem(&[0xFA42_B023], |state, _| {
            state.x[1] = 5;
            state.x[2] = 6;
            state.nzcv = NZCV_N;
        });
        assert_eq!(state.nzcv, NZCV_N);

        let (state, _) = run_mem(&[0xFA42_B023], |state, _| {
            state.x[1] = 5;
            state.x[2] = 6;
            state.nzcv = 0;
        });
        assert_eq!(state.nzcv, 0x3000_0000);
    }

    #[test]
    fn conditional_select_family() {
        // csel x0, x1, x2, eq
        let (state, _) = run_mem(&[0x9A82_0020], |state, _| {
            state.x[1] = 0x111;
            state.x[2] = 0x222;
            state.nzcv = NZCV_Z;
        });
        assert_eq!(state.x[0], 0x111);
        let (state, _) = run_mem(&[0x9A82_0020], |state, _| {
            state.x[1] = 0x111;
            state.x[2] = 0x222;
            state.nzcv = 0;
        });
        assert_eq!(state.x[0], 0x222);

        // csinc x3, x4, x5, ne
        let (state, _) = run_mem(&[0x9A85_1483], |state, _| {
            state.x[4] = 0x10;
            state.x[5] = 0x20;
            state.nzcv = 0;
        });
        assert_eq!(state.x[3], 0x10);
        let (state, _) = run_mem(&[0x9A85_1483], |state, _| {
            state.x[4] = 0x10;
            state.x[5] = 0x20;
            state.nzcv = NZCV_Z;
        });
        assert_eq!(state.x[3], 0x21);

        // csinv x6, x7, x8, ge
        let (state, _) = run_mem(&[0xDA88_A0E6], |state, _| {
            state.x[7] = 0xABCD;
            state.x[8] = 0x0F;
            state.nzcv = 0;
        });
        assert_eq!(state.x[6], 0xABCD);
        let (state, _) = run_mem(&[0xDA88_A0E6], |state, _| {
            state.x[7] = 0xABCD;
            state.x[8] = 0x0F;
            state.nzcv = NZCV_N;
        });
        assert_eq!(state.x[6], 0xFFFF_FFFF_FFFF_FFF0);

        // csneg w9, w10, w11, lt
        let (state, _) = run_mem(&[0x5A8B_B549], |state, _| {
            state.x[10] = 0x1234;
            state.x[11] = 5;
            state.nzcv = NZCV_N;
        });
        assert_eq!(state.x[9], 0x1234);
        let (state, _) = run_mem(&[0x5A8B_B549], |state, _| {
            state.x[10] = 0x1234;
            state.x[11] = 5;
            state.nzcv = 0;
        });
        assert_eq!(state.x[9], 0xFFFF_FFFB);
    }

    #[test]
    fn movn_and_wide_moves() {
        let (state, _) = run(&[0x9280_0000]);
        assert_eq!(state.x[0], u64::MAX);

        let (state, _) = run(&[0x1282_4680]);
        assert_eq!(state.x[0], 0xFFFF_EDCB);

        let (state, _) = run(&[0x92A2_4681]);
        assert_eq!(state.x[1], 0xFFFF_FFFF_EDCB_FFFF);

        assert_unsupported(0x12C0_0000);
    }

    #[test]
    fn bitfield_insert_extract_and_invalid() {
        // lsr x14, x2, #1
        let (state, _) = run_mem(&[0xD341_FC4E], |state, _| {
            state.x[2] = 0x8000_0000_0000_0001;
        });
        assert_eq!(state.x[14], 0x4000_0000_0000_0000);

        // lsl x0, x1, #4
        let (state, _) = run_mem(&[0xD37C_EC20], |state, _| {
            state.x[1] = 0xF000_0000_0000_0001;
        });
        assert_eq!(state.x[0], 0x10);

        // asr w0, w1, #3
        let (state, _) = run_mem(&[0x1303_7C20], |state, _| {
            state.x[1] = 0x8000_0018;
        });
        assert_eq!(state.x[0], 0xF000_0003);

        // ubfx x0, x1, #8, #8
        let (state, _) = run_mem(&[0xD348_3C20], |state, _| {
            state.x[1] = 0x1234_5678_9ABC_DEF0;
        });
        assert_eq!(state.x[0], 0xDE);

        // sbfx x0, x1, #4, #8
        let (state, _) = run_mem(&[0x9344_2C20], |state, _| {
            state.x[1] = 0x880;
        });
        assert_eq!(state.x[0], 0xFFFF_FFFF_FFFF_FF88);

        // bfi x0, x1, #8, #8
        let (state, _) = run_mem(&[0xB378_1C20], |state, _| {
            state.x[0] = 0xAAAA_AAAA_AAAA_AAAA;
            state.x[1] = 0xBB;
        });
        assert_eq!(state.x[0], 0xAAAA_AAAA_AAAA_BBAA);

        // bfxil x0, x1, #4, #8
        let (state, _) = run_mem(&[0xB344_2C20], |state, _| {
            state.x[0] = 0xAAAA_AAAA_AAAA_AA00;
            state.x[1] = 0x1234_5678_9ABC_DE4F;
        });
        assert_eq!(state.x[0], 0xAAAA_AAAA_AAAA_AAE4);

        // sbfiz x0, x1, #8, #8
        let (state, _) = run_mem(&[0x9378_1C20], |state, _| {
            state.x[1] = 0x80;
        });
        assert_eq!(state.x[0], 0xFFFF_FFFF_FFFF_8000);

        for word in [0x1340_0000, 0x5320_0000, 0x5300_8000, 0xF340_0000] {
            assert_unsupported(word);
        }
    }

    #[test]
    fn extr_and_ror_immediate() {
        // ror w7, w7, #16 — exact Nix encoding; upper 32 bits of X7 ignored.
        let (state, _) = run_mem(&[0x1387_40E7], |state, _| {
            state.x[7] = 0xFFFF_FFFF_1234_5678;
        });
        assert_eq!(state.x[7], 0x5678_1234);

        // extr x1, x2, x3, #13 — general 64-bit extract.
        let (state, _) = run_mem(&[0x93C3_3441], |state, _| {
            state.x[2] = 0x1122_3344_5566_7788;
            state.x[3] = 0x99AA_BBCC_DDEE_FF00;
        });
        assert_eq!(state.x[1], 0xBC44_CD55_DE66_EF77);

        // extr w1, w2, w3, #5 — general 32-bit extract zero-extends.
        let (state, _) = run_mem(&[0x1383_1441], |state, _| {
            state.x[2] = 0xFFFF_FFFF_1234_5678;
            state.x[3] = 0xFFFF_FFFF_9ABC_DEF0;
        });
        assert_eq!(state.x[1], 0xC4D5_E6F7);

        // ror x6, x5, #16 — 64-bit alias with Rn == Rm.
        let (state, _) = run_mem(&[0x93C5_40A6], |state, _| {
            state.x[5] = 0x99AA_BBCC_DDEE_FF00;
        });
        assert_eq!(state.x[6], 0xFF00_99AA_BBCC_DDEE);

        // Edge lsb values: 0 returns the second source; 31 and 63 mix both.
        let (state, _) = run_mem(&[0x93C3_0041], |state, _| {
            state.x[2] = 0x1122_3344_5566_7788;
            state.x[3] = 0x99AA_BBCC_DDEE_FF00;
        });
        assert_eq!(state.x[1], 0x99AA_BBCC_DDEE_FF00);

        let (state, _) = run_mem(&[0x1383_7C41], |state, _| {
            state.x[2] = 0xFFFF_FFFF_1234_5678;
            state.x[3] = 0xFFFF_FFFF_9ABC_DEF0;
        });
        assert_eq!(state.x[1], 0x2468_ACF1);

        let (state, _) = run_mem(&[0x93C3_FC41], |state, _| {
            state.x[2] = 0x1122_3344_5566_7788;
            state.x[3] = 0x99AA_BBCC_DDEE_FF00;
        });
        assert_eq!(state.x[1], 0x2244_6688_AACC_EF11);

        // XZR sources read zero; destination 31 discards and never writes SP.
        let (state, _) = run_mem(&[0x139F_1441], |state, _| {
            state.x[2] = 0x1234_5678;
        });
        assert_eq!(state.x[1], 0xC000_0000);

        let (state, _) = run_mem(&[0x1383_17E1], |state, _| {
            state.x[3] = 0x9ABC_DEF0;
        });
        assert_eq!(state.x[1], 0x04D5_E6F7);

        let (state, _) = run_mem(&[0x1383_145F], |state, _| {
            state.sp = 0x1234_0000;
            state.x[2] = 0x1234_5678;
            state.x[3] = 0x9ABC_DEF0;
        });
        assert_eq!(state.sp, 0x1234_0000);
        assert_eq!(state.x[2], 0x1234_5678);
        assert_eq!(state.x[3], 0x9ABC_DEF0);

        // N must equal sf; 32-bit imms must stay below 32; bit 21 is fixed 0.
        for word in [
            0x13C7_40E7, // N=1 with sf=0
            0x9387_40E7, // N=0 with sf=1
            0x1387_80E7, // imms=32 with sf=0
            0x13A7_40E7, // bit 21 set
            0x5387_40E7, // bit 30 set
        ] {
            assert_unsupported(word);
        }
    }

    #[test]
    fn mrs_msr_system_registers() {
        let (state, _) = run(&[0xD53B_00E5]); // mrs x5, dczid_el0
        assert_eq!(state.x[5], 0x10);
        assert_eq!(state.pc, CODE + 4);

        let (state, _) = run_mem(&[0xD53B_D041], |state, _| {
            state.tpidr_el0 = 0x1234_5678_9ABC_DEF0;
        });
        assert_eq!(state.x[1], 0x1234_5678_9ABC_DEF0);

        let (state, _) = run_mem(&[0xD51B_D042], |state, _| {
            state.x[2] = 0xDEAD_BEEF_CAFE_BABE;
        });
        assert_eq!(state.tpidr_el0, 0xDEAD_BEEF_CAFE_BABE);
        assert_eq!(state.pc, CODE + 4);

        // Generic timer: mrs x2, cntvct_el0 and its physical-counter sibling.
        let (state, _) = run(&[0xD53B_E042]);
        let virtual_counter = state.x[2];
        assert!(virtual_counter > 0);
        let (state, _) = run(&[0xD53B_E020]); // mrs x0, cntpct_el0
        assert!(state.x[0] >= virtual_counter);
        let (state, _) = run(&[0xD53B_E000]); // mrs x0, cntfrq_el0
        assert_eq!(state.x[0], GUEST_COUNTER_HZ);

        // FPCR/FPSR reset to zero, read zero-extended, and write low 32 bits.
        let (state, _) = run(&[0xD53B_4400]); // mrs x0, fpcr
        assert_eq!(state.x[0], 0);
        let (state, _) = run_mem(&[0xD53B_4401], |state, _| {
            state.fpcr = 0x00C0_0040;
        });
        assert_eq!(state.x[1], 0x00C0_0040);
        let (state, _) = run_mem(&[0xD51B_4402], |state, _| {
            state.x[2] = 0xFFFF_FFFF_00C0_0040;
        });
        assert_eq!(state.fpcr, 0x00C0_0040);
        let (state, _) = run(&[0xD53B_4420]); // mrs x0, fpsr
        assert_eq!(state.x[0], 0);
        let (state, _) = run_mem(&[0xD53B_4421], |state, _| {
            state.fpsr = 0x8000_001F;
        });
        assert_eq!(state.x[1], 0x8000_001F);
        let (state, _) = run_mem(&[0xD51B_4422], |state, _| {
            state.x[2] = 0x1234_5678_9ABC_DEF0;
        });
        assert_eq!(state.fpsr, 0x9ABC_DEF0);

        assert_unsupported(0xD51B_00E5); // msr dczid_el0, x5
        assert_unsupported(0xD53B_E0E5); // unknown system register read
        assert_unsupported(0xD51B_E000); // msr cntfrq_el0, x0
        assert_unsupported(0xD51B_E020); // msr cntpct_el0, x0
        assert_unsupported(0xD51B_E040); // msr cntvct_el0, x0
        assert_unsupported(0xD538_0000); // unknown system register read
    }

    #[test]
    fn load_store_register_offset_and_literal() {
        // ldrb w8, [x1, x14]
        let (state, _) = run_mem(&[0x386E_6828], |state, space| {
            state.x[1] = 0x8000;
            state.x[14] = 3;
            space.write(0x8003, &[0xAB]).unwrap();
        });
        assert_eq!(state.x[8], 0xAB);

        // ldr x0, [x1, x2, lsl #3]
        let (state, _) = run_mem(&[0xF862_7820], |state, space| {
            state.x[1] = 0x8000;
            state.x[2] = 2;
            space.write(0x8010, &0x1122_3344_5566_7788u64.to_le_bytes()).unwrap();
        });
        assert_eq!(state.x[0], 0x1122_3344_5566_7788);

        // str w3, [x4, w5, uxtw #2]
        let (state, space) = run_mem(&[0xB825_5883], |state, _| {
            state.x[4] = 0x8000;
            state.x[5] = 0xFFFF_FFFF_0000_0003;
            state.x[3] = 0xDEAD_BEEF_CAFE_BABE;
        });
        assert_eq!(state.pc, CODE + 4);
        assert_eq!(space.read_u32(0x800C).unwrap(), 0xCAFE_BABE);

        // ldr x0, [x1, w2, sxtw #3]
        let (state, _) = run_mem(&[0xF862_D820], |state, space| {
            state.x[1] = 0x8010;
            state.x[2] = u64::MAX;
            space.write(0x8008, &0x0102_0304_0506_0708u64.to_le_bytes()).unwrap();
        });
        assert_eq!(state.x[0], 0x0102_0304_0506_0708);

        // prfm pldl1keep, [x1, x2] is a hint
        let (state, _) = run(&[0xF8A2_6820]);
        assert_eq!(state.pc, CODE + 4);

        assert_unsupported(0xF862_0820); // invalid option 0

        // ldr x0, +8
        let (state, _) = run_mem(&[0x5800_0040], |_, space| {
            space.write(CODE + 8, &0x1122_3344_5566_7788u64.to_le_bytes()).unwrap();
        });
        assert_eq!(state.x[0], 0x1122_3344_5566_7788);

        // ldr w1, +8
        let (state, _) = run_mem(&[0x1800_0041], |_, space| {
            space.write_u32(CODE + 8, 0x89AB_CDEF).unwrap();
        });
        assert_eq!(state.x[1], 0x89AB_CDEF);

        // ldrsw x2, +8
        let (state, _) = run_mem(&[0x9800_0042], |_, space| {
            space.write_u32(CODE + 8, 0x8000_0001).unwrap();
        });
        assert_eq!(state.x[2], 0xFFFF_FFFF_8000_0001);

        // prfm pldl1keep, +8 is a hint
        let (state, _) = run(&[0xD800_0040]);
        assert_eq!(state.pc, CODE + 4);

        // ldr x0, -8 from CODE+8
        let mut space = space_with(&[0, 0, 0x58FF_FFC0]);
        space
            .write(CODE, &0x8877_6655_4433_2211u64.to_le_bytes())
            .unwrap();
        let mut state = CpuState::new(CODE + 8, 0x8000);
        step(&mut state, &mut space).unwrap();
        assert_eq!(state.x[0], 0x8877_6655_4433_2211);
        assert_eq!(state.pc, CODE + 12);
    }

    #[test]
    fn simd_dup_and_umov() {
        let (state, _) = run_mem(&[0x4E01_0C20], |state, _| {
            state.x[1] = 0xAB;
        });
        assert_eq!(state.v[0], u128::from_le_bytes([0xAB; 16]));

        let (state, _) = run_mem(&[0x4E04_0C41], |state, _| {
            state.x[2] = 0x1234_5678;
        });
        let lane = 0x1234_5678u128;
        assert_eq!(state.v[1], lane | (lane << 32) | (lane << 64) | (lane << 96));

        let (state, _) = run_mem(&[0x0E04_0C62], |state, _| {
            state.x[3] = 0xCAFE_BABE;
        });
        assert_eq!(state.v[2], u128::from(0xCAFE_BABE_CAFE_BABEu64));

        let (state, _) = run_mem(&[0x4E08_3C01], |state, _| {
            state.v[0] = 0x1122_3344_5566_7788_99AA_BBCC_DDEE_FF00u128;
        });
        assert_eq!(state.x[1], 0x99AA_BBCC_DDEE_FF00);

        let (state, _) = run_mem(&[0x4E18_3C06], |state, _| {
            state.v[0] = 0x1122_3344_5566_7788_99AA_BBCC_DDEE_FF00u128;
        });
        assert_eq!(state.x[6], 0x1122_3344_5566_7788);

        assert_unsupported(0x4E00_0C20); // imm5 == 0
        assert_unsupported(0x0E08_0C20); // dword duplicate with Q == 0
    }

    #[test]
    fn simd_two_register_misc_scalar_compare_zero_abs_neg() {
        let enc = |u: bool, opcode: u32, size: u32, rn: u32, rd: u32| -> u32 {
            0x5E20_0000
                | ((u as u32) << 29)
                | (size << 22)
                | (opcode << 12)
                | (1 << 11)
                | (rn << 5)
                | rd
        };
        assert_eq!(enc(true, 0x08, 3, 31, 31), 0x7EE0_8BFF);

        // Exact fault: cmge d31, d31, #0.
        let (state, _) = run_mem(&[0x7EE0_8BFF], |state, _| {
            state.v[31] = u128::from(0x8000_0000_0000_0000u64) | (0xAAAAu128 << 64);
        });
        assert_eq!(state.v[31], 0);
        let (state, _) = run_mem(&[0x7EE0_8BFF], |state, _| {
            state.v[31] = 0xBBBBu128 << 64;
        });
        assert_eq!(state.v[31], u128::from(u64::MAX));
        let (state, _) = run_mem(&[0x7EE0_8BFF], |state, _| {
            state.v[31] = u128::from(1u64) | (0xCCCCu128 << 64);
        });
        assert_eq!(state.v[31], u128::from(u64::MAX));

        // Scalar CMGT #0.
        let cmgt = enc(false, 0x08, 3, 30, 31);
        let (state, _) = run_mem(&[cmgt], |state, _| {
            state.v[30] = u128::from(-1i64 as u64);
        });
        assert_eq!(state.v[31], 0);
        let (state, _) = run_mem(&[cmgt], |state, _| {
            state.v[30] = 0;
        });
        assert_eq!(state.v[31], 0);
        let (state, _) = run_mem(&[cmgt], |state, _| {
            state.v[30] = 1;
        });
        assert_eq!(state.v[31], u128::from(u64::MAX));

        // Scalar CMEQ #0.
        let cmeq = enc(false, 0x09, 3, 30, 31);
        let (state, _) = run_mem(&[cmeq], |state, _| {
            state.v[30] = 0;
        });
        assert_eq!(state.v[31], u128::from(u64::MAX));
        let (state, _) = run_mem(&[cmeq], |state, _| {
            state.v[30] = 1;
        });
        assert_eq!(state.v[31], 0);

        // Scalar CMLT #0.
        let cmlt = enc(false, 0x0A, 3, 30, 31);
        let (state, _) = run_mem(&[cmlt], |state, _| {
            state.v[30] = u128::from((-5i64) as u64);
        });
        assert_eq!(state.v[31], u128::from(u64::MAX));
        let (state, _) = run_mem(&[cmlt], |state, _| {
            state.v[30] = 0;
        });
        assert_eq!(state.v[31], 0);

        // Scalar CMLE #0.
        let cmle = enc(true, 0x09, 3, 30, 31);
        let (state, _) = run_mem(&[cmle], |state, _| {
            state.v[30] = u128::from((-1i64) as u64);
        });
        assert_eq!(state.v[31], u128::from(u64::MAX));
        let (state, _) = run_mem(&[cmle], |state, _| {
            state.v[30] = 0;
        });
        assert_eq!(state.v[31], u128::from(u64::MAX));
        let (state, _) = run_mem(&[cmle], |state, _| {
            state.v[30] = 1;
        });
        assert_eq!(state.v[31], 0);

        // Scalar ABS.
        let abs = enc(false, 0x0B, 3, 30, 31);
        let (state, _) = run_mem(&[abs], |state, _| {
            state.v[30] = u128::from((-5i64) as u64) | (0x1234u128 << 64);
        });
        assert_eq!(state.v[31], 5);
        let (state, _) = run_mem(&[abs], |state, _| {
            state.v[30] = u128::from(i64::MIN as u64);
        });
        assert_eq!(state.v[31], u128::from(i64::MIN as u64));

        // Scalar NEG.
        let neg = enc(true, 0x0B, 3, 30, 31);
        let (state, _) = run_mem(&[neg], |state, _| {
            state.v[30] = u128::from(5u64) | (0x1234u128 << 64);
        });
        assert_eq!(state.v[31], u128::from((-5i64) as u64));
        let (state, _) = run_mem(&[neg], |state, _| {
            state.v[30] = u128::from(i64::MIN as u64);
        });
        assert_eq!(state.v[31], u128::from(i64::MIN as u64));

        assert_unsupported(enc(false, 0x08, 2, 30, 31)); // scalar size != 3
        // Clearing Q leaves the Advanced SIMD encoding space for scalar FP
        // two-source; an unsupported ftype there must still fault.
        assert_unsupported(enc(false, 0x08, 2, 30, 31) & !(1 << 30));
        assert_unsupported(enc(false, 0x0C, 3, 30, 31)); // scalar opcode not supported
        assert_unsupported(enc(true, 0x0A, 3, 30, 31)); // reserved U=1 opcode 0x0A
    }

    #[test]
    fn simd_two_register_misc_compare_zero_abs_neg() {
        // cmeq v31.16b, v31.16b, #0 — the fourth word Nix executes.
        let (state, _) = run_mem(&[0x4E20_9BFF], |state, _| {
            state.v[31] = u128::from_le_bytes([0, 1, 2, 0, 4, 5, 6, 0, 8, 9, 10, 11, 12, 0, 14, 15]);
        });
        let expected = u128::from_le_bytes([
            0xFF, 0, 0, 0xFF, 0, 0, 0, 0xFF, 0, 0, 0, 0, 0, 0xFF, 0, 0,
        ]);
        assert_eq!(state.v[31], expected);

        let make = |u: u32, op: u32, size: u32, q: u32, rn: u32, rd: u32| -> u32 {
            (q << 30) | (u << 29) | 0x0E20_0800 | (size << 22) | (op << 12) | (rn << 5) | rd
        };
        let data_16 = u128::from_le_bytes([
            0x00, 0x01, 0x7F, 0x80, 0xFF, 0x00, 0x05, 0x00, 0x00, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x80,
        ]);
        let gt_expected: [u8; 16] = [0, 0xFF, 0xFF, 0, 0, 0, 0xFF, 0, 0, 0, 0, 0, 0xFF, 0, 0, 0];
        let (state, _) = run_mem(&[make(0, 8, 0, 1, 1, 0)], |state, _| state.v[1] = data_16);
        assert_eq!(state.v[0], u128::from_le_bytes(gt_expected));

        let ge_expected: [u8; 16] = [0xFF, 0xFF, 0xFF, 0, 0, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0];
        let (state, _) = run_mem(&[make(1, 8, 0, 1, 1, 0)], |state, _| state.v[1] = data_16);
        assert_eq!(state.v[0], u128::from_le_bytes(ge_expected));

        let lt_expected: [u8; 16] = [0, 0, 0, 0xFF, 0xFF, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0xFF];
        let (state, _) = run_mem(&[make(0, 10, 0, 1, 1, 0)], |state, _| state.v[1] = data_16);
        assert_eq!(state.v[0], u128::from_le_bytes(lt_expected));

        let le_expected: [u8; 16] = [0xFF, 0, 0, 0xFF, 0xFF, 0xFF, 0, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0, 0xFF, 0xFF, 0xFF];
        let (state, _) = run_mem(&[make(1, 9, 0, 1, 1, 0)], |state, _| state.v[1] = data_16);
        assert_eq!(state.v[0], u128::from_le_bytes(le_expected));

        // 32-bit and 64-bit lanes.
        let (state, _) = run_mem(&[make(0, 9, 2, 1, 1, 0)], |state, _| {
            state.v[1] = u128::from(0u32)
                | (u128::from(1u32) << 32)
                | (u128::from(0u32) << 64)
                | (u128::from(0x8000_0000u32) << 96);
        });
        assert_eq!(
            state.v[0],
            u128::from(0xFFFF_FFFFu32) | (u128::from(0xFFFF_FFFFu32) << 64)
        );

        let (state, _) = run_mem(&[make(1, 8, 3, 1, 1, 0)], |state, _| {
            state.v[1] = u128::from(0u64) | (u128::from(1u64 << 63) << 64);
        });
        assert_eq!(state.v[0], u128::from(u64::MAX));

        // Q=0 only reads the low half and zeroes the upper half.
        let (state, _) = run_mem(&[make(0, 9, 2, 0, 1, 0)], |state, _| {
            state.v[0] = u128::MAX;
            state.v[1] = u128::from(0u32) | (u128::from(5u32) << 32);
        });
        assert_eq!(state.v[0], u128::from(0xFFFF_FFFFu32));

        // ABS / NEG including minimum negative values wrapping.
        let (state, _) = run_mem(&[make(0, 11, 0, 1, 1, 0)], |state, _| {
            state.v[1] = u128::from_le_bytes([0x80, 0xFF, 0xFE, 0x7F, 0x01, 0x00, 0x80, 0xFF, 0, 0, 0, 0, 0, 0, 0, 0]);
        });
        assert_eq!(
            state.v[0],
            u128::from_le_bytes([0x80, 0x01, 0x02, 0x7F, 0x01, 0x00, 0x80, 0x01, 0, 0, 0, 0, 0, 0, 0, 0])
        );

        let (state, _) = run_mem(&[make(1, 11, 2, 1, 1, 0)], |state, _| {
            state.v[1] = u128::from(0u32)
                | (u128::from(1u32) << 32)
                | (u128::from(0x8000_0000u32) << 64)
                | (u128::from(0xFFFF_FFFFu32) << 96);
        });
        assert_eq!(
            state.v[0],
            u128::from(0u32)
                | (u128::from(0xFFFF_FFFFu32) << 32)
                | (u128::from(0x8000_0000u32) << 64)
                | (u128::from(1u32) << 96)
        );

        let (state, _) = run_mem(&[make(1, 11, 3, 1, 1, 0)], |state, _| {
            state.v[1] = u128::from(1u64) | (u128::from(1u64 << 63) << 64);
        });
        assert_eq!(
            state.v[0],
            u128::from(u64::MAX) | (u128::from(1u64 << 63) << 64)
        );

        let (state, _) = run_mem(&[make(0, 11, 0, 0, 1, 0)], |state, _| {
            state.v[0] = u128::MAX;
            state.v[1] = u128::from_le_bytes([0x80, 0, 0, 0, 0, 0, 0, 0, 0x55, 0x55, 0x55, 0x55, 0x55, 0x55, 0x55, 0x55]);
        });
        assert_eq!(state.v[0], u128::from(0x80u64));

        // Unimplemented or undefined encodings.
        assert_unsupported(make(0, 0, 0, 1, 1, 0));
        assert_unsupported(make(1, 10, 0, 1, 1, 0));
        assert_unsupported(make(0, 9, 3, 0, 1, 0));
        assert_unsupported(make(0, 12, 0, 1, 1, 0));
    }

    #[test]
    fn simd_two_register_misc_byte_bit_operations() {
        let low = [0x00u8, 0x01, 0x0f, 0xff, 0x80, 0x55, 0xaa, 0x03];
        let high = [0x12u8, 0x34, 0x56, 0x78, 0x9a, 0xbc, 0xde, 0xf0];
        let mut all = [0u8; 16];
        all[..8].copy_from_slice(&low);
        all[8..].copy_from_slice(&high);
        let operand = u128::from_le_bytes(all);
        let run = |word: u32| {
            let mut space = space_with(&[word]);
            space.map(0x8000, PAGE_SIZE, Permissions::READ_WRITE).unwrap();
            let mut state = CpuState::new(CODE, 0x8000);
            state.v[31] = operand;
            step(&mut state, &mut space).unwrap();
            state.v[31]
        };

        // Exact fault: cnt v31.8b, v31.8b.
        let cnt8 = u128::from_le_bytes([
            0, 1, 4, 8, 1, 4, 4, 2, 0, 0, 0, 0, 0, 0, 0, 0,
        ]);
        assert_eq!(run(0x0E20_5BFF), cnt8);
        let cnt16 = u128::from_le_bytes([
            0, 1, 4, 8, 1, 4, 4, 2, 2, 3, 4, 4, 4, 5, 6, 4,
        ]);
        assert_eq!(run(0x4E20_5BFF), cnt16);

        // mvn/not v31.8b / v31.16b, v31.8b / v31.16b.
        let not8 = u128::from_le_bytes([
            0xff, 0xfe, 0xf0, 0x00, 0x7f, 0xaa, 0x55, 0xfc, 0, 0, 0, 0, 0, 0, 0, 0,
        ]);
        assert_eq!(run(0x2E20_5BFF), not8);
        let not16 = u128::from_le_bytes([
            0xff, 0xfe, 0xf0, 0x00, 0x7f, 0xaa, 0x55, 0xfc, 0xed, 0xcb, 0xa9, 0x87,
            0x65, 0x43, 0x21, 0x0f,
        ]);
        assert_eq!(run(0x6E20_5BFF), not16);

        // rbit v31.8b / v31.16b, v31.8b / v31.16b.
        let rbit8 = u128::from_le_bytes([
            0x00, 0x80, 0xf0, 0xff, 0x01, 0xaa, 0x55, 0xc0, 0, 0, 0, 0, 0, 0, 0, 0,
        ]);
        assert_eq!(run(0x2E60_5BFF), rbit8);
        let rbit16 = u128::from_le_bytes([
            0x00, 0x80, 0xf0, 0xff, 0x01, 0xaa, 0x55, 0xc0, 0x48, 0x2c, 0x6a, 0x1e,
            0x59, 0x3d, 0x7b, 0x0f,
        ]);
        assert_eq!(run(0x6E60_5BFF), rbit16);

        assert_unsupported(0x0EA0_5BFF);
        assert_unsupported(0x0E60_5BFF);
    }

    #[test]
    fn simd_two_register_misc_pairwise_long_add() {
        let enc = |q: u32, u: u32, size: u32, opcode: u32, rn: u32, rd: u32| -> u32 {
            (q << 30)
                | (u << 29)
                | 0x0E00_0000
                | (size << 22)
                | (0x10 << 17)
                | (opcode << 12)
                | (2 << 10)
                | (rn << 5)
                | rd
        };

        // Exact fault: uaddlp v31.8h, v31.16b.
        assert_eq!(enc(1, 1, 0, 0x02, 31, 31), 0x6E20_2BFF);
        let bytes = [
            0xffu8, 0x01, 0x80, 0x80, 0x7f, 0x00, 0x00, 0x01, 0xfe, 0x02, 0x81, 0x7f, 0xaa,
            0x55, 0x34, 0xcc,
        ];
        let (state, _) = run_mem(&[0x6E20_2BFF], |state, _| {
            state.v[31] = u128::from_le_bytes(bytes);
        });
        assert_eq!(
            state.v[31],
            u128::from_le_bytes([
                0x00, 0x01, 0x00, 0x01, 0x7f, 0x00, 0x01, 0x00, 0x00, 0x01, 0x00, 0x01, 0xff,
                0x00, 0x00, 0x01,
            ])
        );

        // saddlp v31.8h, v31.16b — signed pairs, including -128 + -128.
        let signed = enc(1, 0, 0, 0x02, 31, 31);
        assert_eq!(signed, 0x4E20_2BFF);
        let (state, _) = run_mem(&[signed], |state, _| {
            state.v[31] = u128::from_le_bytes(bytes);
        });
        assert_eq!(
            state.v[31],
            u128::from_le_bytes([
                0x00, 0x00, 0x00, 0xff, 0x7f, 0x00, 0x01, 0x00, 0x00, 0x00, 0x00, 0x00, 0xff,
                0xff, 0x00, 0x00,
            ])
        );

        // All element sizes, signedness and vector widths.
        let source = u128::from_le_bytes([
            0x80, 0x7f, 0xff, 0x01, 0xfe, 0x02, 0x81, 0x00, 0x10, 0x20, 0x30, 0x40, 0x50, 0x60,
            0x70, 0xaa,
        ]);
        for size in 0..=2u32 {
            let src_bits = 8u32 << size;
            let dst_bits = src_bits * 2;
            let src_mask = (1u64 << src_bits) - 1;
            let dst_mask = if dst_bits == 64 {
                u128::from(u64::MAX)
            } else {
                (1u128 << dst_bits) - 1
            };
            for q in 0..=1u32 {
                for u in 0..=1u32 {
                    for opcode in [0x02u32, 0x06] {
                        let lanes = (if q == 1 { 128usize } else { 64 }) / dst_bits as usize;
                        let operand = if q == 1 {
                            source
                        } else {
                            u128::from(source as u64)
                        };
                        let old = u128::from_le_bytes([
                            0x01, 0x80, 0xff, 0x7f, 0x55, 0xaa, 0x34, 0xcc, 0x12, 0x34, 0x56,
                            0x78, 0x9a, 0xbc, 0xde, 0xf0,
                        ]);
                        let mut expected = 0u128;
                        for lane in 0..lanes {
                            let shift = lane * dst_bits as usize;
                            let a = ((operand >> shift) as u64) & src_mask;
                            let b = ((operand >> (shift + src_bits as usize)) as u64)
                                & src_mask;
                            let extend = |v: u64| -> i128 {
                                if u == 1 {
                                    i128::from(v)
                                } else if v & (1u64 << (src_bits - 1)) != 0 {
                                    i128::from((v | !src_mask) as i64)
                                } else {
                                    i128::from(v)
                                }
                            };
                            let mut value = extend(a) + extend(b);
                            if opcode == 0x06 {
                                value += i128::from((old >> shift) as u64)
                                    & dst_mask as i128;
                            }
                            expected |= ((value as u128) & dst_mask) << shift;
                        }
                        let word = enc(q, u, size, opcode, 1, 2);
                        let (state, _) = run_mem(&[word], |state, _| {
                            state.v[1] = operand;
                            state.v[2] = old;
                        });
                        assert_eq!(
                            state.v[2], expected,
                            "word {word:#010x} q={q} u={u} size={size} opcode={opcode:#x}"
                        );
                    }
                }
            }
        }

        // Accumulate wraps at the destination element width; no saturation.
        let sadalp = enc(1, 0, 0, 0x06, 1, 2);
        assert_eq!(sadalp, 0x4E20_6822);
        let (state, _) = run_mem(&[sadalp], |state, _| {
            state.v[1] = u128::from_le_bytes([
                0xff, 0xff, 0x01, 0x01, 0x80, 0x80, 0x7f, 0x7f, 0, 0, 0, 0, 0, 0, 0, 0,
            ]);
            state.v[2] = u128::from_le_bytes([
                0xff, 0x00, 0xff, 0x7f, 0x00, 0x80, 0xff, 0xff, 0, 0, 0, 0, 0, 0, 0, 0,
            ]);
        });
        assert_eq!(
            state.v[2],
            u128::from_le_bytes([
                0xfd, 0x00, 0x01, 0x80, 0x00, 0x7f, 0xfd, 0x00, 0, 0, 0, 0, 0, 0, 0, 0,
            ])
        );

        let uadalp = enc(1, 1, 0, 0x06, 1, 2);
        assert_eq!(uadalp, 0x6E20_6822);
        let (state, _) = run_mem(&[uadalp], |state, _| {
            state.v[1] = u128::from_le_bytes([
                0xff, 0xff, 0x01, 0x01, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
            ]);
            state.v[2] = u128::from_le_bytes([
                0xfe, 0xff, 0xff, 0xff, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
            ]);
        });
        assert_eq!(
            state.v[2],
            u128::from_le_bytes([
                0xfc, 0x01, 0x01, 0x00, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
            ])
        );

        // 64-bit destination vectors clear the upper half, including accumulate.
        let sadalp64 = enc(0, 0, 0, 0x06, 1, 2);
        let (state, _) = run_mem(&[sadalp64], |state, _| {
            state.v[1] = u128::from_le_bytes([1, 0, 2, 0, 3, 0, 4, 0, 5, 6, 7, 8, 9, 10, 11, 12]);
            state.v[2] = u128::MAX;
        });
        assert_eq!(state.v[2], u128::from(0x0003_0002_0001_0000u64));

        // Reserved/undefined encodings: size 3 and scalar forms.
        assert_unsupported(enc(0, 0, 3, 0x02, 1, 2));
        assert_unsupported(enc(1, 1, 3, 0x02, 1, 2));
        assert_unsupported(enc(0, 1, 3, 0x06, 1, 2));
        assert_unsupported(enc(1, 0, 3, 0x06, 1, 2));
        assert_unsupported(enc(1, 0, 3, 0x02, 1, 2) | (1 << 28));
        assert_unsupported(enc(1, 0, 0, 0x02, 1, 2) | (1 << 28));
        assert_unsupported(enc(1, 1, 3, 0x06, 1, 2) | (1 << 28));
        assert_unsupported(enc(1, 1, 0, 0x06, 1, 2) | (1 << 28));
    }

    #[test]
    fn simd_vector_indexed_element_mul() {
        let enc = |q: u32,
                   u: u32,
                   size: u32,
                   l: u32,
                   m: u32,
                   rm: u32,
                   opcode: u32,
                   h: u32,
                   rn: u32,
                   rd: u32|
         -> u32 {
            (q << 30)
                | (u << 29)
                | 0x0F00_0000
                | (size << 22)
                | (l << 21)
                | (m << 20)
                | (rm << 16)
                | (opcode << 12)
                | (h << 11)
                | (rn << 5)
                | rd
        };

        // Exact fault: mul v31.4s, v31.4s, v25.s[0].
        assert_eq!(enc(1, 0, 2, 0, 1, 9, 8, 0, 31, 31), 0x4F99_83FF);
        let (state, _) = run_mem(&[0x4F99_83FF], |state, _| {
            state.v[31] = u128::from(1u32)
                | (u128::from(2u32) << 32)
                | (u128::from(0x8000_0000u32) << 64)
                | (u128::from(0xFFFF_FFFFu32) << 96);
            state.v[25] = u128::from(3u32) | (u128::from(7u32) << 32);
        });
        assert_eq!(
            state.v[31],
            u128::from(3u32)
                | (u128::from(6u32) << 32)
                | (u128::from(0x8000_0000u32) << 64)
                | (u128::from(0xFFFF_FFFD_u32) << 96)
        );

        // Index selection for 32-bit elements uses H:L; M is Vm's high bit.
        let idx1 = enc(1, 0, 2, 1, 1, 9, 8, 0, 31, 30);
        let (state, _) = run_mem(&[idx1], |state, _| {
            state.v[31] = u128::from(5u32);
            state.v[25] = u128::from(7u32) | (u128::from(9u32) << 32);
        });
        assert_eq!(state.v[30], u128::from(45u32));
        let idx3 = enc(1, 0, 2, 1, 1, 9, 8, 1, 31, 30);
        let (state, _) = run_mem(&[idx3], |state, _| {
            state.v[31] = u128::from(5u32);
            state.v[25] = u128::from(7u32) | (u128::from(11u32) << 96);
        });
        assert_eq!(state.v[30], u128::from(55u32));

        // 64-bit forms clear the upper half of the destination register.
        let mul2s = enc(0, 0, 2, 0, 0, 4, 8, 0, 3, 2);
        let (state, _) = run_mem(&[mul2s], |state, _| {
            state.v[3] = u128::from(3u32)
                | (u128::from(4u32) << 32)
                | (u128::MAX << 64);
            state.v[4] = u128::from(5u32) | (u128::MAX << 32);
            state.v[2] = u128::MAX;
        });
        assert_eq!(state.v[2], u128::from(15u32) | (u128::from(20u32) << 32));

        // 16-bit indexed form: index = H:L:M, Vm comes from the 4-bit Rm field.
        let mul4h = enc(0, 0, 1, 0, 0, 7, 8, 0, 1, 2);
        let (state, _) = run_mem(&[mul4h], |state, _| {
            state.v[1] = u128::from(2u16)
                | (u128::from(0x8000u16) << 16)
                | (u128::from(0xFFFFu16) << 32)
                | (u128::from(4u16) << 48);
            state.v[7] = u128::from(3u16);
            state.v[2] = u128::MAX;
        });
        assert_eq!(state.v[2], u128::from(0x000C_FFFD_8000_0006u64));

        let index6 = enc(0, 0, 1, 1, 0, 7, 8, 1, 1, 2);
        let (state, _) = run_mem(&[index6], |state, _| {
            state.v[1] = u128::from(1u16)
                | (u128::from(2u16) << 16)
                | (u128::from(3u16) << 32)
                | (u128::from(4u16) << 48);
            state.v[7] = u128::from(5u16) << 96;
            state.v[2] = u128::MAX;
        });
        assert_eq!(state.v[2], u128::from(0x0014_000F_000A_0005u64));

        let index7 = enc(0, 0, 1, 1, 1, 7, 8, 1, 1, 2);
        let (state, _) = run_mem(&[index7], |state, _| {
            state.v[1] = u128::from(1u16)
                | (u128::from(2u16) << 16)
                | (u128::from(3u16) << 32)
                | (u128::from(4u16) << 48);
            state.v[7] = u128::from(2u16) << 112;
            state.v[2] = u128::MAX;
        });
        assert_eq!(state.v[2], u128::from(0x0008_0006_0004_0002u64));

        // Invalid/unsupported encodings.
        assert_unsupported(enc(1, 0, 0, 0, 0, 1, 8, 0, 2, 3));
        assert_unsupported(enc(1, 0, 3, 0, 0, 1, 8, 0, 2, 3));
        assert_unsupported(enc(1, 0, 2, 0, 0, 1, 0, 0, 2, 3));
        assert_unsupported(enc(1, 1, 2, 0, 0, 1, 8, 0, 2, 3));
    }

    #[test]
    fn simd_across_lanes_integer_reductions() {
        let enc = |q: u32, u: u32, size: u32, op: u32, rn: u32, rd: u32| -> u32 {
            (q << 30)
                | (u << 29)
                | (0x0E << 24)
                | (size << 22)
                | (0x18 << 17)
                | (op << 12)
                | (0x2 << 10)
                | (rn << 5)
                | rd
        };
        // Exact fault: addv b31, v31.8b.
        assert_eq!(enc(0, 0, 0, 0x1B, 31, 31), 0x0E31_BBFF);
        let (state, _) = run_mem(&[0x0E31_BBFF], |state, _| {
            state.v[31] =
                u128::from_le_bytes([1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16]);
        });
        assert_eq!(state.v[31], 36);

        let base = u128::from_le_bytes([
            0x80, 0x7f, 0xff, 0x01, 0xfe, 0x02, 0x81, 0x00, 0x10, 0x20, 0x30, 0x40, 0x50, 0x60,
            0x70, 0xaa,
        ]);
        for size in 0..=2u32 {
            for q in 0..=1u32 {
                if size == 2 && q == 0 {
                    continue;
                }
                let operand = if q == 1 {
                    base
                } else {
                    u128::from(base as u64)
                };
                let lane_bits = 8u32 << size;
                let lane_mask = if lane_bits == 64 {
                    u64::MAX
                } else {
                    (1u64 << lane_bits) - 1
                };
                let lanes = (if q == 1 { 128 } else { 64 }) / lane_bits as usize;
                let extract = |index: usize| -> u64 {
                    ((operand >> (index * lane_bits as usize)) as u64) & lane_mask
                };
                let signed = |raw: u64| -> i128 {
                    let shift = 64 - lane_bits;
                    ((raw << shift) as i64 >> shift) as i128
                };
                let wide_bits = lane_bits * 2;
                let wide_mask = if wide_bits == 64 {
                    u64::MAX
                } else {
                    (1u64 << wide_bits) - 1
                };

                let mut sum = 0u64;
                let mut unsigned_long = 0u64;
                let mut signed_long = 0i128;
                for lane in 0..lanes {
                    let raw = extract(lane);
                    sum = sum.wrapping_add(raw) & lane_mask;
                    unsigned_long = unsigned_long.wrapping_add(raw) & wide_mask;
                    signed_long += signed(raw);
                }
                let mut signed_max = extract(0);
                let mut signed_min = signed_max;
                let mut unsigned_max = signed_max;
                let mut unsigned_min = signed_max;
                for lane in 1..lanes {
                    let raw = extract(lane);
                    if signed(raw) > signed(signed_max) {
                        signed_max = raw;
                    }
                    if signed(raw) < signed(signed_min) {
                        signed_min = raw;
                    }
                    unsigned_max = unsigned_max.max(raw);
                    unsigned_min = unsigned_min.min(raw);
                }

                let check = |u: u32, op: u32, expected: u64| {
                    let word = enc(q, u, size, op, 1, 2);
                    let (state, _) = run_mem(&[word], |state, _| {
                        state.v[1] = operand;
                        state.v[2] = u128::MAX;
                    });
                    assert_eq!(state.v[2], u128::from(expected), "word {word:#010x}");
                };
                check(0, 0x1B, sum);
                check(0, 0x03, (signed_long as u64) & wide_mask);
                check(1, 0x03, unsigned_long);
                check(0, 0x0A, signed_max);
                check(1, 0x0A, unsigned_max);
                check(0, 0x1A, signed_min);
                check(1, 0x1A, unsigned_min);
            }
        }

        assert_unsupported(enc(0, 0, 3, 0x1B, 1, 2));
        assert_unsupported(enc(1, 0, 3, 0x1B, 1, 2));
        assert_unsupported(enc(0, 0, 2, 0x1B, 1, 2));
        assert_unsupported(enc(0, 0, 2, 0x03, 1, 2));
        assert_unsupported(enc(0, 1, 0, 0x1B, 1, 2));
        assert_unsupported(enc(0, 0, 0, 0x1C, 1, 2));
    }

    #[test]
    fn simd_two_register_misc_reverse_family() {
        let enc = |q: u32, u: u32, size: u32, opcode: u32, rn: u32, rd: u32| -> u32 {
            (q << 30)
                | (u << 29)
                | 0x0E20_0800
                | (size << 22)
                | (opcode << 12)
                | (rn << 5)
                | rd
        };
        assert_eq!(enc(0, 0, 2, 0, 31, 31), 0x0EA0_0BFF);

        // Exact fault: rev64 v31.2s, v31.2s.
        let (state, _) = run_mem(&[0x0EA0_0BFF], |state, _| {
            state.v[31] = u128::from(0x1122_3344_5566_7788u64)
                | (u128::from(0x99AA_BBCC_DDEE_FF00u64) << 64);
        });
        assert_eq!(state.v[31], u128::from(0x5566_7788_1122_3344u64));

        let check = |word: u32, input: [u8; 16], expected: [u8; 16]| {
            let (state, _) = run_mem(&[word], |state, _| {
                state.v[1] = u128::from_le_bytes(input);
                state.v[2] = u128::MAX;
            });
            assert_eq!(
                state.v[2],
                u128::from_le_bytes(expected),
                "word {word:#010x}"
            );
        };
        let input = [
            0u8, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15,
        ];
        let low64 = |mut bytes: [u8; 16]| -> [u8; 16] {
            bytes[8..].fill(0);
            bytes
        };

        // REV16: swap bytes within each 16-bit halfword.
        check(enc(0, 0, 0, 1, 1, 2), input, low64([1, 0, 3, 2, 5, 4, 7, 6, 9, 8, 11, 10, 13, 12, 15, 14]));
        check(enc(1, 0, 0, 1, 1, 2), input, [1, 0, 3, 2, 5, 4, 7, 6, 9, 8, 11, 10, 13, 12, 15, 14]);

        // REV32: reverse elements within each 32-bit word.
        check(enc(0, 1, 0, 0, 1, 2), input, low64([3, 2, 1, 0, 7, 6, 5, 4, 11, 10, 9, 8, 15, 14, 13, 12]));
        check(enc(1, 1, 0, 0, 1, 2), input, [3, 2, 1, 0, 7, 6, 5, 4, 11, 10, 9, 8, 15, 14, 13, 12]);
        check(enc(0, 1, 1, 0, 1, 2), input, low64([2, 3, 0, 1, 6, 7, 4, 5, 10, 11, 8, 9, 14, 15, 12, 13]));
        check(enc(1, 1, 1, 0, 1, 2), input, [2, 3, 0, 1, 6, 7, 4, 5, 10, 11, 8, 9, 14, 15, 12, 13]);

        // REV64: reverse elements within each 64-bit doubleword.
        check(enc(0, 0, 0, 0, 1, 2), input, low64([7, 6, 5, 4, 3, 2, 1, 0, 15, 14, 13, 12, 11, 10, 9, 8]));
        check(enc(0, 0, 1, 0, 1, 2), input, low64([6, 7, 4, 5, 2, 3, 0, 1, 14, 15, 12, 13, 10, 11, 8, 9]));
        check(enc(1, 0, 1, 0, 1, 2), input, [6, 7, 4, 5, 2, 3, 0, 1, 14, 15, 12, 13, 10, 11, 8, 9]);
        check(enc(0, 0, 2, 0, 1, 2), input, low64([4, 5, 6, 7, 0, 1, 2, 3, 12, 13, 14, 15, 8, 9, 10, 11]));
        check(enc(1, 0, 2, 0, 1, 2), input, [4, 5, 6, 7, 0, 1, 2, 3, 12, 13, 14, 15, 8, 9, 10, 11]);

        assert_unsupported(enc(1, 0, 0, 0, 1, 2)); // 16B REV64 stays with existing test
        assert_unsupported(enc(0, 0, 1, 1, 1, 2)); // REV16 size != 0
        assert_unsupported(enc(1, 0, 1, 1, 1, 2));
        assert_unsupported(enc(0, 1, 2, 0, 1, 2)); // REV32 size > H
        assert_unsupported(enc(0, 0, 3, 0, 1, 2)); // REV64 size = D
        assert_unsupported(enc(1, 1, 0, 1, 1, 2)); // undefined U/opcode
    }

    #[test]
    fn simd_narrow_extract_xtn_sqxtn_uqxtn_sqxtun() {
        let enc = |q: bool, u: bool, size: u32, opcode: u32, rn: u32, rd: u32| -> u32 {
            0x0E20_0800
                | ((q as u32) << 30)
                | ((u as u32) << 29)
                | (size << 22)
                | (opcode << 12)
                | (rn << 5)
                | rd
        };
        assert_eq!(enc(false, false, 2, 0x12, 31, 31), 0x0EA1_2BFF);

        // Exact fault: xtn v31.2s, v31.2d truncates each 64-bit lane.
        let (state, _) = run_mem(&[0x0EA1_2BFF], |state, _| {
            state.v[31] = u128::from(0x1234_5678_9ABC_DEF0u64)
                | (u128::from(0x0000_0001_FFFF_FFFFu64) << 64);
        });
        assert_eq!(
            state.v[31],
            u128::from(0x9ABC_DEF0u32) | (u128::from(0xFFFF_FFFFu32) << 32)
        );

        // 8-bit and 16-bit extracts, including zeroing the high half with Q=0.
        let (state, _) = run_mem(&[enc(false, false, 0, 0x12, 1, 2)], |state, _| {
            state.v[1] = 0xFFEE_DDCC_BBAA_9988_7766_5544_3322_1100u128;
            state.v[2] = u128::MAX;
        });
        assert_eq!(state.v[2], 0xEECC_AA88_6644_2200u64 as u128);

        let (state, _) = run_mem(&[enc(false, false, 1, 0x12, 1, 2)], |state, _| {
            state.v[1] = u128::from(0x0000_FFFF_0000_8000u64)
                | (u128::from(0x1111_2222_3333_4444u64) << 64);
        });
        assert_eq!(
            state.v[2],
            u128::from(0x8000u16)
                | (u128::from(0xFFFFu16) << 16)
                | (u128::from(0x4444u16) << 32)
                | (u128::from(0x2222u16) << 48)
        );

        // XTN2 Q=1 writes the upper half and preserves the lower half.
        let (state, _) = run_mem(&[enc(true, false, 0, 0x12, 1, 2)], |state, _| {
            state.v[1] = u128::from(0x8001_7FFF_00FF_1234u64)
                | (u128::from(0x0102_0304_0506_0708u64) << 64);
            state.v[2] = u128::from(0xDEAD_BEEF_CAFE_BABEu64)
                | (u128::from(0x5555_5555_5555_5555u64) << 64);
        });
        let expected = u128::from(0xDEAD_BEEF_CAFE_BABEu64)
            | (u128::from(u64::from_le_bytes([
                0x34, 0xFF, 0xFF, 0x01, 0x08, 0x06, 0x04, 0x02,
            ])) << 64);
        assert_eq!(state.v[2], expected);

        // SQXTN: signed saturating narrow from 16-bit to 8-bit lanes.
        let (state, _) = run_mem(&[enc(false, false, 0, 0x14, 1, 2)], |state, _| {
            let lanes: [i16; 8] = [127, 128, 32767, -1, -2, -128, -129, -32768];
            let mut raw = 0u128;
            for (i, lane) in lanes.iter().enumerate() {
                raw |= u128::from(*lane as u16) << (i * 16);
            }
            state.v[1] = raw;
        });
        let expected_bytes: [u8; 16] = [
            127, 127, 127, 0xFF, 0xFE, 0x80, 0x80, 0x80, 0, 0, 0, 0, 0, 0, 0, 0,
        ];
        assert_eq!(state.v[2], u128::from_le_bytes(expected_bytes));

        // UQXTN: unsigned input saturated to the unsigned destination range.
        let (state, _) = run_mem(&[enc(false, true, 1, 0x14, 1, 2)], |state, _| {
            state.v[1] = u128::from(0u32)
                | (u128::from(0xFFFF_FFFFu32) << 32)
                | (u128::from(0x0000_10000u32) << 64)
                | (u128::from(0x1234u32) << 96);
        });
        assert_eq!(
            state.v[2],
            u128::from(0u16)
                | (u128::from(0xFFFFu16) << 16)
                | (u128::from(0xFFFFu16) << 32)
                | (u128::from(0x1234u16) << 48)
        );

        // SQXTUN: signed input saturated to the unsigned destination range.
        let (state, _) = run_mem(&[enc(false, true, 0, 0x12, 1, 2)], |state, _| {
            let lanes: [i16; 8] = [-5, 0, 255, 256, 127, -32768, 32767, 42];
            let mut raw = 0u128;
            for (i, lane) in lanes.iter().enumerate() {
                raw |= u128::from(*lane as u16) << (i * 16);
            }
            state.v[1] = raw;
        });
        assert_eq!(
            state.v[2],
            u128::from_le_bytes([0, 0, 255, 255, 127, 0, 255, 42, 0, 0, 0, 0, 0, 0, 0, 0])
        );

        // 64-bit source lanes and SQXTN2 / UQXTN2 / SQXTUN2 upper-half writes.
        let (state, _) = run_mem(&[enc(true, false, 2, 0x14, 1, 2)], |state, _| {
            state.v[1] = u128::from((-1i64) as u64)
                | (u128::from(0x1_0000_0000u64) << 64);
            state.v[2] = u128::from(0xAAAA_BBBB_CCCC_DDDDu64)
                | (u128::from(0x1111_1111_1111_1111u64) << 64);
        });
        assert_eq!(
            state.v[2],
            u128::from(0xAAAA_BBBB_CCCC_DDDDu64)
                | (u128::from(0xFFFF_FFFFu32) << 64)
                | (u128::from(0x7FFF_FFFFu32) << 96)
        );

        let (state, _) = run_mem(&[enc(true, true, 2, 0x14, 1, 2)], |state, _| {
            state.v[1] = u128::from(u64::MAX) | (u128::from(u64::MAX) << 64);
            state.v[2] = u128::from(1u64) | (u128::from(7u64) << 64);
        });
        assert_eq!(
            state.v[2],
            u128::from(1u64)
                | (u128::from(0xFFFF_FFFFu32) << 64)
                | (u128::from(0xFFFF_FFFFu32) << 96)
        );

        let (state, _) = run_mem(&[enc(true, true, 2, 0x12, 1, 2)], |state, _| {
            state.v[1] = u128::from((-1i64) as u64)
                | (u128::from(0x1_0000_0000u64) << 64);
            state.v[2] = u128::from(3u64) | (u128::from(0u64) << 32);
        });
        assert_eq!(
            state.v[2],
            u128::from(3u64) | (u128::from(0xFFFF_FFFFu32) << 96)
        );

        // Reserved/undefined encodings.
        assert_unsupported(enc(true, false, 3, 0x12, 1, 2)); // size 11
        assert_unsupported(enc(false, true, 3, 0x14, 1, 2)); // size 11
        assert_unsupported(enc(true, false, 3, 0x14, 1, 2)); // size 11
        // Scalar narrow encodings do not exist.
        let scalar = |u: u32, opcode: u32| -> u32 {
            0x5E20_0800
                | (u << 29)
                | (3 << 22)
                | (opcode << 12)
                | (1 << 5)
                | 2
        };
        assert_unsupported(scalar(0, 0x12));
        assert_unsupported(scalar(0, 0x14));
    }

    #[test]
    fn simd_three_same_scalar_add_sub_cmtst_cmeq() {
        let enc = |u: bool, opcode: u32, size: u32, rm: u32, rn: u32, rd: u32| -> u32 {
            0x5E00_0000
                | ((u as u32) << 29)
                | (size << 22)
                | (1 << 21)
                | (rm << 16)
                | (opcode << 11)
                | (1 << 10)
                | (rn << 5)
                | rd
        };
        assert_eq!(enc(true, 0x10, 3, 31, 24, 24), 0x7EFF_8718);

        // Exact fault: sub d24, d24, d31 (scalar, upper half cleared).
        let (state, _) = run_mem(&[0x7EFF_8718], |state, _| {
            state.v[24] = u128::from(5u64) | (0xDEADu128 << 64);
            state.v[31] = u128::from(2u64) | (0xBEEFu128 << 64);
        });
        assert_eq!(state.v[24], 3);

        let (state, _) = run_mem(&[0x7EFF_8718], |state, _| {
            state.v[24] = 0x1234u128 << 64;
            state.v[31] = u128::from(1u64) | (0xBEEFu128 << 64);
        });
        assert_eq!(state.v[24], u128::from(u64::MAX));

        // Scalar add with wrapping and high source halves ignored.
        let add = enc(false, 0x10, 3, 31, 30, 29);
        let (state, _) = run_mem(&[add], |state, _| {
            state.v[30] = u128::from(u64::MAX) | (1u128 << 100);
            state.v[31] = u128::from(1u64) | (1u128 << 80);
        });
        assert_eq!(state.v[29], 0);

        let add_simple = enc(false, 0x10, 3, 1, 2, 3);
        assert_eq!(add_simple, 0x5EE1_8443);
        let (state, _) = run_mem(&[add_simple], |state, _| {
            state.v[1] = u128::from(0x2222_2222_2222_2222u64) | (1u128 << 100);
            state.v[2] = u128::from(0x1111_1111_1111_1111u64) | (1u128 << 90);
        });
        assert_eq!(state.v[3], 0x3333_3333_3333_3333u128);

        // Scalar CMTST: intersection zero -> 0, nonzero -> all ones.
        let cmtst = enc(false, 0x11, 3, 31, 30, 29);
        assert_eq!(cmtst, 0x5EFF_8FDD);
        let (state, _) = run_mem(&[cmtst], |state, _| {
            state.v[30] = u128::from(0xF0F0_0000_0000_0000u64) | (1u128 << 64);
            state.v[31] = u128::from(0x0F0F_0000_0000_0000u64) | (1u128 << 80);
        });
        assert_eq!(state.v[29], 0);
        let (state, _) = run_mem(&[cmtst], |state, _| {
            state.v[30] = u128::from(0xFF00_0000_0000_0000u64);
            state.v[31] = u128::from(0x0100_0000_0000_0000u64);
        });
        assert_eq!(state.v[29], u128::from(u64::MAX));

        // Scalar CMEQ: equal -> all ones, unequal -> 0, upper half cleared.
        let cmeq = enc(true, 0x11, 3, 31, 30, 29);
        assert_eq!(cmeq, 0x7EFF_8FDD);
        let (state, _) = run_mem(&[cmeq], |state, _| {
            state.v[30] = u128::from(0x0123_4567_89AB_CDEFu64) | (1u128 << 64);
            state.v[31] = u128::from(0x0123_4567_89AB_CDEFu64) | (2u128 << 64);
        });
        assert_eq!(state.v[29], u128::from(u64::MAX));
        let (state, _) = run_mem(&[cmeq], |state, _| {
            state.v[30] = u128::from(u64::MAX);
            state.v[31] = u128::from(u64::MAX - 1);
        });
        assert_eq!(state.v[29], 0);

        assert_unsupported(enc(true, 0x10, 2, 31, 24, 24)); // scalar size != 3
        assert_unsupported(enc(false, 3, 3, 31, 24, 24)); // logical has no scalar class
        assert_unsupported(enc(false, 20, 3, 31, 24, 24)); // pairwise has no scalar class
        assert_unsupported(enc(false, 0x10, 3, 31, 24, 24) & !(1 << 30)); // scalar q must be 1
    }

    #[test]
    fn simd_three_same_pairwise_max_min_add() {
        // umaxp v31.4s, v31.4s, v31.4s — the fifth word Nix executes.
        let (state, _) = run(&[0x6EBF_A7FF]);
        assert_eq!(state.v[31], 0);

        let make = |u: u32, op: u32, size: u32, q: u32, rn: u32, rm: u32, rd: u32| -> u32 {
            (q << 30) | (u << 29) | 0x0E20_0400 | (size << 22) | (rm << 16) | (op << 11) | (rn << 5) | rd
        };
        let a_bytes = u128::from_le_bytes([0x80, 0x01, 0x02, 0xFF, 0x10, 0x20, 0x30, 0x40, 0, 0, 0, 0, 0, 0, 0, 0]);
        let b_bytes = u128::from_le_bytes([0x7F, 0x70, 0x60, 0x50, 0x40, 0x30, 0x20, 0x10, 0, 0, 0, 0, 0, 0, 0, 0]);

        let (state, _) = run_mem(&[make(0, 20, 0, 1, 1, 2, 0)], |state, _| {
            state.v[1] = a_bytes;
            state.v[2] = b_bytes;
        });
        assert_eq!(
            state.v[0],
            u128::from_le_bytes([0x01, 0x02, 0x20, 0x40, 0, 0, 0, 0, 0x7F, 0x60, 0x40, 0x20, 0, 0, 0, 0])
        );

        let (state, _) = run_mem(&[make(1, 20, 0, 1, 1, 2, 0)], |state, _| {
            state.v[1] = a_bytes;
            state.v[2] = b_bytes;
        });
        assert_eq!(
            state.v[0],
            u128::from_le_bytes([0x80, 0xFF, 0x20, 0x40, 0, 0, 0, 0, 0x7F, 0x60, 0x40, 0x20, 0, 0, 0, 0])
        );

        let (state, _) = run_mem(&[make(0, 21, 0, 1, 1, 2, 0)], |state, _| {
            state.v[1] = a_bytes;
            state.v[2] = b_bytes;
        });
        assert_eq!(
            state.v[0],
            u128::from_le_bytes([0x80, 0xFF, 0x10, 0x30, 0, 0, 0, 0, 0x70, 0x50, 0x30, 0x10, 0, 0, 0, 0])
        );

        let (state, _) = run_mem(&[make(1, 21, 0, 1, 1, 2, 0)], |state, _| {
            state.v[1] = a_bytes;
            state.v[2] = b_bytes;
        });
        assert_eq!(
            state.v[0],
            u128::from_le_bytes([0x01, 0x02, 0x10, 0x30, 0, 0, 0, 0, 0x70, 0x50, 0x30, 0x10, 0, 0, 0, 0])
        );

        let (state, _) = run_mem(&[make(0, 23, 2, 1, 1, 2, 0)], |state, _| {
            state.v[1] = u128::from(0xFFFF_FFFFu32)
                | (u128::from(1u32) << 32)
                | (u128::from(2u32) << 64)
                | (u128::from(3u32) << 96);
            state.v[2] = u128::from(4u32)
                | (u128::from(5u32) << 32)
                | (u128::from(6u32) << 64)
                | (u128::from(7u32) << 96);
        });
        assert_eq!(
            state.v[0],
            u128::from(0u32)
                | (u128::from(5u32) << 32)
                | (u128::from(9u32) << 64)
                | (u128::from(13u32) << 96)
        );

        let (state, _) = run_mem(&[make(0, 23, 3, 1, 1, 2, 0)], |state, _| {
            state.v[1] = u128::from(1u64) | (u128::from(2u64) << 64);
            state.v[2] = u128::from(3u64) | (u128::from(4u64) << 64);
        });
        assert_eq!(
            state.v[0],
            u128::from(3u64) | (u128::from(7u64) << 64)
        );

        let (state, _) = run_mem(&[make(1, 20, 0, 0, 1, 2, 0)], |state, _| {
            state.v[0] = u128::MAX;
            state.v[1] = u128::from_le_bytes([1, 2, 3, 4, 5, 6, 7, 8, 0xAA, 0xAA, 0xAA, 0xAA, 0xAA, 0xAA, 0xAA, 0xAA]);
            state.v[2] = u128::from_le_bytes([9, 10, 11, 12, 13, 14, 15, 16, 0, 0, 0, 0, 0, 0, 0, 0]);
        });
        assert_eq!(
            state.v[0],
            u128::from_le_bytes([2, 4, 6, 8, 10, 12, 14, 16, 0, 0, 0, 0, 0, 0, 0, 0])
        );

        assert_unsupported(make(1, 23, 0, 1, 1, 2, 0));
        assert_unsupported(make(0, 24, 0, 1, 1, 2, 0));
        assert_unsupported(make(0, 20, 3, 0, 1, 2, 0));
    }

    #[test]
    fn simd_three_same_mul() {
        let make = |q: u32, u: u32, op: u32, size: u32, rn: u32, rm: u32, rd: u32| -> u32 {
            (q << 30)
                | (u << 29)
                | 0x0E20_0400
                | (size << 22)
                | (rm << 16)
                | (op << 11)
                | (rn << 5)
                | rd
        };

        // Exact fault: mul v31.2s, v31.2s, v28.2s.
        assert_eq!(make(0, 0, 0x13, 2, 31, 28, 31), 0x0EBC_9FFF);
        let (state, _) = run_mem(&[0x0EBC_9FFF], |state, _| {
            state.v[31] = u128::from(0x8000_0000u32) | (u128::from(0xFFFF_FFFFu32) << 32);
            state.v[28] = u128::from(3u32) | (u128::from(2u32) << 32);
        });
        assert_eq!(
            state.v[31],
            u128::from(0x8000_0000u32) | (u128::from(0xFFFF_FFFEu32) << 32)
        );

        // 8-bit, 16-bit and 64-bit elements, 64- and 128-bit vectors.
        let (state, _) = run_mem(&[make(1, 0, 0x13, 0, 1, 2, 3)], |state, _| {
            state.v[1] = u128::from_le_bytes([
                0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15,
            ]);
            state.v[2] = u128::from_le_bytes([
                15, 14, 13, 12, 11, 10, 9, 8, 7, 6, 5, 4, 3, 2, 1, 0,
            ]);
        });
        assert_eq!(
            state.v[3],
            u128::from_le_bytes([0, 14, 26, 36, 44, 50, 54, 56, 56, 54, 50, 44, 36, 26, 14, 0])
        );

        let (state, _) = run_mem(&[make(0, 0, 0x13, 1, 1, 2, 3)], |state, _| {
            state.v[1] = u128::from(0x8001u16)
                | (u128::from(3u16) << 16)
                | (u128::from(0x1111u16) << 32)
                | (u128::from(0x2222u16) << 48)
                | (u128::MAX << 64);
            state.v[2] = u128::from(2u16)
                | (u128::from(4u16) << 16)
                | (u128::from(5u16) << 32)
                | (u128::from(7u16) << 48);
            state.v[3] = u128::MAX;
        });
        assert_eq!(
            state.v[3],
            u128::from(0x0002u16)
                | (u128::from(12u16) << 16)
                | (u128::from(0x5555u16) << 32)
                | (u128::from(0xEEEEu16) << 48)
        );

        let (state, _) = run_mem(&[make(1, 0, 0x13, 3, 1, 2, 3)], |state, _| {
            state.v[1] = u128::from(0x8000_0000_0000_0001u64)
                | (u128::from(7u64) << 64);
            state.v[2] = u128::from(2u64) | (u128::from(3u64) << 64);
        });
        assert_eq!(
            state.v[3],
            u128::from(2u64) | (u128::from(21u64) << 64)
        );

        // Reserved/undefined encodings.
        assert_unsupported(make(1, 1, 0x13, 2, 1, 2, 3));
        assert_unsupported(make(0, 0, 0x13, 3, 1, 2, 3) & !(1 << 30));
        let scalar =
            0x5E00_0000 | (3 << 22) | (1 << 21) | (0x13 << 11) | (1 << 10) | (1 << 5) | 2;
        assert_unsupported(scalar); // scalar form has no MUL encoding
    }

    #[test]
    fn simd_scalar_pairwise_addp() {
        let enc = |u: u32, o1: u32, sz: u32, op: u32, rn: u32, rd: u32| -> u32 {
            0x5E00_0000
                | (u << 29)
                | (o1 << 23)
                | (sz << 22)
                | 0x0030_0000
                | (op << 12)
                | 0x800
                | (rn << 5)
                | rd
        };
        // Exact fault: addp d31, v24.2d.
        assert_eq!(enc(0, 1, 1, 0x1B, 24, 31), 0x5EF1_BB1F);
        let (state, _) = run_mem(&[0x5EF1_BB1F], |state, _| {
            state.v[24] = u128::from(5u64) | (u128::from(2u64) << 64);
            state.v[31] = u128::MAX;
        });
        assert_eq!(state.v[31], 7);

        let addp = enc(0, 1, 1, 0x1B, 1, 2);
        let (state, _) = run_mem(&[addp], |state, _| {
            state.v[1] = u128::from(u64::MAX - 1) | (u128::from(5u64) << 64);
            state.v[2] = u128::MAX;
        });
        assert_eq!(state.v[2], 3);

        assert_unsupported(enc(0, 0, 1, 0x1B, 1, 2));
        assert_unsupported(enc(0, 1, 0, 0x1B, 1, 2));
        assert_unsupported(enc(0, 1, 1, 0x1C, 1, 2));
        assert_unsupported(enc(0, 1, 0, 0x1B, 1, 2));
    }

    #[test]
    fn simd_scalar_pairwise_fp_encodings() {
        let enc = |u: u32, o1: u32, sz: u32, op: u32, rn: u32, rd: u32| -> u32 {
            0x5E00_0000
                | (u << 29)
                | (o1 << 23)
                | (sz << 22)
                | 0x0030_0000
                | (op << 12)
                | 0x800
                | (rn << 5)
                | rd
        };
        let pack = |width: u32, a: u64, b: u64| -> u128 {
            match width {
                16 => u128::from(a & 0xFFFF) | (u128::from(b & 0xFFFF) << 16),
                32 => u128::from(a & 0xFFFF_FFFF) | (u128::from(b & 0xFFFF_FFFF) << 32),
                64 => u128::from(a) | (u128::from(b) << 64),
                _ => panic!("bad width"),
            }
        };
        let check = |word: u32, width: u32, a: u64, b: u64, expected: u64| {
            let (state, _) = run_mem(&[word], |state, _| {
                state.v[1] = pack(width, a, b);
                state.v[2] = u128::MAX;
            });
            assert_eq!(state.v[2], u128::from(expected), "word {word:#010x}");
        };

        // Half-precision encodings.
        let faddp_h = enc(0, 0, 0, 0x0D, 1, 2);
        assert_eq!(faddp_h, 0x5E30_D822);
        check(faddp_h, 16, 0x3E00, 0x4080, 0x4380);
        let fmaxnmp_h = enc(0, 0, 0, 0x0C, 1, 2);
        assert_eq!(fmaxnmp_h, 0x5E30_C822);
        check(fmaxnmp_h, 16, 0x7E00, 0xC000, 0xC000);
        check(fmaxnmp_h, 16, 0x7E00, 0x7E01, 0x7E00);
        check(fmaxnmp_h, 16, 0x8000, 0x0000, 0x0000);
        let fmaxp_h = enc(0, 0, 0, 0x0F, 1, 2);
        assert_eq!(fmaxp_h, 0x5E30_F822);
        check(fmaxp_h, 16, 0x3C00, 0xBC00, 0x3C00);
        check(fmaxp_h, 16, 0x7E00, 0x3C00, 0x7E00);
        check(fmaxp_h, 16, 0x8000, 0x0000, 0x0000);
        let fminnmp_h = enc(0, 1, 0, 0x0C, 1, 2);
        assert_eq!(fminnmp_h, 0x5EB0_C822);
        check(fminnmp_h, 16, 0x3C00, 0xBC00, 0xBC00);
        check(fminnmp_h, 16, 0x7E00, 0x4000, 0x4000);
        let fminp_h = enc(0, 1, 0, 0x0F, 1, 2);
        assert_eq!(fminp_h, 0x5EB0_F822);
        check(fminp_h, 16, 0x3C00, 0x4000, 0x3C00);
        check(fminp_h, 16, 0x7E00, 0x3C00, 0x7E00);
        check(fminp_h, 16, 0x0000, 0x8000, 0x8000);

        // Single-precision encodings.
        let faddp_s = enc(1, 0, 0, 0x0D, 1, 2);
        assert_eq!(faddp_s, 0x7E30_D822);
        check(faddp_s, 32, 0x3FC0_0000, 0x4010_0000, 0x4070_0000);
        let fmaxnmp_s = enc(1, 0, 0, 0x0C, 1, 2);
        assert_eq!(fmaxnmp_s, 0x7E30_C822);
        check(fmaxnmp_s, 32, 0x7FC0_0000, 0x3F80_0000, 0x3F80_0000);
        let fmaxp_s = enc(1, 0, 0, 0x0F, 1, 2);
        assert_eq!(fmaxp_s, 0x7E30_F822);
        check(fmaxp_s, 32, 0x7FC0_0000, 0x3F80_0000, 0x7FC0_0000);
        let fminnmp_s = enc(1, 1, 0, 0x0C, 1, 2);
        assert_eq!(fminnmp_s, 0x7EB0_C822);
        check(fminnmp_s, 32, 0x3F80_0000, 0x4000_0000, 0x3F80_0000);
        let fminp_s = enc(1, 1, 0, 0x0F, 1, 2);
        assert_eq!(fminp_s, 0x7EB0_F822);
        check(fminp_s, 32, 0x3F80_0000, 0x4000_0000, 0x3F80_0000);
        check(fminp_s, 32, 0x7FC0_0000, 0x3F80_0000, 0x7FC0_0000);

        // Double-precision encodings.
        let faddp_d = enc(1, 0, 1, 0x0D, 1, 2);
        assert_eq!(faddp_d, 0x7E70_D822);
        check(
            faddp_d,
            64,
            0x3FF8_0000_0000_0000,
            0x4002_0000_0000_0000,
            0x400E_0000_0000_0000,
        );
        let fmaxnmp_d = enc(1, 0, 1, 0x0C, 1, 2);
        assert_eq!(fmaxnmp_d, 0x7E70_C822);
        check(
            fmaxnmp_d,
            64,
            0x7FF8_0000_0000_0000,
            0xBFF0_0000_0000_0000,
            0xBFF0_0000_0000_0000,
        );
        let fmaxp_d = enc(1, 0, 1, 0x0F, 1, 2);
        assert_eq!(fmaxp_d, 0x7E70_F822);
        check(
            fmaxp_d,
            64,
            0x7FF8_0000_0000_0000,
            0x3FF0_0000_0000_0000,
            0x7FF8_0000_0000_0000,
        );
        let fminnmp_d = enc(1, 1, 1, 0x0C, 1, 2);
        assert_eq!(fminnmp_d, 0x7EF0_C822);
        check(
            fminnmp_d,
            64,
            0x3FF0_0000_0000_0000,
            0x4000_0000_0000_0000,
            0x3FF0_0000_0000_0000,
        );
        let fminp_d = enc(1, 1, 1, 0x0F, 1, 2);
        assert_eq!(fminp_d, 0x7EF0_F822);
        check(
            fminp_d,
            64,
            0x3FF0_0000_0000_0000,
            0x4000_0000_0000_0000,
            0x3FF0_0000_0000_0000,
        );
        check(
            fminp_d,
            64,
            0x7FF8_0000_0000_0000,
            0x3FF0_0000_0000_0000,
            0x7FF8_0000_0000_0000,
        );

        assert_unsupported(enc(0, 1, 0, 0x0D, 1, 2)); // half FADDP does not select min
        assert_unsupported(enc(0, 0, 1, 0x0D, 1, 2)); // half has sz=0
        assert_unsupported(enc(1, 1, 0, 0x0D, 1, 2)); // single FADDP does not select min
        assert_unsupported(enc(0, 0, 0, 0x0E, 1, 2)); // undefined opcode
        assert_unsupported(enc(1, 0, 1, 0x0E, 1, 2)); // undefined opcode
    }

    #[test]
    fn simd_three_different_widening_add_sub() {
        let enc = |q: u32, u: u32, size: u32, op: u32, rn: u32, rd: u32, rm: u32| -> u32 {
            0x0E20_0000
                | (q << 30)
                | (u << 29)
                | (size << 22)
                | (rm << 16)
                | (op << 11)
                | (rn << 5)
                | rd
        };
        // Exact fault: uaddw2 v30.2d, v30.2d, v28.4s.
        assert_eq!(enc(1, 1, 2, 0x02, 30, 30, 28), 0x6EBC_13DE);
        let (state, _) = run_mem(&[0x6EBC_13DE], |state, _| {
            state.v[30] = u128::from(0x10u64) | (u128::from(u64::MAX) << 64);
            state.v[28] = u128::from(1u32)
                | (u128::from(2u32) << 32)
                | (u128::from(3u32) << 64)
                | (u128::from(4u32) << 96);
        });
        assert_eq!(
            state.v[30],
            u128::from(0x13u64) | (u128::from(3u64) << 64)
        );

        for op in [0x02u32, 0x06] {
            for u in 0..2u32 {
                for size in 0..3u32 {
                    let esize = 8u32 << size;
                    let wide = esize * 2;
                    let lanes = (64 / esize) as usize;
                    let narrow_mask = (1u64 << esize) - 1;
                    let wide_mask = (1u128 << wide) - 1;
                    let mut vm = 0u128;
                    for i in 0..lanes * 2 {
                        let raw = if i % 2 == 0 { 1u64 } else { narrow_mask };
                        vm |= u128::from(raw) << (i * esize as usize);
                    }
                    let mut vn = 0u128;
                    for i in 0..lanes {
                        vn |= u128::from(i as u64 + 3) << (i * wide as usize);
                    }
                    for q in 0..2u32 {
                        let base_lane = if q == 1 { lanes } else { 0 };
                        let mut expected = 0u128;
                        for lane in 0..lanes {
                            let shift = (base_lane + lane) * esize as usize;
                            let b_raw = ((vm >> shift) as u64) & narrow_mask;
                            let b_val: i128 = if u == 0
                                && b_raw & (1u64 << (esize - 1)) != 0
                            {
                                b_raw as i128 - (1i128 << esize)
                            } else {
                                b_raw as i128
                            };
                            let a_val = lane as i128 + 3;
                            let value = if op == 0x02 {
                                (a_val + b_val) as u128
                            } else {
                                (a_val - b_val) as u128
                            } & wide_mask;
                            expected |= value << (lane * wide as usize);
                        }
                        let word = enc(q, u, size, op, 1, 2, 3);
                        let (state, _) = run_mem(&[word], |state, _| {
                            state.v[1] = vn;
                            state.v[3] = vm;
                            state.v[2] = u128::MAX;
                        });
                        assert_eq!(state.v[2], expected, "word {word:#010x}");
                    }
                }
            }
        }
        assert_unsupported(enc(0, 0, 3, 0x00, 1, 2, 3));
    }

    #[test]
    fn simd_three_different_long_and_multiply() {
        let enc = |q: u32, u: u32, size: u32, op: u32, rn: u32, rd: u32, rm: u32| -> u32 {
            0x0E20_0000
                | (q << 30)
                | (u << 29)
                | (size << 22)
                | (rm << 16)
                | (op << 11)
                | (rn << 5)
                | rd
        };
        for op in [0x00u32, 0x04, 0x0E, 0x0A, 0x18, 0x10, 0x14] {
            for u in 0..2u32 {
                for size in 0..3u32 {
                    let esize = 8u32 << size;
                    let wide = esize * 2;
                    let lanes = (64 / esize) as usize;
                    let narrow_mask = (1u64 << esize) - 1;
                    let wide_mask = (1u128 << wide) - 1;
                    let mut vn = 0u128;
                    let mut vm = 0u128;
                    for i in 0..lanes * 2 {
                        let a_raw = if i % 2 == 0 { 2u64 } else { narrow_mask };
                        let b_raw = if i % 2 == 0 { 3u64 } else { 2u64 };
                        vn |= u128::from(a_raw) << (i * esize as usize);
                        vm |= u128::from(b_raw) << (i * esize as usize);
                    }
                    let mut old = 0u128;
                    for lane in 0..lanes {
                        old |= u128::from(lane as u64 + 5) << (lane * wide as usize);
                    }
                    for q in 0..2u32 {
                        let base_lane = if q == 1 { lanes } else { 0 };
                        let mut expected = 0u128;
                        for lane in 0..lanes {
                            let shift = (base_lane + lane) * esize as usize;
                            let a_raw = ((vn >> shift) as u64) & narrow_mask;
                            let b_raw = ((vm >> shift) as u64) & narrow_mask;
                            let (a, b) = if u == 0 {
                                let ext = |value: u64| -> i128 {
                                    if value & (1u64 << (esize - 1)) != 0 {
                                        value as i128 - (1i128 << esize)
                                    } else {
                                        value as i128
                                    }
                                };
                                (ext(a_raw), ext(b_raw))
                            } else {
                                (a_raw as i128, b_raw as i128)
                            };
                            let old_lane =
                                ((old >> (lane * wide as usize)) as u128) & wide_mask;
                            let value = match op {
                                0x00 => ((a + b) as u128) & wide_mask,
                                0x04 => ((a - b) as u128) & wide_mask,
                                0x0E => (a.wrapping_sub(b).abs() as u128) & wide_mask,
                                0x0A => ((old_lane as i128 + a.wrapping_sub(b).abs()) as u128)
                                    & wide_mask,
                                0x18 => (a.wrapping_mul(b) as u128) & wide_mask,
                                0x10 => ((old_lane as i128 + a.wrapping_mul(b)) as u128)
                                    & wide_mask,
                                0x14 => ((old_lane as i128 - a.wrapping_mul(b)) as u128)
                                    & wide_mask,
                                _ => unreachable!("covered opcode"),
                            };
                            expected |= value << (lane * wide as usize);
                        }
                        let word = enc(q, u, size, op, 1, 2, 3);
                        let (state, _) = run_mem(&[word], |state, _| {
                            state.v[1] = vn;
                            state.v[3] = vm;
                            state.v[2] = if matches!(op, 0x0A | 0x10 | 0x14) {
                                old
                            } else {
                                u128::MAX
                            };
                        });
                        assert_eq!(state.v[2], expected, "word {word:#010x}");
                    }
                }
            }
        }
        assert_unsupported(enc(0, 0, 2, 0x1C, 1, 2, 3));
    }

    #[test]
    fn fp_two_source_encodings() {
        let enc = |ftype: u32, op: u32, rm: u32, rn: u32, rd: u32| -> u32 {
            0x1E20_0000 | (ftype << 22) | (rm << 16) | (op << 10) | (rn << 5) | rd
        };
        // Exact fault: fdiv d30, d29, d30.
        assert_eq!(enc(1, 0x06, 30, 29, 30), 0x1E7E_1BBE);
        let (state, _) = run_mem(&[0x1E7E_1BBE], |state, _| {
            state.v[29] = u128::from(7.5f64.to_bits());
            state.v[30] = u128::from(2.5f64.to_bits());
        });
        assert_eq!(state.v[30], u128::from(3.0f64.to_bits()));

        let check = |word: u32, lhs: u64, rhs: u64, expected: u64| {
            let (state, _) = run_mem(&[word], |state, _| {
                state.v[1] = u128::from(lhs);
                state.v[2] = u128::from(rhs);
                state.v[3] = u128::MAX;
            });
            assert_eq!(state.v[3], u128::from(expected), "word {word:#010x}");
        };

        for (ftype, lhs, rhs, div, add, sub, mul, nmul, max, min, maxnm, minnm) in [
            (
                0u32,
                0x40F0_0000u64,
                0x4020_0000u64,
                0x4040_0000u64,
                0x4120_0000u64,
                0x40A0_0000u64,
                0x4196_0000u64,
                0xC196_0000u64,
                0x40F0_0000u64,
                0x4020_0000u64,
                0x40F0_0000u64,
                0x4020_0000u64,
            ),
            (
                1u32,
                0x401E_0000_0000_0000u64,
                0x4004_0000_0000_0000u64,
                0x4008_0000_0000_0000u64,
                0x4024_0000_0000_0000u64,
                0x4014_0000_0000_0000u64,
                0x4032_C000_0000_0000u64,
                0xC032_C000_0000_0000u64,
                0x401E_0000_0000_0000u64,
                0x4004_0000_0000_0000u64,
                0x401E_0000_0000_0000u64,
                0x4004_0000_0000_0000u64,
            ),
            (
                3u32,
                0x4780u64,
                0x4100u64,
                0x4200u64,
                0x4900u64,
                0x4500u64,
                0x4CB0u64,
                0xCCB0u64,
                0x4780u64,
                0x4100u64,
                0x4780u64,
                0x4100u64,
            ),
        ] {
            for (op, expected) in [
                (0x06u32, div),
                (0x0A, add),
                (0x0E, sub),
                (0x02, mul),
                (0x22, nmul),
                (0x12, max),
                (0x16, min),
                (0x1A, maxnm),
                (0x1E, minnm),
            ] {
                check(enc(ftype, op, 2, 1, 3), lhs, rhs, expected);
            }
        }

        // Scalar FP two-source with Rm 0 or 1 must reach the scalar FP
        // decoder instead of the Advanced SIMD two-register miscellaneous
        // selector (exact fault: fdiv s0, s0, s1).
        assert_eq!(enc(0, 0x06, 1, 0, 0), 0x1E21_1800);
        let (state, _) = run_mem(&[0x1E21_1800], |state, _| {
            state.v[0] = u128::from(0x40F0_0000u64);
            state.v[1] = u128::from(0x4020_0000u64);
        });
        assert_eq!(state.v[0], u128::from(0x4040_0000u64));
        let (state, _) = run_mem(&[enc(0, 0x06, 0, 2, 3)], |state, _| {
            state.v[2] = u128::from(0x40F0_0000u64);
            state.v[0] = u128::from(0x4020_0000u64);
        });
        assert_eq!(state.v[3], u128::from(0x4040_0000u64));
        let (state, _) = run_mem(&[enc(1, 0x0A, 1, 2, 3)], |state, _| {
            state.v[2] = u128::from(0x401E_0000_0000_0000u64);
            state.v[1] = u128::from(0x4004_0000_0000_0000u64);
        });
        assert_eq!(state.v[3], u128::from(0x4024_0000_0000_0000u64));

        // Division by zero and FNMUL negative-zero behavior.
        check(enc(0, 0x06, 2, 1, 3), 0x3F80_0000, 0, 0x7F80_0000);
        check(enc(1, 0x06, 2, 1, 3), 0x3FF0_0000_0000_0000, 0, 0x7FF0_0000_0000_0000);
        check(enc(3, 0x06, 2, 1, 3), 0x3C00, 0, 0x7C00);
        check(enc(0, 0x22, 2, 1, 3), 0, 0xC000_0000, 0);

        // NaN and signed-zero rules for max/min/maxnm/minnm.
        let nan64 = 0x7FF8_0000_0000_0000u64;
        let one64 = 0x3FF0_0000_0000_0000u64;
        check(enc(1, 0x12, 2, 1, 3), nan64, one64, nan64);
        check(enc(1, 0x1A, 2, 1, 3), nan64, one64, one64);
        check(enc(1, 0x16, 2, 1, 3), nan64, one64, nan64);
        check(enc(1, 0x1E, 2, 1, 3), nan64, one64, one64);
        check(enc(1, 0x12, 2, 1, 3), 0x8000_0000_0000_0000, 0, 0);
        check(enc(1, 0x16, 2, 1, 3), 0, 0x8000_0000_0000_0000, 0x8000_0000_0000_0000);

        assert_unsupported(enc(2, 0x06, 2, 1, 3));
        assert_unsupported(enc(1, 0x2A, 2, 1, 3));
        assert_unsupported(enc(0, 0x2A, 1, 1, 3));
    }

    #[test]
    fn fp_to_int_general_encodings() {
        let enc = |sf: bool, ftype: u32, op: u32, rn: u32, rd: u32| -> u32 {
            (if sf { 0x8000_0000 } else { 0 })
                | 0x1E00_0000
                | (ftype << 22)
                | (op << 16)
                | (rn << 5)
                | rd
        };
        assert_eq!(enc(true, 1, 0x39, 31, 0), 0x9E79_03E0);
        let (state, _) = run_mem(&[0x9E79_03E0], |state, _| {
            state.v[31] = u128::from(3.75f64.to_bits());
            state.x[0] = 0xDEAD_BEEF;
        });
        assert_eq!(state.x[0], 3);

        let round = |value: f64, mode: u8| -> f64 {
            match mode {
                0 => value.round_ties_even(),
                1 => value.round(),
                2 => value.ceil(),
                3 => value.floor(),
                _ => value.trunc(),
            }
        };
        let ops = [
            (0x20u32, false, 0u8),
            (0x21, true, 0),
            (0x24, false, 1),
            (0x25, true, 1),
            (0x28, false, 2),
            (0x29, true, 2),
            (0x30, false, 3),
            (0x31, true, 3),
            (0x38, false, 4),
            (0x39, true, 4),
        ];
        let inputs = [
            (0u32, 0x3FC0_0000u64, 0xBFC0_0000u64, 1.5f64, -1.5f64),
            (
                1,
                0x4004_0000_0000_0000,
                0xC004_0000_0000_0000,
                2.5,
                -2.5,
            ),
            (3, 0x3E00, 0xBE00, 1.5, -1.5),
        ];
        for &(ftype, pos_bits, neg_bits, pos_value, neg_value) in &inputs {
            for &(op, unsigned, mode) in &ops {
                for sf in [false, true] {
                    let word = enc(sf, ftype, op, 1, 2);
                    let mask = if sf { u64::MAX } else { u64::from(u32::MAX) };
                    for (bits, value) in [(pos_bits, pos_value), (neg_bits, neg_value)] {
                        let rounded = round(value, mode);
                        let expected = if unsigned {
                            if rounded <= 0.0 || rounded.is_nan() {
                                0
                            } else {
                                let max = if sf { u64::MAX } else { u64::from(u32::MAX) };
                                (rounded as u64).min(max)
                            }
                        } else {
                            let raw = rounded as i64;
                            let clamped = if sf {
                                raw
                            } else {
                                raw.clamp(i64::from(i32::MIN), i64::from(i32::MAX))
                            };
                            (clamped as u64) & mask
                        };
                        let (state, _) = run_mem(&[word], |state, _| {
                            state.v[1] = u128::from(bits);
                            state.x[2] = 0xDEAD_BEEF_DEAD_BEEF;
                        });
                        assert_eq!(
                            state.x[2], expected,
                            "word {word:#010x} sf={sf} ftype={ftype} value={value}"
                        );
                    }
                }
            }
        }

        let saturate = |sf: bool, op: u32, bits: u64, expected: u64| {
            let word = enc(sf, 1, op, 1, 2);
            let (state, _) = run_mem(&[word], |state, _| {
                state.v[1] = u128::from(bits);
                state.x[2] = u64::MAX;
            });
            assert_eq!(state.x[2], expected, "word {word:#010x}");
        };
        let big = 1e30f64.to_bits();
        let neg_big = (-1e30f64).to_bits();
        let nan = f64::NAN.to_bits();
        let inf = f64::INFINITY.to_bits();
        let neg_inf = f64::NEG_INFINITY.to_bits();
        saturate(true, 0x38, big, i64::MAX as u64);
        saturate(false, 0x38, big, i64::from(i32::MAX) as u64);
        saturate(true, 0x38, neg_big, i64::MIN as u64);
        saturate(false, 0x38, neg_big, 0x8000_0000);
        saturate(true, 0x39, big, u64::MAX);
        saturate(false, 0x39, big, u64::from(u32::MAX));
        saturate(true, 0x39, neg_big, 0);
        saturate(false, 0x39, neg_big, 0);
        saturate(true, 0x38, nan, 0);
        saturate(false, 0x38, inf, i64::from(i32::MAX) as u64);
        saturate(true, 0x39, inf, u64::MAX);
        saturate(false, 0x39, inf, u64::from(u32::MAX));
        saturate(false, 0x39, nan, 0);
        saturate(true, 0x38, neg_inf, i64::MIN as u64);

        let (state, _) = run_mem(&[enc(true, 1, 0x39, 31, 31)], |state, _| {
            state.v[31] = u128::from(3.75f64.to_bits());
            state.x[0] = 0x1234;
        });
        assert_eq!(state.x[0], 0x1234);

        assert_unsupported(enc(true, 2, 0x39, 1, 2));
        assert_unsupported(enc(true, 1, 0x2A, 1, 2));
        assert_unsupported(enc(true, 1, 0x39, 1, 2) | 0x8000);
    }

    #[test]
    fn fp_int_to_float_conversions() {
        let enc = |sf: u32,
                   ftype: u32,
                   fixed: bool,
                   unsigned: bool,
                   scale: u32,
                   rn: u32,
                   rd: u32|
         -> u32 {
            let op = if fixed { 0x02u32 } else { 0x22u32 } + u32::from(unsigned);
            0x1E00_0000
                | (sf << 31)
                | (ftype << 22)
                | (op << 16)
                | (scale << 10)
                | (rn << 5)
                | rd
        };
        let run = |word: u32, x1: u64| {
            let (state, _) = run_mem(&[word], |state, _| {
                state.v[31] = u128::MAX;
                state.x[1] = x1;
            });
            state.v[31]
        };

        // Exact fault: scvtf d31, x1.
        assert_eq!(enc(1, 1, false, false, 0, 1, 31), 0x9E62_003F);
        assert_eq!(enc(1, 1, false, true, 0, 1, 31), 0x9E63_003F);
        assert_eq!(
            run(0x9E62_003F, (-1234567890123456789i64) as u64),
            u128::from(0xC3B1_2210_F47D_E981u64)
        );

        // Integer forms: SCVTF/UCVTF x general width x floating width.
        let raw = 0xFFFF_FFFF_FFFF_FF01u64;
        for sf in 0..=1 {
            for (ftype, width) in [(0u32, 32u32), (1, 64), (3, 16)] {
                for unsigned in [false, true] {
                    let expected: u64 = match (sf, unsigned, width) {
                        (_, false, 16) => 0xDBF8,
                        (_, false, 32) => 0xC37F_0000,
                        (_, false, 64) => 0xC06F_E000_0000_0000,
                        (0, true, 16) => 0x7C00,
                        (0, true, 32) => 0x4F7F_FFFF,
                        (0, true, 64) => 0x41EF_FFFF_E020_0000,
                        (1, true, 16) => 0x7C00,
                        (1, true, 32) => 0x5F80_0000,
                        (1, true, 64) => 0x43F0_0000_0000_0000,
                        _ => unreachable!(),
                    };
                    let word = enc(sf, ftype, false, unsigned, 0, 1, 31);
                    assert_eq!(run(word, raw), u128::from(expected), "word {word:#010x}");
                }
            }
        }

        // Fixed-point forms: scale = 64 - fbits, and sf=0 requires scale[5] set.
        assert_eq!(enc(0, 0, true, false, 0x38, 1, 31), 0x1E02_E03F);
        assert_eq!(enc(0, 0, true, true, 0x38, 1, 31), 0x1E03_E03F);
        assert_eq!(enc(1, 3, true, false, 0x38, 1, 31), 0x9EC2_E03F);
        assert_eq!(enc(1, 3, true, true, 0x38, 1, 31), 0x9EC3_E03F);
        for sf in 0..=1 {
            for (ftype, width) in [(0u32, 32u32), (1, 64), (3, 16)] {
                for unsigned in [false, true] {
                    let expected: u64 = match width {
                        16 => 0x3C00,
                        32 => 0x3F80_0000,
                        64 => 0x3FF0_0000_0000_0000,
                        _ => unreachable!(),
                    };
                    let word = enc(sf, ftype, true, unsigned, 0x38, 1, 31);
                    assert_eq!(run(word, 0x100), u128::from(expected), "word {word:#010x}");
                }
            }
        }

        // Divisibility and signedness for fixed-point conversion.
        assert_eq!(
            run(enc(1, 1, true, false, 0x38, 1, 31), (-256i64) as u64),
            u128::from(0xBFF0_0000_0000_0000u64)
        );
        assert_eq!(
            run(enc(0, 0, true, false, 0x38, 1, 31), 0xFFFF_FF00u64),
            u128::from(0xBF80_0000u64)
        );
        assert_eq!(
            run(enc(1, 3, true, false, 0x38, 1, 31), (-256i64) as u64),
            u128::from(0xBC00u64)
        );
        // Scaling by 2^-64 is valid for sf=1.
        assert_eq!(
            run(enc(1, 1, true, true, 0, 1, 31), 1),
            u128::from(0x3BF0_0000_0000_0000u64)
        );

        assert_unsupported(enc(1, 2, false, false, 0, 1, 31));
        assert_unsupported(enc(0, 2, true, false, 0x38, 1, 31));
        assert_unsupported(enc(0, 0, true, false, 0, 1, 31));
        assert_unsupported(enc(0, 0, true, false, 0x18, 1, 31));
        assert_unsupported(enc(1, 1, false, false, 0x38, 1, 31));
    }

    #[test]
    fn simd_fp_to_int_scalar_conversions() {
        let enc = |unsigned: bool,
                   high: bool,
                   width: u32,
                   op4: u32,
                   rn: u32,
                   rd: u32|
         -> u32 {
            let bit22 = if width == 16 || width == 64 { 1u32 } else { 0 };
            let low = if width == 16 { 0x19u32 } else { 0x01u32 };
            0x5E00_0000
                | (u32::from(unsigned) << 29)
                | (u32::from(high) << 23)
                | (bit22 << 22)
                | (1 << 21)
                | (low << 16)
                | (op4 << 12)
                | 0x800
                | (rn << 5)
                | rd
        };
        let run = |word: u32, rn: u32, rd: u32, source: u64| -> u128 {
            let (state, _) = run_mem(&[word], |state, _| {
                state.v[rn as usize] = u128::from(source) | (u128::MAX << 64);
                if rd != rn {
                    state.v[rd as usize] = u128::MAX;
                }
            });
            state.v[rd as usize]
        };

        // Exact fault: fcvtzu d31, d31.
        assert_eq!(enc(true, true, 64, 0xB, 31, 31), 0x7EE1_BBFF);
        assert_eq!(
            run(0x7EE1_BBFF, 31, 31, 0x400E_0000_0000_0000),
            u128::from(3u64)
        );

        let ops = [(false, 0xA), (true, 0xA), (false, 0xB), (true, 0xB), (false, 0xC)];
        let positive = [2u64, 3, 2, 2, 3];
        let negative = [-2i64, -2, -3, -2, -3];
        for unsigned in [false, true] {
            for (width, positive_input, negative_input) in [
                (16u32, 0x4100u64, 0xC100u64),
                (32, 0x4020_0000, 0xC020_0000),
                (64, 0x4004_0000_0000_0000, 0xC004_0000_0000_0000),
            ] {
                for (index, (high, op4)) in ops.into_iter().enumerate() {
                    let word = enc(unsigned, high, width, op4, 1, 2);
                    assert_eq!(
                        run(word, 1, 2, positive_input),
                        u128::from(positive[index]),
                        "positive {width}-bit word {word:#010x}"
                    );
                    let expected_negative = if unsigned {
                        0
                    } else {
                        (negative[index] as u64) & fp_width_mask(width)
                    };
                    assert_eq!(
                        run(word, 1, 2, negative_input),
                        u128::from(expected_negative),
                        "negative {width}-bit word {word:#010x}"
                    );
                }
            }
        }

        // Saturation, infinity and NaN.
        assert_eq!(
            run(enc(true, true, 64, 0xB, 1, 2), 1, 2, 0x4629_3E59_39A0_8CEA),
            u128::from(u64::MAX)
        );
        assert_eq!(
            run(enc(false, true, 64, 0xB, 1, 2), 1, 2, 0xC629_3E59_39A0_8CEA),
            u128::from(0x8000_0000_0000_0000u64)
        );
        assert_eq!(
            run(enc(true, true, 64, 0xB, 1, 2), 1, 2, 0x7FF0_0000_0000_0000),
            u128::from(u64::MAX)
        );
        assert_eq!(
            run(enc(false, true, 64, 0xB, 1, 2), 1, 2, 0x7FF8_0000_0000_0000),
            u128::from(0u64)
        );
        assert_eq!(
            run(enc(false, true, 32, 0xB, 1, 2), 1, 2, 0x4F80_0000),
            u128::from(0x7FFF_FFFFu64)
        );
        assert_eq!(
            run(enc(true, true, 32, 0xB, 1, 2), 1, 2, 0x4F80_0000),
            u128::from(0xFFFF_FFFFu64)
        );
        assert_eq!(
            run(enc(false, true, 16, 0xB, 1, 2), 1, 2, 0x7BFF),
            u128::from(0x7FFFu64)
        );
        assert_eq!(
            run(enc(true, true, 16, 0xB, 1, 2), 1, 2, 0x7BFF),
            u128::from(0xFFE0u64)
        );

        assert_unsupported(enc(false, true, 64, 0xC, 1, 2));
        assert_unsupported(enc(false, false, 64, 0xE, 1, 2));
        assert_unsupported(enc(false, false, 32, 0xA, 1, 2) ^ (1 << 19));
        assert_unsupported(enc(false, false, 16, 0xA, 1, 2) & !(1 << 22));
    }

    #[test]
    fn fp_immediate_fmov_encodings() {
        let enc = |ftype: u32, imm8: u32, rd: u32| -> u32 {
            0x1E20_1000 | (ftype << 22) | (imm8 << 13) | rd
        };
        let check = |word: u32, expected: u64| {
            let (state, _) = run_mem(&[word], |state, _| {
                state.v[1] = u128::MAX;
            });
            assert_eq!(state.v[1], u128::from(expected), "word {word:#010x}");
        };

        // Exact fault: fmov d29, #1.0.
        assert_eq!(enc(1, 0x70, 29), 0x1E6E_101D);
        let (state, _) = run_mem(&[0x1E6E_101D], |state, _| {
            state.v[29] = u128::MAX;
        });
        assert_eq!(state.v[29], u128::from(1.0f64.to_bits()));

        // Single precision: ftype 00.
        let single = |imm8| enc(0, imm8, 1);
        check(single(0x70), 0x3F80_0000);
        check(single(0x00), 0x4000_0000);
        check(single(0x80), 0xC000_0000);
        check(single(0x7F), 0x3FF8_0000);
        check(single(0xFF), 0xBFF8_0000);
        check(single(0x3F), 0x41F8_0000);

        // Half precision: ftype 11.
        let half = |imm8| enc(3, imm8, 1);
        check(half(0x70), 0x3C00);
        check(half(0x00), 0x4000);
        check(half(0x80), 0xC000);
        check(half(0x7F), 0x3FC0);
        check(half(0xFF), 0xBFC0);
        check(half(0x3F), 0x4FC0);

        // Double precision: ftype 01.
        let double = |imm8| enc(1, imm8, 1);
        check(double(0x70), 1.0f64.to_bits());
        check(double(0x00), 2.0f64.to_bits());
        check(double(0x80), (-2.0f64).to_bits());
        check(double(0x7F), 1.9375f64.to_bits());
        check(double(0xFF), (-1.9375f64).to_bits());
        check(double(0x3F), 31.0f64.to_bits());

        assert_unsupported(enc(2, 0x70, 1));
        assert_unsupported(0x1E6E_101D | (1 << 5));
    }

    #[test]
    fn fmov_between_general_and_scalar_fp() {
        // fmov x7, d31 — the sixth word Nix executes.
        let (state, _) = run_mem(&[0x9E66_03E7], |state, _| {
            state.v[31] = u128::from(0x1122_3344_5566_7788u64)
                | (u128::from(0x99AA_BBCC_DDEE_FF00u64) << 64);
        });
        assert_eq!(state.x[7], 0x1122_3344_5566_7788);

        let (state, _) = run_mem(&[0x1E26_03E0], |state, _| {
            state.v[31] = u128::from(0xDEAD_BEEF_CAFE_BABEu64);
        });
        assert_eq!(state.x[0], 0xCAFE_BABE);

        let (state, _) = run_mem(&[0x1E27_03C0], |state, _| {
            state.x[30] = 0xFFFF_FFFF_1234_5678;
            state.v[0] = u128::MAX;
        });
        assert_eq!(state.v[0], 0x1234_5678);

        let (state, _) = run_mem(&[0x1EE6_03E0], |state, _| {
            state.v[31] = u128::from(0x1234_5678_9ABC_DEF0u64);
        });
        assert_eq!(state.x[0], 0xDEF0);

        let (state, _) = run_mem(&[0x9EE6_03E0], |state, _| {
            state.v[31] = u128::from(0x1234_5678_9ABC_DEF0u64);
        });
        assert_eq!(state.x[0], 0xDEF0);

        let (state, _) = run_mem(&[0x1EE7_03C0], |state, _| {
            state.x[30] = 0xFFFF_FFFF_FFFF_ABCD;
            state.v[0] = u128::MAX;
        });
        assert_eq!(state.v[0], 0xABCD);

        let (state, _) = run_mem(&[0x9EE7_03C0], |state, _| {
            state.x[30] = 0xFFFF_FFFF_FFFF_ABCD;
            state.v[0] = u128::MAX;
        });
        assert_eq!(state.v[0], 0xABCD);

        let (state, _) = run_mem(&[0x9E67_03C0], |state, _| {
            state.x[30] = 0x1122_3344_5566_7788;
            state.v[0] = u128::MAX;
        });
        assert_eq!(state.v[0], u128::from(0x1122_3344_5566_7788u64));

        assert_unsupported(0x1E66_03E0);
        assert_unsupported(0x9E26_03E0);
        assert_unsupported(0x1EA6_03E0);
        assert_unsupported(0x9EA6_03E0);
        assert_unsupported(0x1E26_03E0 & !(1 << 21));
    }

    #[test]
    fn fmov_top_half_of_simd_register() {
        // Exact fault: fmov v0.d[1], x3.
        let (state, _) = run_mem(&[0x9EAF_0060], |state, _| {
            state.v[0] = u128::from(0x1111_2222_3333_4444u64);
            state.x[3] = 0xDEAD_BEEF_CAFE_BABE;
        });
        assert_eq!(
            state.v[0],
            u128::from(0x1111_2222_3333_4444u64)
                | (u128::from(0xDEAD_BEEF_CAFE_BABEu64) << 64)
        );

        // Source XZR writes zero to the top half and preserves the low half.
        let (state, _) = run_mem(&[0x9EAF_03E0], |state, _| {
            state.v[0] = u128::MAX;
        });
        assert_eq!(state.v[0], u128::from(u64::MAX));

        // Direction bit16 clear: fmov x3, v0.d[1].
        let (state, _) = run_mem(&[0x9EAE_0003], |state, _| {
            state.v[0] = u128::from(0x0123_4567_89AB_CDEFu64)
                | (u128::from(0xFEDC_BA98_7654_3210u64) << 64);
            state.x[3] = 0;
        });
        assert_eq!(state.x[3], 0xFEDC_BA98_7654_3210);

        // Destination XZR discards the read.
        let (state, _) = run_mem(&[0x9EAE_001F], |state, _| {
            state.v[0] = u128::MAX;
            state.x[30] = 0x5555_5555_5555_5555;
        });
        assert_eq!(state.x[30], 0x5555_5555_5555_5555);

        // Low bits outside the encoding are reserved.
        assert_unsupported(0x9EAF_0060 | (1 << 10));
    }

    #[test]
    fn fp_one_source_encodings() {
        let enc = |ftype: u32, op: u32, rn: u32, rd: u32| -> u32 {
            0x1E20_4000 | (ftype << 22) | (op << 15) | (rn << 5) | rd
        };
        // Exact fault: fcvt d0, s0.
        assert_eq!(enc(0, 0x05, 0, 0), 0x1E22_C000);
        let (state, _) = run_mem(&[0x1E22_C000], |state, _| {
            state.v[0] = u128::from(1.5f32.to_bits()) | (u128::MAX << 32);
        });
        assert_eq!(state.v[0], u128::from(1.5f64.to_bits()));

        // FCVT across all three precisions.
        let check = |word: u32, input: u64, expected: u64| {
            let (state, _) = run_mem(&[word], |state, _| {
                state.v[1] = u128::from(input) | (u128::MAX << 64);
            });
            assert_eq!(state.v[2], u128::from(expected), "word {word:#010x}");
        };
        check(enc(0, 0x05, 1, 2), 0x3FC0_0000, 0x3FF8_0000_0000_0000);
        check(enc(3, 0x05, 1, 2), 0x3E00, 0x3FF8_0000_0000_0000);
        check(enc(1, 0x04, 1, 2), 0x3FF8_0000_0000_0000, 0x3FC0_0000);
        check(enc(3, 0x04, 1, 2), 0x3E00, 0x3FC0_0000);
        check(enc(0, 0x07, 1, 2), 0x3FC0_0000, 0x3E00);
        check(enc(1, 0x07, 1, 2), 0x3FF8_0000_0000_0000, 0x3E00);
        // Overflow to infinity and underflow to zero on narrowing.
        check(enc(1, 0x07, 1, 2), 0x47F0_0000_0000_0000, 0x7C00);
        check(enc(1, 0x04, 1, 2), 0x3690_0000_0000_0000, 0);
        // NaN conversion stays NaN.
        let (state, _) = run_mem(&[enc(0, 0x05, 1, 2)], |state, _| {
            state.v[1] = u128::from(0x7FC0_0000u32);
        });
        assert!(f64::from_bits(state.v[2] as u64).is_nan());

        // FMOV/FABS/FNEG copy and flip the sign bit only, zeroing upper bits.
        let (state, _) = run_mem(&[enc(0, 0x00, 1, 2)], |state, _| {
            state.v[1] = u128::from(0x8000_0001u32) | (u128::MAX << 32);
            state.v[2] = u128::MAX;
        });
        assert_eq!(state.v[2], u128::from(0x8000_0001u32));
        let (state, _) = run_mem(&[enc(1, 0x01, 1, 2)], |state, _| {
            state.v[1] = u128::from((-2.0f64).to_bits());
        });
        assert_eq!(state.v[2], u128::from(2.0f64.to_bits()));
        let (state, _) = run_mem(&[enc(3, 0x02, 1, 2)], |state, _| {
            state.v[1] = u128::from(0x3C00u16);
        });
        assert_eq!(state.v[2], u128::from(0xBC00u16));

        // FSQRT for single, double and half.
        let (state, _) = run_mem(&[enc(0, 0x03, 1, 2)], |state, _| {
            state.v[1] = u128::from(9.0f32.to_bits());
        });
        assert_eq!(state.v[2], u128::from(3.0f32.to_bits()));
        let (state, _) = run_mem(&[enc(1, 0x03, 1, 2)], |state, _| {
            state.v[1] = u128::from(2.25f64.to_bits());
        });
        assert_eq!(state.v[2], u128::from(1.5f64.to_bits()));
        let (state, _) = run_mem(&[enc(3, 0x03, 1, 2)], |state, _| {
            state.v[1] = u128::from(0x4400u16); // 4.0
        });
        assert_eq!(state.v[2], u128::from(0x4000u16)); // 2.0

        // FRINTN/P/M/Z/A/X/I for doubles.
        for (op, input, expected) in [
            (0x08u32, 2.5f64, 2.0f64),
            (0x08, 3.5, 4.0),
            (0x09, 2.1, 3.0),
            (0x0A, 2.9, 2.0),
            (0x0B, -2.9, -2.0),
            (0x0C, 2.5, 3.0),
            (0x0C, -2.5, -3.0),
            (0x0E, 2.5, 2.0),
            (0x0F, 3.5, 4.0),
        ] {
            let (state, _) = run_mem(&[enc(1, op, 1, 2)], |state, _| {
                state.v[1] = u128::from(input.to_bits());
            });
            assert_eq!(
                state.v[2],
                u128::from(expected.to_bits()),
                "op {op:#x} input {input}"
            );
        }

        // Invalid/reserved encodings.
        assert_unsupported(enc(2, 0x00, 1, 2));
        assert_unsupported(enc(1, 0x05, 1, 2));
        assert_unsupported(enc(0, 0x04, 1, 2));
        assert_unsupported(enc(3, 0x07, 1, 2));
        assert_unsupported(enc(1, 0x06, 1, 2));
        assert_unsupported(enc(0, 0x0D, 1, 2));
        assert_unsupported(enc(1, 0x10, 1, 2));
        assert_unsupported(enc(0, 0x20, 1, 2));
    }

    #[test]
    fn fp_to_int_general_round_to_nearest_away() {
        // 0x1E24_03E0 / 0x1E25_03E0 alias bit-cleared fmov: FCVTAS/FCVTAU w0, s31.
        for (word, bits, expected) in [
            (0x1E24_03E0u32, 2.5f32.to_bits(), 3u64),
            (0x1E24_03E0, (-2.5f32).to_bits(), (-3i64) as u64 & 0xFFFF_FFFF),
            (0x1E25_03E0, 2.5f32.to_bits(), 3),
            (0x1E25_03E0, (-2.5f32).to_bits(), 0),
        ] {
            let (state, _) = run_mem(&[word], |state, _| {
                state.v[31] = u128::from(bits) | (u128::MAX << 32);
                state.x[0] = 0xDEAD_BEEF;
            });
            assert_eq!(state.x[0], expected, "word {word:#010x} bits {bits:#010x}");
        }
    }

    #[test]
    fn fp_compare_flags_and_encodings() {
        // fcmp d31, #0.0 — Nix executes this right after converting its timestamp.
        for (value, expected) in [
            (0.0f64, NZCV_Z | NZCV_C),
            (-0.0f64, NZCV_Z | NZCV_C),
            (1.0f64, NZCV_C),
            (-1.0f64, NZCV_N),
            (f64::INFINITY, NZCV_C),
            (f64::NEG_INFINITY, NZCV_N),
            (f64::NAN, NZCV_C | NZCV_V),
        ] {
            let (state, _) = run_mem(&[0x1E60_23E8], |state, _| {
                state.v[31] = u128::from(value.to_bits()) | (u128::MAX << 64);
            });
            assert_eq!(state.nzcv, expected, "fcmp d31, #0.0 for {value}");
        }
        for (value, expected) in [
            (0.0f64, NZCV_Z | NZCV_C),
            (1.5f64, NZCV_C),
            (-2.5f64, NZCV_N),
            (f64::NAN, NZCV_C | NZCV_V),
        ] {
            let (state, _) = run_mem(&[0x1E60_23F8], |state, _| {
                state.v[31] = u128::from(value.to_bits());
            });
            assert_eq!(state.nzcv, expected, "fcmpe d31, #0.0 for {value}");
        }

        // Register forms, double and single precision.
        for (word, lhs, rhs, expected) in [
            (0x1E62_2020, 2.0f64, 3.0f64, NZCV_N),
            (0x1E62_2020, 3.0f64, 2.0f64, NZCV_C),
            (0x1E62_2020, 2.0f64, 2.0f64, NZCV_Z | NZCV_C),
            (0x1E62_2020, -0.0f64, 0.0f64, NZCV_Z | NZCV_C),
            (0x1E62_2020, f64::NAN, 1.0f64, NZCV_C | NZCV_V),
            (0x1E62_2020, 1.0f64, f64::NEG_INFINITY, NZCV_C),
            (0x1E62_2030, f64::NAN, 1.0f64, NZCV_C | NZCV_V),
            (0x1E62_2030, -1.0f64, 1.0f64, NZCV_N),
        ] {
            let (state, _) = run_mem(&[word], |state, _| {
                state.v[1] = u128::from(lhs.to_bits()) | (u128::MAX << 64);
                state.v[2] = u128::from(rhs.to_bits()) | (u128::MAX << 64);
            });
            assert_eq!(state.nzcv, expected, "{word:#010x} {lhs} vs {rhs}");
        }
        for (value, expected) in [
            (0.0f32, NZCV_Z | NZCV_C),
            (-0.0f32, NZCV_Z | NZCV_C),
            (1.0f32, NZCV_C),
            (-2.0f32, NZCV_N),
            (f32::NAN, NZCV_C | NZCV_V),
        ] {
            let (state, _) = run_mem(&[0x1E20_2008], |state, _| {
                state.v[0] = u128::from(value.to_bits()) | (u128::MAX << 32);
            });
            assert_eq!(state.nzcv, expected, "fcmp s0, #0.0 for {value}");
        }
        for (word, lhs, rhs, expected) in [
            (0x1E22_2020, 1.5f32, -1.5f32, NZCV_C),
            (0x1E22_2020, -0.0f32, 0.0f32, NZCV_Z | NZCV_C),
            (0x1E22_2020, f32::NAN, 0.0f32, NZCV_C | NZCV_V),
            (0x1E22_2030, f32::NAN, 1.0f32, NZCV_C | NZCV_V),
            (0x1E22_2030, -3.0f32, -4.0f32, NZCV_C),
        ] {
            let (state, _) = run_mem(&[word], |state, _| {
                state.v[1] = u128::from(lhs.to_bits()) | (u128::MAX << 32);
                state.v[2] = u128::from(rhs.to_bits()) | (u128::MAX << 32);
            });
            assert_eq!(state.nzcv, expected, "{word:#010x} {lhs} vs {rhs}");
        }

        // Half-precision scalar compares, including subnormals and NaNs.
        for (value, expected) in [
            (0x3C00u16, NZCV_C),              // 1.0
            (0xBC00u16, NZCV_N),              // -1.0
            (0x8000u16, NZCV_Z | NZCV_C),     // -0.0
            (0x0001u16, NZCV_C),              // positive subnormal
            (0x8001u16, NZCV_N),              // negative subnormal
            (0x7E00u16, NZCV_C | NZCV_V),     // quiet NaN
            (0x7C00u16, NZCV_C),              // +inf
            (0xFC00u16, NZCV_N),              // -inf
        ] {
            let (state, _) = run_mem(&[0x1EE0_2008], |state, _| {
                state.v[0] = u128::from(value) | (u128::from(u32::MAX) << 16);
            });
            assert_eq!(state.nzcv, expected, "fcmp h0, #0.0 for {value:#06x}");
        }
        for (word, lhs, rhs, expected) in [
            (0x1EE2_2020, 0x4000u16, 0x3C00u16, NZCV_C),        // 2.0 > 1.0
            (0x1EE2_2020, 0xC000u16, 0x3C00u16, NZCV_N),        // -2.0 < 1.0
            (0x1EE2_2020, 0x0001u16, 0x0002u16, NZCV_N),        // subnormals
            (0x1EE2_2020, 0x8000u16, 0x0000u16, NZCV_Z | NZCV_C),
            (0x1EE2_2020, 0x7E00u16, 0x3C00u16, NZCV_C | NZCV_V),
            (0x1EE2_2030, 0x7E00u16, 0x3C00u16, NZCV_C | NZCV_V),
            (0x1EE2_2030, 0x7C00u16, 0x7C00u16, NZCV_Z | NZCV_C),
        ] {
            let (state, _) = run_mem(&[word], |state, _| {
                state.v[1] = u128::from(lhs);
                state.v[2] = u128::from(rhs);
            });
            assert_eq!(
                state.nzcv, expected,
                "{word:#010x} {lhs:#06x} vs {rhs:#06x}"
            );
        }

        assert_unsupported(0x1EA0_2008); // reserved ftype
        assert_unsupported(0x1E40_23E8); // cleared fixed bit21
        assert_unsupported(0x1E60_23E9); // set reserved low bit
        assert_unsupported(0x1E60_63E8); // wrong compare opcode
    }

    #[test]
    fn simd_shift_by_register_family() {
        let enc = |scalar: bool,
                   q: bool,
                   unsigned: bool,
                   size: u32,
                   r: bool,
                   s: bool,
                   rm: u32,
                   rn: u32,
                   rd: u32|
         -> u32 {
            let top = ((q as u32) << 30)
                | ((unsigned as u32) << 29)
                | if scalar { 1u32 << 28 } else { 0 }
                | 0x0E00_0000;
            top | (size << 22)
                | (1 << 21)
                | (rm << 16)
                | ((r as u32) << 12)
                | ((s as u32) << 11)
                | (1 << 14)
                | (1 << 10)
                | (rn << 5)
                | rd
        };
        assert_eq!(
            enc(false, false, true, 2, false, false, 26, 5, 5),
            0x2EBA_44A5
        );
        assert_eq!(
            enc(true, true, false, 3, false, false, 26, 5, 5),
            0x5EFA_44A5
        );
        assert_eq!(
            enc(true, true, false, 0, false, true, 26, 5, 5),
            0x5E3A_4CA5
        );

        // Exact fault: ushl v5.2s, v5.2s, v26.2s (Q=0 clears high half).
        let (state, _) = run_mem(&[0x2EBA_44A5], |state, _| {
            state.v[5] = 0x1234_5678_8000_0001_1122_3344u128;
            state.v[26] = (0xFFu128 << 32) | 1;
        });
        assert_eq!(state.v[5], 0x4000_0000_2244_6688u128);

        // SSHL signed vector: arithmetic right shift and left shift.
        let (state, _) = run_mem(
            &[enc(false, false, false, 2, false, false, 26, 5, 5)],
            |state, _| {
                state.v[5] = u128::from(0x7FFF_FFFF_8000_0000u64) | (1u128 << 96);
                state.v[26] = (1u128 << 32) | 0xFF;
            },
        );
        assert_eq!(state.v[5], 0xFFFF_FFFE_C000_0000u128);

        // Shift amount is clamped to +/- (esize + 1).
        let (state, _) = run_mem(
            &[enc(false, false, false, 2, false, false, 26, 5, 5)],
            |state, _| {
                state.v[5] = u128::from(0x8000_0000_0000_0001u64);
                state.v[26] = (0x9Cu128 << 32) | 0x64;
            },
        );
        assert_eq!(state.v[5], 0xFFFF_FFFF_0000_0000u128);

        // URSHL rounding: add half before the logical right shift.
        let (state, _) = run_mem(
            &[enc(false, false, true, 2, true, false, 26, 5, 5)],
            |state, _| {
                state.v[5] = u128::from(0x8000_0001_0000_0003u64);
                state.v[26] = (0xFFu128 << 32) | 0xFF;
            },
        );
        assert_eq!(state.v[5], 0x4000_0001_0000_0002u128);

        // SRSHL rounding: arithmetic shifts on negative and positive lanes.
        let (state, _) = run_mem(
            &[enc(false, false, false, 2, true, false, 26, 5, 5)],
            |state, _| {
                state.v[5] = u128::from(0x0000_0003_FFFF_FFFD_u64);
                state.v[26] = (0xFFu128 << 32) | 0xFF;
            },
        );
        assert_eq!(state.v[5], 0x0000_0002_FFFF_FFFFu128);

        // UQSHL saturation to unsigned max and non-rounding right shift.
        let (state, _) = run_mem(
            &[enc(false, false, true, 2, false, true, 26, 5, 5)],
            |state, _| {
                state.v[5] = u128::from(0xFFFF_FFFF_8000_0000u64);
                state.v[26] = (0xFFu128 << 32) | 1;
            },
        );
        assert_eq!(state.v[5], 0x7FFF_FFFF_FFFF_FFFFu128);

        // UQSHL zero shifted by clamped huge amount stays zero.
        let (state, _) = run_mem(
            &[enc(false, false, true, 2, false, true, 26, 5, 5)],
            |state, _| {
                state.v[5] = 0;
                state.v[26] = (0x64u128 << 32) | 0x64;
            },
        );
        assert_eq!(state.v[5], 0);

        // SQSHL 4S saturation in all four directions.
        let (state, _) = run_mem(
            &[enc(false, true, false, 2, false, true, 26, 5, 5)],
            |state, _| {
                state.v[5] = 0x0000_0001_FFFF_FFFF_8000_0000_7FFF_FFFFu128;
                state.v[26] = 1 | (1u128 << 32) | (100u128 << 64) | (100u128 << 96);
            },
        );
        assert_eq!(state.v[5], 0x7FFF_FFFF_8000_0000_8000_0000_7FFF_FFFFu128);

        // SQRSHL signed rounding with negative and positive lanes.
        let (state, _) = run_mem(
            &[enc(false, false, false, 2, true, true, 26, 5, 5)],
            |state, _| {
                state.v[5] = u128::from(0x0000_0003_FFFF_FFFD_u64);
                state.v[26] = (0xFFu128 << 32) | 0xFF;
            },
        );
        assert_eq!(state.v[5], 0x0000_0002_FFFF_FFFFu128);

        // UQRSHL rounding and saturation boundary.
        let (state, _) = run_mem(
            &[enc(false, false, true, 2, true, true, 26, 5, 5)],
            |state, _| {
                state.v[5] = u128::from(0xFFFF_FFFF_0000_0003u64);
                state.v[26] = (0xFFu128 << 32) | 0xFF;
            },
        );
        assert_eq!(state.v[5], 0x8000_0000_0000_0002u128);

        // Scalar SSHL D (exact capstone word) zeroes the upper 64 bits.
        let (state, _) = run_mem(&[0x5EFA_44A5], |state, _| {
            state.v[5] = (0xDEADu128 << 64) | u128::from(0x8000_0000_0000_0000u64);
            state.v[26] = 0xFF;
        });
        assert_eq!(state.v[5], 0xC000_0000_0000_0000u128);

        // Scalar USHL D.
        let (state, _) = run_mem(&[0x7EFA_44A5], |state, _| {
            state.v[5] = (0xBEEFu128 << 64) | u128::from(0x8000_0000_0000_0000u64);
            state.v[26] = 0xFF;
        });
        assert_eq!(state.v[5], 0x4000_0000_0000_0000u128);

        // Scalar SRSHL D rounding.
        let word = enc(true, true, false, 3, true, false, 26, 5, 5);
        let (state, _) = run_mem(&[word], |state, _| {
            state.v[5] = 3;
            state.v[26] = 0xFF;
        });
        assert_eq!(state.v[5], 2);

        // Scalar SQSHL byte exact capstone word, saturating 0x7f << 1.
        let (state, _) = run_mem(&[0x5E3A_4CA5], |state, _| {
            state.v[5] = 0x7F | (1u128 << 64);
            state.v[26] = 1;
        });
        assert_eq!(state.v[5], 0x7F);

        // Scalar UQSHL half word, saturating and then wrapping.
        let word = enc(true, true, true, 1, false, true, 26, 5, 5);
        assert_eq!(word, 0x7E7A_4CA5);
        let (state, _) = run_mem(&[word], |state, _| {
            state.v[5] = 0xFFFF;
            state.v[26] = 1;
        });
        assert_eq!(state.v[5], 0xFFFF);
        let (state, _) = run_mem(&[word], |state, _| {
            state.v[5] = 0x1234;
            state.v[26] = 1;
        });
        assert_eq!(state.v[5], 0x2468);

        // Scalar SQSHL D saturates at max and min and clears the high half.
        let word = enc(true, true, false, 3, false, true, 26, 5, 5);
        assert_eq!(word, 0x5EFA_4CA5);
        let (state, _) = run_mem(&[word], |state, _| {
            state.v[5] = (1u128 << 64) | u128::from(0x7FFF_FFFF_FFFF_FFFFu64);
            state.v[26] = 1;
        });
        assert_eq!(state.v[5], 0x7FFF_FFFF_FFFF_FFFFu128);
        let (state, _) = run_mem(&[word], |state, _| {
            state.v[5] = u128::from(0x8000_0000_0000_0000u64);
            state.v[26] = 1;
        });
        assert_eq!(state.v[5], 0x8000_0000_0000_0000u128);

        // Scalar SQRSHL byte rounding of -3 >> 1 -> -1.
        let word = enc(true, true, false, 0, true, true, 26, 5, 5);
        assert_eq!(word, 0x5E3A_5CA5);
        let (state, _) = run_mem(&[word], |state, _| {
            state.v[5] = 0xFD;
            state.v[26] = 0xFF;
        });
        assert_eq!(state.v[5], 0xFF);

        assert_unsupported(0x0EFA_44A5); // vector 8D? size=3 with Q=0
        assert_unsupported(0x1EFA_44A5); // scalar encoding without bit30
        assert_unsupported(0x5EBA_44A5); // scalar non-saturating narrow size
        assert_unsupported(0x1E3A_4CA5); // scalar saturating without bit30
        assert_unsupported(0x2EBA_44A5 & !(1 << 14));
        assert_unsupported(0x2EBA_44A5 & !(1 << 10));
    }

    #[test]
    fn simd_shift_by_immediate() {
        let enc = |scalar: bool, q: u32, u: u32, imm6: u32, op: u32, rn: u32, rd: u32| -> u32 {
            let mut word = (imm6 << 16) | (op << 12) | (1 << 10) | (rn << 5) | rd;
            if scalar {
                word |= (1 << 30) | (1 << 28) | (0xF << 24);
            } else {
                word |= (q << 30) | (0xF << 24);
            }
            word |= u << 29;
            word
        };
        let run_with = |word: u32, input: u128, dest: u128| -> u128 {
            let (state, _) = run_mem(&[word], |state, _| {
                state.v[1] = input;
                state.v[2] = dest;
            });
            state.v[2]
        };
        let repeat = |byte: u8| -> u128 { u128::from_le_bytes([byte; 16]) };

        // Exact Nix word: ushr d25, d29, #32.
        assert_eq!(enc(true, 1, 1, 0x60, 0, 29, 25), 0x7F60_07B9);
        let (state, _) = run_mem(&[0x7F60_07B9], |state, _| {
            state.v[29] = u128::from(0xAAAA_BBBB_CCCC_DDDDu64)
                | (u128::from(0xDEAD_BEEFu64) << 64);
        });
        assert_eq!(state.v[25], u128::from(0xAAAA_BBBBu64));

        // Exact scalar SSHR and exact vector USHR 2D.
        assert_eq!(enc(true, 0, 0, 0x60, 0, 29, 25), 0x5F60_07B9);
        let (state, _) = run_mem(&[0x5F60_07B9], |state, _| {
            state.v[29] = u128::from(0x8000_0000_0000_0000u64)
                | (u128::from(0x1234_5678u64) << 64);
        });
        assert_eq!(state.v[25], u128::from(0xFFFF_FFFF_8000_0000u64));
        assert_eq!(enc(false, 1, 1, 0x60, 0, 29, 25), 0x6F60_07B9);
        let (state, _) = run_mem(&[0x6F60_07B9], |state, _| {
            state.v[29] = u128::from(0x1122_3344_5566_7788u64)
                | (u128::from(0x99AA_BBCC_DDEE_FF00u64) << 64);
        });
        assert_eq!(
            state.v[25],
            u128::from(0x0000_0000_1122_3344u64)
                | (u128::from(0x0000_0000_99AA_BBCCu64) << 64)
        );

        // Scalar non-rounding and rounding shifts, including negative values.
        assert_eq!(
            run_with(
                enc(true, 0, 1, 0x7F, 0, 1, 2),
                u128::from(3u64),
                0,
            ),
            1
        );
        assert_eq!(
            run_with(
                enc(true, 0, 1, 0x7F, 0, 1, 2),
                u128::from(u64::MAX),
                0,
            ),
            u128::from(0x7FFF_FFFF_FFFF_FFFFu64)
        );
        assert_eq!(
            run_with(
                enc(true, 0, 0, 0x7F, 0, 1, 2),
                u128::from(3u64),
                0,
            ),
            1
        );
        assert_eq!(
            run_with(
                enc(true, 0, 0, 0x7F, 0, 1, 2),
                u128::from((-3i64) as u64),
                0,
            ),
            u128::from((-2i64) as u64)
        );
        assert_eq!(
            run_with(
                enc(true, 0, 1, 0x7F, 2, 1, 2),
                u128::from(3u64),
                0,
            ),
            2
        );
        assert_eq!(
            run_with(
                enc(true, 0, 1, 0x7F, 2, 1, 2),
                u128::from(u64::MAX),
                0,
            ),
            u128::from(0x8000_0000_0000_0000u64)
        );
        assert_eq!(
            run_with(
                enc(true, 0, 0, 0x7F, 2, 1, 2),
                u128::from((-3i64) as u64),
                0,
            ),
            u128::from(u64::MAX)
        );
        assert_eq!(
            run_with(
                enc(true, 0, 0, 0x7F, 2, 1, 2),
                u128::from((-1i64) as u64),
                0,
            ),
            0
        );
        assert_eq!(
            run_with(
                enc(true, 0, 1, 0x7F, 2, 1, 2),
                u128::from(3u64),
                0,
            ),
            2
        );

        // Accumulate forms wrap within the 64-bit lane.
        assert_eq!(
            run_with(
                enc(true, 0, 1, 0x7F, 1, 1, 2),
                u128::from(u64::MAX),
                5,
            ),
            u128::from(0x8000_0000_0000_0004u64)
        );
        assert_eq!(
            run_with(
                enc(true, 0, 0, 0x7F, 1, 1, 2),
                u128::from((-3i64) as u64),
                5,
            ),
            3
        );
        assert_eq!(
            run_with(
                enc(true, 0, 1, 0x7F, 3, 1, 2),
                u128::from(3u64),
                u128::from(u64::MAX),
            ),
            1
        );
        assert_eq!(
            run_with(
                enc(true, 0, 0, 0x7F, 3, 1, 2),
                u128::from((-3i64) as u64),
                4,
            ),
            3
        );

        // SRI keeps the upper destination bits; shift 64 keeps all of them.
        assert_eq!(
            run_with(
                enc(true, 0, 1, 0x7C, 4, 1, 2),
                u128::from(0x1234_5678_9ABC_DEF0u64),
                u128::from(u64::MAX),
            ),
            u128::from(0xF123_4567_89AB_CDEFu64)
        );
        assert_eq!(
            run_with(
                enc(true, 0, 1, 0x40, 4, 1, 2),
                u128::from(0x1234_5678_9ABC_DEF0u64),
                u128::from(0xDEAD_BEEF_1234_5678u64),
            ),
            u128::from(0xDEAD_BEEF_1234_5678u64)
        );

        // SHL/SLI edge shifts 0 and 4, plus wraparound.
        assert_eq!(
            run_with(enc(true, 0, 0, 0x40, 5, 1, 2), 0x123, 0),
            0x123
        );
        assert_eq!(
            run_with(enc(true, 0, 0, 0x44, 5, 1, 2), 0x1234, 0),
            0x12340
        );
        assert_eq!(
            run_with(
                enc(true, 0, 0, 0x44, 5, 1, 2),
                u128::from(0xF000_0000_0000_0000u64),
                0,
            ),
            0
        );
        assert_eq!(
            run_with(enc(true, 0, 1, 0x40, 5, 1, 2), 0x1234, 0xAAAA),
            0x1234
        );
        assert_eq!(
            run_with(
                enc(true, 0, 1, 0x44, 5, 1, 2),
                u128::from(0x1234_5678_9ABC_DEF0u64),
                u128::from(0xAAAA_AAAA_AAAA_AAAAu64),
            ),
            u128::from(0x2345_6789_ABCD_EF0Au64)
        );

        // Saturating shifts for signed and unsigned lanes.
        assert_eq!(
            run_with(
                enc(true, 0, 1, 0x44, 6, 1, 2),
                u128::from(0x0FFF_FFFF_FFFF_FFFFu64),
                0,
            ),
            u128::from(0xFFFF_FFFF_FFFF_FFF0u64)
        );
        assert_eq!(
            run_with(
                enc(true, 0, 1, 0x44, 6, 1, 2),
                u128::from(0x1000_0000_0000_0000u64),
                0,
            ),
            u128::from(u64::MAX)
        );
        assert_eq!(
            run_with(
                enc(true, 0, 1, 0x44, 6, 1, 2),
                u128::from(u64::MAX),
                0,
            ),
            0
        );
        assert_eq!(
            run_with(
                enc(true, 0, 0, 0x44, 7, 1, 2),
                u128::from(0x7FFF_FFFF_FFFF_FFFFu64),
                0,
            ),
            u128::from(0x7FFF_FFFF_FFFF_FFFFu64)
        );
        assert_eq!(
            run_with(
                enc(true, 0, 0, 0x44, 7, 1, 2),
                u128::from(0x8000_0000_0000_0000u64),
                0,
            ),
            u128::from(0x8000_0000_0000_0000u64)
        );
        assert_eq!(
            run_with(
                enc(true, 0, 0, 0x44, 7, 1, 2),
                u128::from(0x123u64),
                0,
            ),
            0x1230
        );
        assert_eq!(
            run_with(
                enc(true, 0, 1, 0x44, 7, 1, 2),
                u128::from(0x123u64),
                0,
            ),
            0x1230
        );
        assert_eq!(
            run_with(
                enc(true, 0, 1, 0x44, 7, 1, 2),
                u128::from(0x1000_0000_0000_0000u64),
                0,
            ),
            u128::from(u64::MAX)
        );
        assert_eq!(
            run_with(
                enc(true, 0, 1, 0x44, 7, 1, 2),
                u128::from(u64::MAX),
                0,
            ),
            u128::from(u64::MAX)
        );

        // Destination and source may be the same register.
        let (state, _) = run_mem(&[enc(true, 0, 1, 0x7C, 1, 5, 5)], |state, _| {
            state.v[5] = 0x10;
        });
        assert_eq!(state.v[5], 0x11);

        // Vector 8-bit USHR/SSHR, Q=1 (16 lanes).
        let input_bytes = [
            0x01u8, 0x8F, 0xF0, 0x80, 0x7F, 0x10, 0x0F, 0xFF, 0x12, 0x34, 0x56, 0x78, 0x9A,
            0xBC, 0xDE, 0xF0,
        ];
        let ushr_bytes = [
            0x00u8, 0x08, 0x0F, 0x08, 0x07, 0x01, 0x00, 0x0F, 0x01, 0x03, 0x05, 0x07, 0x09,
            0x0B, 0x0D, 0x0F,
        ];
        let sshr_bytes = [
            0x00u8, 0xF8, 0xFF, 0xF8, 0x07, 0x01, 0x00, 0xFF, 0x01, 0x03, 0x05, 0x07, 0xF9,
            0xFB, 0xFD, 0xFF,
        ];
        assert_eq!(
            run_with(
                enc(false, 1, 1, 0x0C, 0, 1, 2),
                u128::from_le_bytes(input_bytes),
                0,
            ),
            u128::from_le_bytes(ushr_bytes)
        );
        assert_eq!(
            run_with(
                enc(false, 1, 0, 0x0C, 0, 1, 2),
                u128::from_le_bytes(input_bytes),
                0,
            ),
            u128::from_le_bytes(sshr_bytes)
        );
        let urshr_bytes = [
            0x00u8, 0x09, 0x0F, 0x08, 0x08, 0x01, 0x01, 0x10, 0x01, 0x03, 0x05, 0x08, 0x0A,
            0x0C, 0x0E, 0x0F,
        ];
        let srshr_bytes = [
            0x00u8, 0xF9, 0xFF, 0xF8, 0x08, 0x01, 0x01, 0x00, 0x01, 0x03, 0x05, 0x08, 0xFA,
            0xFC, 0xFE, 0xFF,
        ];
        assert_eq!(
            run_with(
                enc(false, 1, 1, 0x0C, 2, 1, 2),
                u128::from_le_bytes(input_bytes),
                0,
            ),
            u128::from_le_bytes(urshr_bytes)
        );
        assert_eq!(
            run_with(
                enc(false, 1, 0, 0x0C, 2, 1, 2),
                u128::from_le_bytes(input_bytes),
                0,
            ),
            u128::from_le_bytes(srshr_bytes)
        );

        // Vector accumulate forms, including lane wraparound.
        assert_eq!(
            run_with(
                enc(false, 1, 1, 0x0C, 1, 1, 2),
                repeat(0x1F),
                repeat(0xFE),
            ),
            repeat(0xFF)
        );
        assert_eq!(
            run_with(
                enc(false, 1, 0, 0x0C, 3, 1, 2),
                repeat(0x1F),
                repeat(0xFE),
            ),
            repeat(0x00)
        );
        assert_eq!(
            run_with(
                enc(false, 1, 1, 0x0C, 3, 1, 2),
                repeat(0x08),
                repeat(0xFE),
            ),
            repeat(0xFF)
        );

        // Vector SRI/SLI keep the low destination bit(s) or high bits.
        assert_eq!(
            run_with(
                enc(false, 1, 1, 0x0C, 4, 1, 2),
                repeat(0xAB),
                repeat(0xCD),
            ),
            repeat(0xCA)
        );
        assert_eq!(
            run_with(
                enc(false, 1, 1, 0x0C, 5, 1, 2),
                repeat(0x12),
                repeat(0xCD),
            ),
            repeat(0x2D)
        );

        // Vector SHL with Q=0 clears the upper 64 bits.
        assert_eq!(
            run_with(
                enc(false, 0, 0, 0x0C, 5, 1, 2),
                u128::from_le_bytes(input_bytes),
                u128::MAX,
            ),
            u128::from_le_bytes([
                0x10, 0xF0, 0x00, 0x00, 0xF0, 0x00, 0xF0, 0xF0, 0, 0, 0, 0, 0, 0, 0, 0,
            ])
        );

        // Vector 16-bit Q=0 SSHR clears upper lanes.
        assert_eq!(
            run_with(
                enc(false, 0, 0, 0x14, 0, 1, 2),
                u128::from_le_bytes([
                    0x01, 0x00, 0x00, 0x80, 0x00, 0x40, 0xFF, 0xFF, 0xAA, 0xAA, 0xAA, 0xAA,
                    0xAA, 0xAA, 0xAA, 0xAA,
                ]),
                u128::MAX,
            ),
            u128::from_le_bytes([
                0x00, 0x00, 0xF8, 0xFF, 0x04, 0x00, 0xFF, 0xFF, 0, 0, 0, 0, 0, 0, 0, 0,
            ])
        );

        // Vector 32-bit Q=1 USHR.
        let mut input32 = 0u128;
        let mut expected32 = 0u128;
        for (i, value) in [0x1234_5678u32, 0xFFFF_FFFF, 0x8000_0000, 0x0102_0304]
            .into_iter()
            .enumerate()
        {
            input32 |= u128::from(value) << (i * 32);
            expected32 |= u128::from(value >> 24) << (i * 32);
        }
        assert_eq!(
            run_with(enc(false, 1, 1, 0x28, 0, 1, 2), input32, 0),
            expected32
        );

        // Vector saturating shifts for 8-bit lanes.
        let sat_in = [
            0x01u8, 0x08, 0x0F, 0x10, 0x7F, 0x80, 0xFF, 0x00,
        ];
        let mut sqshlu_in = 0u128;
        let mut sqshlu_out = 0u128;
        let mut sqshl_out = 0u128;
        let mut uqshl_out = 0u128;
        for i in 0..16 {
            let value = sat_in[i % 8];
            sqshlu_in |= u128::from(value) << (i * 8);
            let signed = i32::from(value as i8);
            let sqshlu = if signed < 0 {
                0u8
            } else {
                (signed << 4).min(0xFF) as u8
            };
            let sqshl = (signed << 4).clamp(-128, 127) as u8;
            let uqshl = (u16::from(value) << 4).min(0xFF) as u8;
            sqshlu_out |= u128::from(sqshlu) << (i * 8);
            sqshl_out |= u128::from(sqshl) << (i * 8);
            uqshl_out |= u128::from(uqshl) << (i * 8);
        }
        assert_eq!(
            run_with(
                enc(false, 1, 1, 0x0C, 6, 1, 2),
                sqshlu_in,
                0,
            ),
            sqshlu_out
        );
        assert_eq!(
            run_with(
                enc(false, 1, 0, 0x0C, 7, 1, 2),
                sqshlu_in,
                0,
            ),
            sqshl_out
        );
        assert_eq!(
            run_with(
                enc(false, 1, 1, 0x0C, 7, 1, 2),
                sqshlu_in,
                0,
            ),
            uqshl_out
        );

        // Reserved/invalid encodings and RESERVED 64-bit Q=0.
        assert_unsupported(0x5F60_47B9); // scalar op4 with U=0
        assert_unsupported(0x5F60_67B9); // scalar op6 with U=0
        assert_unsupported(0x4F60_47B9); // vector op4 with U=0
        assert_unsupported(0x4F60_67B9); // vector op6 with U=0
        assert_unsupported(0x0F60_07B9); // vector 2D with Q=0
    }

    #[test]
    fn simd_load_store_single_structure() {
        // Exact word Nix executes: ld1 {v30.b}[1], [x1]
        let initial = u128::from_le_bytes([
            1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16,
        ]);
        let (state, _) = run_mem(&[0x0D40_043E], |state, space| {
            state.x[1] = 0x8000;
            state.v[30] = initial;
            space.write(0x8000, &[0xAB]).unwrap();
        });
        let mut expected = initial.to_le_bytes();
        expected[1] = 0xAB;
        assert_eq!(state.v[30], u128::from_le_bytes(expected));

        // st1 {v30.b}[1], [x1] stores only the selected lane.
        let (_, space) = run_mem(&[0x0D00_043E], |state, space| {
            state.x[1] = 0x8000;
            state.v[30] = initial;
            space.write(0x8000, &[0xAA, 0xBB]).unwrap();
        });
        let mut bytes = [0u8; 2];
        space.read(0x8000, &mut bytes).unwrap();
        assert_eq!(bytes, [2, 0xBB]);

        // 16-bit lane 5: size bit10 stays zero while bit11 is part of the index.
        let (state, _) = run_mem(&[0x4D40_4820], |state, space| {
            state.x[1] = 0x8000;
            state.v[0] = u128::MAX;
            space.write(0x8000, &[0x34, 0x12]).unwrap();
        });
        let mask = u128::from(0xFFFFu16) << (5 * 16);
        assert_eq!(state.v[0], (u128::MAX & !mask) | (u128::from(0x1234u16) << 80));

        // 32-bit lanes indexed by Q:S.
        for (word, index, value) in [
            (0x4D40_8021u32, 2usize, 0x1122_3344u32),
            (0x4D40_9021u32, 3usize, 0x5566_7788u32),
        ] {
            let (state, _) = run_mem(&[word], |state, space| {
                state.x[1] = 0x8000;
                state.v[1] = u128::MAX;
                space.write(0x8000, &value.to_le_bytes()).unwrap();
            });
            let mask = u128::from(u32::MAX) << (index * 32);
            assert_eq!(
                state.v[1],
                (u128::MAX & !mask) | (u128::from(value) << (index * 32))
            );
        }

        // 64-bit lane 1 load and lane 0 store.
        let value64 = 0x0123_4567_89AB_CDEFu64;
        let (state, _) = run_mem(&[0x4D40_8422], |state, space| {
            state.x[1] = 0x8000;
            state.v[2] = u128::MAX;
            space.write(0x8000, &value64.to_le_bytes()).unwrap();
        });
        assert_eq!(
            state.v[2],
            u128::from(u64::MAX) | (u128::from(value64) << 64)
        );
        let (_, space) = run_mem(&[0x0D00_8422], |state, space| {
            state.x[1] = 0x8000;
            state.v[2] = u128::from(value64) | (u128::from(u64::MAX) << 64);
            space.write(0x8000, &[0u8; 16]).unwrap();
        });
        let mut stored = [0u8; 16];
        space.read(0x8000, &mut stored).unwrap();
        assert_eq!(&stored[..8], &value64.to_le_bytes());
        assert_eq!(&stored[8..], &[0u8; 8]);

        // Post-index immediate form: offset is selem * element bytes.
        let (state, _) = run_mem(&[0x0DDF_0020], |state, space| {
            state.x[1] = 0x8000;
            space.write(0x8000, &[0x7E]).unwrap();
        });
        assert_eq!(state.v[0], 0x7E);
        assert_eq!(state.x[1], 0x8001);

        let (state, _) = run_mem(&[0x0DFF_003F], |state, space| {
            state.x[1] = 0x8000;
            space.write(0x8000, &[0x11, 0x22, 0x33]).unwrap();
        });
        assert_eq!(state.v[31], 0x11);
        assert_eq!(state.v[0], 0x22);
        assert_eq!(state.x[1], 0x8002);

        // Post-index register form uses Xm directly, without scaling.
        let (state, _) = run_mem(&[0x0DC2_0020], |state, space| {
            state.x[1] = 0x8000;
            state.x[2] = 3;
            space.write(0x8000, &[0x99]).unwrap();
        });
        assert_eq!(state.v[0], 0x99);
        assert_eq!(state.x[1], 0x8003);

        // LD2/ST2, LD3/ST3, LD4/ST4: one lane in consecutive registers.
        let (state, _) = run_mem(&[0x0D60_043E], |state, space| {
            state.x[1] = 0x8000;
            state.v[30] = u128::MAX;
            state.v[31] = u128::MAX;
            space.write(0x8000, &[0xA1, 0xA2, 0xA3]).unwrap();
        });
        assert_eq!(state.v[30], (u128::MAX & !(0xFFu128 << 8)) | (0xA1u128 << 8));
        assert_eq!(state.v[31], (u128::MAX & !(0xFFu128 << 8)) | (0xA2u128 << 8));

        let (_, space) = run_mem(&[0x0D20_043E], |state, space| {
            state.x[1] = 0x8000;
            state.v[30] = 0x11u128 << 8;
            state.v[31] = 0x22u128 << 8;
            space.write(0x8000, &[0u8; 3]).unwrap();
        });
        let mut bytes = [0u8; 3];
        space.read(0x8000, &mut bytes).unwrap();
        assert_eq!(bytes, [0x11, 0x22, 0]);

        let (state, _) = run_mem(&[0x0D40_243E], |state, space| {
            state.x[1] = 0x8000;
            state.v[30] = 0;
            state.v[31] = 0;
            state.v[0] = 0;
            space.write(0x8000, &[0xB1, 0xB2, 0xB3]).unwrap();
        });
        assert_eq!(state.v[30], 0xB1u128 << 8);
        assert_eq!(state.v[31], 0xB2u128 << 8);
        assert_eq!(state.v[0], 0xB3u128 << 8);

        let (_, space) = run_mem(&[0x0D00_243E], |state, space| {
            state.x[1] = 0x8000;
            state.v[30] = 0xC1u128 << 8;
            state.v[31] = 0xC2u128 << 8;
            state.v[0] = 0xC3u128 << 8;
            space.write(0x8000, &[0u8; 3]).unwrap();
        });
        let mut bytes = [0u8; 3];
        space.read(0x8000, &mut bytes).unwrap();
        assert_eq!(bytes, [0xC1, 0xC2, 0xC3]);

        let (state, _) = run_mem(&[0x0D60_243E], |state, space| {
            state.x[1] = 0x8000;
            state.v[30] = 0;
            state.v[31] = 0;
            state.v[0] = 0;
            state.v[1] = 0;
            space.write(0x8000, &[0xD1, 0xD2, 0xD3, 0xD4]).unwrap();
        });
        assert_eq!(state.v[30], 0xD1u128 << 8);
        assert_eq!(state.v[31], 0xD2u128 << 8);
        assert_eq!(state.v[0], 0xD3u128 << 8);
        assert_eq!(state.v[1], 0xD4u128 << 8);

        let (_, space) = run_mem(&[0x0D20_243E], |state, space| {
            state.x[1] = 0x8000;
            state.v[30] = 0xE1u128 << 8;
            state.v[31] = 0xE2u128 << 8;
            state.v[0] = 0xE3u128 << 8;
            state.v[1] = 0xE4u128 << 8;
            space.write(0x8000, &[0u8; 4]).unwrap();
        });
        let mut bytes = [0u8; 4];
        space.read(0x8000, &mut bytes).unwrap();
        assert_eq!(bytes, [0xE1, 0xE2, 0xE3, 0xE4]);

        // Load-and-replicate forms for every element size and Q variant.
        let (state, _) = run_mem(&[0x4D40_C020], |state, space| {
            state.x[1] = 0x8000;
            state.v[0] = 0;
            space.write(0x8000, &[0x5A]).unwrap();
        });
        assert_eq!(state.v[0], u128::from_le_bytes([0x5A; 16]));
        let (state, _) = run_mem(&[0x0D40_C020], |state, space| {
            state.x[1] = 0x8000;
            state.v[0] = u128::MAX;
            space.write(0x8000, &[0x5A]).unwrap();
        });
        assert_eq!(state.v[0], u128::from(0x5A5A_5A5A_5A5A_5A5Au64));

        let (state, _) = run_mem(&[0x4D40_C420], |state, space| {
            state.x[1] = 0x8000;
            space.write(0x8000, &0x1234u16.to_le_bytes()).unwrap();
        });
        let half = u128::from_le_bytes([0x34, 0x12].repeat(8).try_into().unwrap());
        assert_eq!(state.v[0], half);
        let (state, _) = run_mem(&[0x4D40_C820], |state, space| {
            state.x[1] = 0x8000;
            space.write(0x8000, &0x89AB_CDEFu32.to_le_bytes()).unwrap();
        });
        let word = u128::from_le_bytes([0xEF, 0xCD, 0xAB, 0x89].repeat(4).try_into().unwrap());
        assert_eq!(state.v[0], word);

        let (state, _) = run_mem(&[0x4D40_CC20], |state, space| {
            state.x[1] = 0x8000;
            space.write(0x8000, &0x0123_4567_89AB_CDEFu64.to_le_bytes()).unwrap();
        });
        assert_eq!(
            state.v[0],
            u128::from(0x0123_4567_89AB_CDEFu64)
                | (u128::from(0x0123_4567_89AB_CDEFu64) << 64)
        );

        let (state, _) = run_mem(&[0x4D60_C03E], |state, space| {
            state.x[1] = 0x8000;
            space.write(0x8000, &[0x11, 0x22]).unwrap();
        });
        assert_eq!(state.v[30], u128::from_le_bytes([0x11; 16]));
        assert_eq!(state.v[31], u128::from_le_bytes([0x22; 16]));
        let (state, _) = run_mem(&[0x4D40_E03E], |state, space| {
            state.x[1] = 0x8000;
            space.write(0x8000, &[1, 2, 3]).unwrap();
        });
        assert_eq!(state.v[30], u128::from_le_bytes([1; 16]));
        assert_eq!(state.v[31], u128::from_le_bytes([2; 16]));
        assert_eq!(state.v[0], u128::from_le_bytes([3; 16]));
        let (state, _) = run_mem(&[0x4D60_E03E], |state, space| {
            state.x[1] = 0x8000;
            space.write(0x8000, &[1, 2, 3, 4]).unwrap();
        });
        assert_eq!(state.v[30], u128::from_le_bytes([1; 16]));
        assert_eq!(state.v[31], u128::from_le_bytes([2; 16]));
        assert_eq!(state.v[0], u128::from_le_bytes([3; 16]));
        assert_eq!(state.v[1], u128::from_le_bytes([4; 16]));

        let (state, _) = run_mem(&[0x4DDF_C020], |state, space| {
            state.x[1] = 0x8000;
            space.write(0x8000, &[0x77]).unwrap();
        });
        assert_eq!(state.v[0], u128::from_le_bytes([0x77; 16]));
        assert_eq!(state.x[1], 0x8001);
        let (state, _) = run_mem(&[0x4DC2_C020], |state, space| {
            state.x[1] = 0x8000;
            state.x[2] = 5;
            space.write(0x8000, &[0x77]).unwrap();
        });
        assert_eq!(state.v[0], u128::from_le_bytes([0x77; 16]));
        assert_eq!(state.x[1], 0x8005);

        // Invalid encodings: store-replicate, S set on replicate, illegal
        // size/index fields, and nonzero Rm on a no-offset encoding.
        assert_unsupported(0x4D00_C020);
        assert_unsupported(0x4D40_D020);
        assert_unsupported(0x4D40_4420);
        assert_unsupported(0x4D40_8820);
        assert_unsupported(0x4D40_8C20);
        assert_unsupported(0x4D40_9420);
        assert_unsupported(0x0D41_0020);
        assert_unsupported(0x0D50_0020);
    }

    #[test]
    fn simd_ext() {
        let lo_bytes = [
            0x00, 0x01, 0x02, 0x03, 0x04, 0x05, 0x06, 0x07, 0x08, 0x09, 0x0A,
            0x0B, 0x0C, 0x0D, 0x0E, 0x0F,
        ];
        let hi_bytes = [
            0x80, 0x81, 0x82, 0x83, 0x84, 0x85, 0x86, 0x87, 0x88, 0x89, 0x8A,
            0x8B, 0x8C, 0x8D, 0x8E, 0x8F,
        ];
        let lo = u128::from_le_bytes(lo_bytes);
        let hi = u128::from_le_bytes(hi_bytes);

        // ext v0.16b, v1.16b, v29.16b, #8 — exact Nix encoding.
        let (state, _) = run_mem(&[0x6E1D_4020], |state, _| {
            state.v[1] = lo;
            state.v[29] = hi;
        });
        let expected = u128::from_le_bytes([
            lo_bytes[8], lo_bytes[9], lo_bytes[10], lo_bytes[11], lo_bytes[12],
            lo_bytes[13], lo_bytes[14], lo_bytes[15], hi_bytes[0], hi_bytes[1],
            hi_bytes[2], hi_bytes[3], hi_bytes[4], hi_bytes[5], hi_bytes[6],
            hi_bytes[7],
        ]);
        assert_eq!(state.v[0], expected);

        // Edge byte positions for 16B: 0 returns Vn, 1 shifts by one byte,
        // 15 keeps one byte of Vn followed by the first 15 bytes of Vm.
        let (state, _) = run_mem(&[0x6E1D_0020], |state, _| {
            state.v[1] = lo;
            state.v[29] = hi;
        });
        assert_eq!(state.v[0], lo);

        let (state, _) = run_mem(&[0x6E1D_0820], |state, _| {
            state.v[1] = lo;
            state.v[29] = hi;
        });
        let expected = (lo >> 8) | (hi << 120);
        assert_eq!(state.v[0], expected);

        let (state, _) = run_mem(&[0x6E1D_7820], |state, _| {
            state.v[1] = lo;
            state.v[29] = hi;
        });
        let expected = (lo >> 120) | (hi << 8);
        assert_eq!(state.v[0], expected);

        // Q=0 forms read only the low 64 bits and zero the upper 64 bits.
        let (state, _) = run_mem(&[0x2E1D_1820], |state, _| {
            state.v[1] = lo;
            state.v[29] = hi;
            state.v[0] = u128::MAX;
        });
        let expected = u128::from(u64::from_le_bytes([
            0x03, 0x04, 0x05, 0x06, 0x07, 0x80, 0x81, 0x82,
        ]));
        assert_eq!(state.v[0], expected);

        let (state, _) = run_mem(&[0x2E1D_0020], |state, _| {
            state.v[1] = lo;
            state.v[29] = hi;
            state.v[0] = u128::MAX;
        });
        assert_eq!(state.v[0], u128::from(lo as u64));

        let (state, _) = run_mem(&[0x2E1D_3820], |state, _| {
            state.v[1] = lo;
            state.v[29] = hi;
            state.v[0] = u128::MAX;
        });
        let expected = u128::from(u64::from_le_bytes([
            0x07, 0x80, 0x81, 0x82, 0x83, 0x84, 0x85, 0x86,
        ]));
        assert_eq!(state.v[0], expected);

        // V31 as a vector source is addressable.
        let (state, _) = run_mem(&[0x6E1F_4020], |state, _| {
            state.v[1] = lo;
            state.v[31] = hi;
        });
        let expected = (lo >> 64) | (hi << 64);
        assert_eq!(state.v[0], expected);

        // Destination aliasing either source reads both sources first.
        let (state, _) = run_mem(&[0x6E1D_4021], |state, _| {
            state.v[1] = lo;
            state.v[29] = hi;
        });
        let expected = (lo >> 64) | (hi << 64);
        assert_eq!(state.v[1], expected);

        let (state, _) = run_mem(&[0x6E1D_403D], |state, _| {
            state.v[1] = lo;
            state.v[29] = hi;
        });
        let expected = (lo >> 64) | (hi << 64);
        assert_eq!(state.v[29], expected);

        // Q=0 forbids imm4[3] == 1.
        assert_unsupported(0x2E1D_4020);
        assert_unsupported(0x2E1D_7820);
    }

    #[test]
    fn simd_three_same_cmtst_cmeq_register() {
        // cmtst v30.2d, v30.2d, v30.2d — exact Nix encoding.
        let (state, _) = run_mem(&[0x4EFE_8FDE], |state, _| {
            state.v[30] = u128::from(1u64) << 64;
        });
        assert_eq!(state.v[30], u128::from(u64::MAX) << 64);

        // cmeq v31.2d, v31.2d, v24.2d — exact follow-on Nix encoding.
        let (state, _) = run_mem(&[0x6EF8_8FFF], |state, _| {
            state.v[31] = u128::from(0x1111_2222_3333_4444u64)
                | (u128::from(0x5555_6666_7777_8888u64) << 64);
            state.v[24] = u128::from(0x1111_2222_3333_4444u64)
                | (u128::from(0x9999_AAAA_BBBB_CCCCu64) << 64);
        });
        assert_eq!(state.v[31], u128::from(u64::MAX));

        // cmtst v1.4s, v2.4s, v3.4s
        let (state, _) = run_mem(&[0x4EA3_8C41], |state, _| {
            state.v[2] = u128::from(1u64)
                | (u128::from(2u64) << 32)
                | (u128::from(3u64) << 64)
                | (u128::from(4u64) << 96);
            state.v[3] = u128::from(4u64)
                | (u128::from(0u64) << 32)
                | (u128::from(7u64) << 64)
                | (u128::from(8u64) << 96);
        });
        assert_eq!(state.v[1], u128::from(0xFFFF_FFFFu64) << 64);

        // cmeq v1.4s, v2.4s, v3.4s
        let (state, _) = run_mem(&[0x6EA3_8C41], |state, _| {
            state.v[2] = u128::from(1u64)
                | (u128::from(2u64) << 32)
                | (u128::from(3u64) << 64)
                | (u128::from(4u64) << 96);
            state.v[3] = u128::from(1u64)
                | (u128::from(9u64) << 32)
                | (u128::from(3u64) << 64)
                | (u128::from(0u64) << 96);
        });
        assert_eq!(
            state.v[1],
            u128::from(0xFFFF_FFFFu64) | (u128::from(0xFFFF_FFFFu64) << 64)
        );

        // 8H forms (Q=1) exercise 16-bit lanes.
        let half_src = |values: &[u16; 8]| -> u128 {
            let mut v = 0u128;
            for (i, value) in values.iter().enumerate() {
                v |= u128::from(*value) << (i * 16);
            }
            v
        };
        let (state, _) = run_mem(&[0x4E63_8C41], |state, _| {
            state.v[2] = half_src(&[1, 2, 3, 4, 5, 6, 7, 8]);
            state.v[3] = half_src(&[0, 2, 0, 4, 0, 6, 0, 8]);
        });
        assert_eq!(state.v[1], 0xFFFF_0000_FFFF_0000_FFFF_0000_FFFF_0000u128);

        let (state, _) = run_mem(&[0x6E63_8C41], |state, _| {
            state.v[2] = half_src(&[1, 2, 3, 4, 5, 6, 7, 8]);
            state.v[3] = half_src(&[0, 2, 0, 4, 0, 6, 0, 8]);
        });
        assert_eq!(state.v[1], 0xFFFF_0000_FFFF_0000_FFFF_0000_FFFF_0000u128);

        // Q=0 8B forms zero the upper 64 bits.
        let (state, _) = run_mem(&[0x0E23_8C41], |state, _| {
            state.v[2] = u128::from_le_bytes([
                0, 1, 0, 3, 4, 0, 6, 7, 0, 0, 0, 0, 0, 0, 0, 0,
            ]);
            state.v[3] = u128::from_le_bytes([
                0, 0, 2, 3, 0, 5, 6, 0, 0, 0, 0, 0, 0, 0, 0, 0,
            ]);
            state.v[1] = u128::MAX;
        });
        let expected = u64::from_le_bytes([0, 0, 0, 0xFF, 0, 0, 0xFF, 0]);
        assert_eq!(state.v[1], u128::from(expected));

        let (state, _) = run_mem(&[0x2E23_8C41], |state, _| {
            state.v[2] = u128::from_le_bytes([
                1, 2, 3, 4, 5, 6, 7, 8, 0, 0, 0, 0, 0, 0, 0, 0,
            ]);
            state.v[3] = u128::from_le_bytes([
                1, 0, 3, 0, 5, 0, 7, 0, 0, 0, 0, 0, 0, 0, 0, 0,
            ]);
            state.v[1] = u128::MAX;
        });
        let expected = u64::from_le_bytes([0xFF, 0, 0xFF, 0, 0xFF, 0, 0xFF, 0]);
        assert_eq!(state.v[1], u128::from(expected));

        // 64-bit lanes with Q=0 are reserved.
        assert_unsupported(0x0EFE_8FDE);
        assert_unsupported(0x2EF8_8FFF);
    }

    #[test]
    fn simd_three_same_logical() {
        let exact_n = u128::from_le_bytes([
            0xFF, 0x00, 0xAA, 0x55, 0x0F, 0xF0, 0x12, 0x34, 0x80, 0x7F, 0x01,
            0xFE, 0x55, 0xAA, 0x33, 0xCC,
        ]);
        let exact_m = u128::from_le_bytes([
            0x0F, 0xF0, 0x00, 0xFF, 0xAA, 0x55, 0x12, 0x34, 0x33, 0xCC, 0x55,
            0xAA, 0x0F, 0xF0, 0x00, 0xFF,
        ]);
        // Exact Nix instruction: orr v31.16b, v31.16b, v30.16b.
        let (state, _) = run_mem(&[0x4EBE_1FFF], |state, _| {
            state.v[31] = exact_n;
            state.v[30] = exact_m;
        });
        assert_eq!(state.v[31], exact_n | exact_m);

        let enc = |q: bool, u: bool, op2: u32, rn: u32, rm: u32, rd: u32| -> u32 {
            0x0E20_1C00
                | ((q as u32) << 30)
                | ((u as u32) << 29)
                | (op2 << 22)
                | (rm << 16)
                | (rn << 5)
                | rd
        };
        let vn = u128::from_le_bytes([
            0xFF, 0x00, 0xAA, 0x55, 0x0F, 0xF0, 0x12, 0x34, 0x80, 0x7F, 0x01,
            0xFE, 0x55, 0xAA, 0x33, 0xCC,
        ]);
        let vm = u128::from_le_bytes([
            0x0F, 0xF0, 0x00, 0xFF, 0xAA, 0x55, 0x12, 0x34, 0x33, 0xCC, 0x55,
            0xAA, 0x0F, 0xF0, 0x00, 0xFF,
        ]);
        let vd_old = u128::from_le_bytes([
            0xAA, 0x55, 0xF0, 0x0F, 0x12, 0x34, 0x00, 0xFF, 0xCC, 0x33, 0xAA,
            0x55, 0xF0, 0x0F, 0x12, 0x34,
        ]);
        for &q in &[false, true] {
            let mask = if q { u128::MAX } else { u128::from(u64::MAX) };
            let a = vn & mask;
            let b = vm & mask;
            let d = vd_old & mask;
            for &u in &[false, true] {
                for op2 in 0..4u32 {
                    let expected = match (u, op2) {
                        (false, 0) => a & b,
                        (false, 1) => a & !b,
                        (false, 2) => a | b,
                        (false, 3) => a | !b,
                        (true, 0) => a ^ b,
                        (true, 1) => (a & d) | (b & !d),
                        (true, 2) => (d & !b) | (a & b),
                        (true, 3) => (d & b) | (a & !b),
                        _ => unreachable!(),
                    } & mask;
                    let word = enc(q, u, op2, 1, 2, 3);
                    let (state, _) = run_mem(&[word], |state, _| {
                        state.v[1] = vn;
                        state.v[2] = vm;
                        state.v[3] = vd_old;
                    });
                    assert_eq!(
                        state.v[3], expected,
                        "q={q} u={u} op2={op2} word={word:#010x}"
                    );
                }
            }
        }

        // MOV alias: orr v6.16b, v5.16b, v5.16b.
        let (state, _) = run_mem(&[enc(true, false, 2, 5, 5, 6)], |state, _| {
            state.v[5] = vn;
            state.v[6] = vm;
        });
        assert_eq!(state.v[6], vn);

        // BSL when destination and first source are the same register.
        let (state, _) = run_mem(&[enc(true, true, 1, 7, 2, 7)], |state, _| {
            state.v[7] = vn;
            state.v[2] = vm;
        });
        assert_eq!(state.v[7], vn | (vm & !vn));

        // Invalid encodings: bit10 and bit21 are fixed for three-register same.
        assert_unsupported(0x4EBE_1BFF);
        assert_unsupported(0x4E9E_1FFF);
    }

    #[test]
    fn simd_shift_left_long() {
        let src_bytes = [
            0x80, 0x7F, 0xFF, 0x01, 0x02, 0xFE, 0x00, 0x80, 0x11, 0x22, 0x33,
            0x44, 0x55, 0x66, 0x77, 0x88,
        ];

        // shift-left-long v31.8h, v31.8b, #8 — exact Nix instruction; rn == rd alias.
        let (state, _) = run_mem(&[0x2E21_3BFF], |state, _| {
            state.v[31] = u128::from_le_bytes(src_bytes);
        });
        let mut expected = 0u128;
        for i in 0..8 {
            expected |= (src_bytes[i] as u128) << (i * 16 + 8);
        }
        assert_eq!(state.v[31], expected);

        // shift-left-long upper variant v31.8h, v31.16b, #8 selects the upper half of the source.
        let (state, _) = run_mem(&[0x6E21_3BFF], |state, _| {
            state.v[31] = u128::from_le_bytes(src_bytes);
        });
        let mut expected = 0u128;
        for i in 0..8 {
            expected |= (src_bytes[8 + i] as u128) << (i * 16 + 8);
        }
        assert_eq!(state.v[31], expected);

        // size=1: shift-left-long v2.4s, v1.4h, #16.
        let (state, _) = run_mem(&[0x2E61_3822], |state, _| {
            state.v[1] = u128::from_le_bytes([
                0x00, 0x80, 0xFF, 0x7F, 0xFF, 0xFF, 0x01, 0x00, 0xEE, 0xEE,
                0xEE, 0xEE, 0xEE, 0xEE, 0xEE, 0xEE,
            ]);
        });
        assert_eq!(
            state.v[2],
            u128::from_le_bytes([
                0x00, 0x00, 0x00, 0x80, 0x00, 0x00, 0xFF, 0x7F, 0x00, 0x00,
                0xFF, 0xFF, 0x00, 0x00, 0x01, 0x00,
            ])
        );

        // size=2: shift-left-long v4.2d, v3.2s, #32.
        let (state, _) = run_mem(&[0x2EA1_3864], |state, _| {
            state.v[3] = u128::from_le_bytes([
                0x00, 0x00, 0x00, 0x80, 0x78, 0x56, 0x34, 0x12, 0xEE, 0xEE,
                0xEE, 0xEE, 0xEE, 0xEE, 0xEE, 0xEE,
            ]);
        });
        assert_eq!(
            state.v[4],
            u128::from_le_bytes([
                0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x80, 0x00, 0x00,
                0x00, 0x00, 0x78, 0x56, 0x34, 0x12,
            ])
        );

        // sshll v31.8h, v31.8b, #0 — signed widen, rn == rd alias.
        let (state, _) = run_mem(&[0x0F08_A7FF], |state, _| {
            state.v[31] = u128::from_le_bytes(src_bytes);
        });
        assert_eq!(
            state.v[31],
            u128::from_le_bytes([
                0x80, 0xFF, 0x7F, 0x00, 0xFF, 0xFF, 0x01, 0x00, 0x02, 0x00,
                0xFE, 0xFF, 0x00, 0x00, 0x80, 0xFF,
            ])
        );

        // sshll v7.8h, v5.8b, #3.
        let (state, _) = run_mem(&[0x0F0B_A4A7], |state, _| {
            state.v[5] = u128::from_le_bytes([
                0x7F, 0x80, 0xFF, 0x01, 0x55, 0xAA, 0x00, 0x0F, 0xEE, 0xEE,
                0xEE, 0xEE, 0xEE, 0xEE, 0xEE, 0xEE,
            ]);
        });
        assert_eq!(
            state.v[7],
            u128::from_le_bytes([
                0xF8, 0x03, 0x00, 0xFC, 0xF8, 0xFF, 0x08, 0x00, 0xA8, 0x02,
                0x50, 0xFD, 0x00, 0x00, 0x78, 0x00,
            ])
        );

        // ushll v2.4s, v1.4h, #4 — unsigned widen and zero extension.
        let (state, _) = run_mem(&[0x2F14_A422], |state, _| {
            state.v[1] = u128::from_le_bytes([
                0x00, 0x80, 0xFF, 0xFF, 0x34, 0x12, 0x01, 0x00, 0xEE, 0xEE,
                0xEE, 0xEE, 0xEE, 0xEE, 0xEE, 0xEE,
            ]);
        });
        assert_eq!(
            state.v[2],
            u128::from_le_bytes([
                0x00, 0x00, 0x08, 0x00, 0xF0, 0xFF, 0x0F, 0x00, 0x40, 0x23,
                0x01, 0x00, 0x10, 0x00, 0x00, 0x00,
            ])
        );

        // sshll2 v4.8h, v3.16b, #2 selects and sign extends the upper half.
        let (state, _) = run_mem(&[0x4F0A_A464], |state, _| {
            state.v[3] = u128::from_le_bytes([
                0x11, 0x22, 0x33, 0x44, 0x55, 0x66, 0x77, 0x88, 0x80, 0x7F,
                0xFF, 0x01, 0x00, 0x7E, 0x81, 0x02,
            ]);
        });
        assert_eq!(
            state.v[4],
            u128::from_le_bytes([
                0x00, 0xFE, 0xFC, 0x01, 0xFC, 0xFF, 0x04, 0x00, 0x00, 0x00,
                0xF8, 0x01, 0x04, 0xFE, 0x08, 0x00,
            ])
        );

        // ushll2 v7.2d, v6.4s, #5 selects and zero extends the upper half.
        let (state, _) = run_mem(&[0x6F25_A4C7], |state, _| {
            state.v[6] = u128::from_le_bytes([
                0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0x00, 0x00,
                0x00, 0x80, 0xFF, 0xFF, 0xFF, 0xFF,
            ]);
        });
        assert_eq!(
            state.v[7],
            u128::from_le_bytes([
                0x00, 0x00, 0x00, 0x00, 0x10, 0x00, 0x00, 0x00, 0xE0, 0xFF,
                0xFF, 0xFF, 0x1F, 0x00, 0x00, 0x00,
            ])
        );

        // sshll v2.8h, v1.8b, #7 — maximum shift for 8-bit elements.
        let (state, _) = run_mem(&[0x0F0F_A422], |state, _| {
            state.v[1] = u128::from_le_bytes([
                0x80, 0x7F, 0xFF, 0x01, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
                0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
            ]);
        });
        assert_eq!(state.v[2] as u16, 0xC000);
        assert_eq!((state.v[2] >> 16) as u16, 0x3F80);
        assert_eq!((state.v[2] >> 32) as u16, 0xFF80);
        assert_eq!((state.v[2] >> 48) as u16, 0x0080);
        assert_eq!((state.v[2] >> 64) as u16, 0x0000);

        // Reserved shift-left-long size=3, reserved SSHLL immh<3>, and bad fixed bits.
        assert_unsupported(0x2EE1_3822);
        assert_unsupported(0x0F40_A7FF);
        assert_unsupported(0x0F08_A3FF);
    }

    #[test]
    fn simd_ins_element() {
        let pattern = u128::from_le_bytes([
            0x10, 0x21, 0x32, 0x43, 0x54, 0x65, 0x76, 0x87, 0x98, 0xA9, 0xBA,
            0xCB, 0xDC, 0xED, 0xFE, 0x0F,
        ]);
        let ee = u128::from_le_bytes([0xEE; 16]);

        // mov v30.b[7], v23.b[0] — exact instruction from Nix.
        let (state, _) = run_mem(&[0x6E0F_06FE], |state, _| {
            state.v[30] = pattern;
            state.v[23] = u128::from(0xABu64);
        });
        let expected = (pattern & !(0xFFu128 << 56)) | (0xABu128 << 56);
        assert_eq!(state.v[30], expected);

        // B lane 15 from B lane 15.
        let (state, _) = run_mem(&[0x6E1F_7C41], |state, _| {
            state.v[1] = pattern;
            state.v[2] = 0x99u128 << 120;
        });
        let expected = (pattern & !(0xFFu128 << 120)) | (0x99u128 << 120);
        assert_eq!(state.v[1], expected);

        // H lane 6 from H lane 5; imm4<0> is ignored for 16-bit elements.
        for word in [0x6E1A_5C83u32, 0x6E1A_5483] {
            let (state, _) = run_mem(&[word], |state, _| {
                state.v[3] = ee;
                state.v[4] = u128::from_le_bytes([
                    0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15,
                ]);
            });
            let expected = (ee & !(0xFFFFu128 << 96)) | (0x0B0Au128 << 96);
            assert_eq!(state.v[3], expected);
        }

        // S lane 2 from S lane 3; imm4<1:0> ignored for 32-bit elements.
        for word in [0x6E14_6CC5u32, 0x6E14_64C5] {
            let (state, _) = run_mem(&[word], |state, _| {
                state.v[5] = ee;
                state.v[6] = u128::from_le_bytes([
                    0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15,
                ]);
            });
            let expected =
                (ee & !(0xFFFF_FFFFu128 << 64)) | (0x0F0E_0D0Cu128 << 64);
            assert_eq!(state.v[5], expected);
        }

        // D lane 1 from D lane 1, lower 64-bit lane unchanged.
        let (state, _) = run_mem(&[0x6E18_7D07], |state, _| {
            state.v[7] = ee;
            state.v[8] = u128::from(0x0123_4567_89AB_CDEFu64)
                | (u128::from(0xFEDC_BA98_7654_3210u64) << 64);
        });
        let expected = (ee & u128::from(u64::MAX))
            | (u128::from(0xFEDC_BA98_7654_3210u64) << 64);
        assert_eq!(state.v[7], expected);

        // Same register: copy lane 1 to lane 0 before writing.
        let (state, _) = run_mem(&[0x6E01_0D29], |state, _| {
            state.v[9] = u128::from_le_bytes([
                0x11, 0x22, 0x33, 0x44, 0x55, 0x66, 0x77, 0x88, 0x99, 0xAA,
                0xBB, 0xCC, 0xDD, 0xEE, 0xFF, 0x00,
            ]);
        });
        let expected = u128::from_le_bytes([
            0x22, 0x22, 0x33, 0x44, 0x55, 0x66, 0x77, 0x88, 0x99, 0xAA, 0xBB,
            0xCC, 0xDD, 0xEE, 0xFF, 0x00,
        ]);
        assert_eq!(state.v[9], expected);

        // imm5 with multiple low bits: lowest set bit chooses B element size.
        let (state, _) = run_mem(&[0x6E07_0D4B], |state, _| {
            state.v[10] = u128::from(0x7788u64);
            state.v[11] = ee;
        });
        let expected = (ee & !(0xFFu128 << 24)) | (0x77u128 << 24);
        assert_eq!(state.v[11], expected);

        // imm5 == x0000 is unallocated; fixed bits 30 and 15 are reserved.
        assert_unsupported(0x6E00_06FE);
        assert_unsupported(0x6E10_06FE);
        assert_unsupported(0x2E0F_06FE);
        assert_unsupported(0x6E0F_86FE);
    }

    #[test]
    fn simd_dup_element() {
        let src = u128::from_le_bytes([
            0x00, 0x11, 0x22, 0x33, 0x44, 0x55, 0x66, 0x77, 0x88, 0x99, 0xAA,
            0xBB, 0xCC, 0xDD, 0xEE, 0x0F,
        ]);
        let lo = 0x7766_5544_3322_1100u64;
        let hi = 0x0FEE_DDCC_BBAA_9988u64;

        // dup v22.2d, v21.d[0] — exact Nix encoding.
        let (state, _) = run_mem(&[0x4E08_06B6], |state, _| {
            state.v[21] = src;
        });
        assert_eq!(
            state.v[22],
            u128::from(lo) | (u128::from(lo) << 64)
        );

        // D lane 1 duplicates the upper doubleword.
        let (state, _) = run_mem(&[0x4E18_06B6], |state, _| {
            state.v[21] = src;
        });
        assert_eq!(
            state.v[22],
            u128::from(hi) | (u128::from(hi) << 64)
        );

        // Q=0 arrangements zero the upper 64 bits; index 15 B source lane.
        let (state, _) = run_mem(&[0x0E1F_06B6], |state, _| {
            state.v[21] = src;
            state.v[22] = u128::MAX;
        });
        assert_eq!(state.v[22], u128::from(u64::from_le_bytes([0x0F; 8])));

        // H lane 7 (Q=0).
        let (state, _) = run_mem(&[0x0E1E_06B6], |state, _| {
            state.v[21] = src;
            state.v[22] = u128::MAX;
        });
        let h = 0x0FEEu64;
        let h_low = h | (h << 16) | (h << 32) | (h << 48);
        assert_eq!(state.v[22], u128::from(h_low));

        // S lane 3 (Q=0): source lane is selected from the full 128-bit V21.
        let (state, _) = run_mem(&[0x0E1C_06B6], |state, _| {
            state.v[21] = src;
            state.v[22] = u128::MAX;
        });
        let s = 0x0FEE_DDCCu64;
        let s_low = s | (s << 32);
        assert_eq!(state.v[22], u128::from(s_low));

        // S lane 2 (Q=1) duplicates into all four lanes.
        let (state, _) = run_mem(&[0x4E14_06B6], |state, _| {
            state.v[21] = src;
        });
        let s = 0xBBAA_9988u64;
        let s_low = s | (s << 32);
        assert_eq!(
            state.v[22],
            u128::from(s_low) | (u128::from(s_low) << 64)
        );

        // Scalar DUP element (MOV scalar) forms zero the upper bits.
        let (state, _) = run_mem(&[0x5E08_06B6], |state, _| {
            state.v[21] = src;
            state.v[22] = u128::MAX;
        });
        assert_eq!(state.v[22], u128::from(lo));

        let (state, _) = run_mem(&[0x5E18_06B6], |state, _| {
            state.v[21] = src;
            state.v[22] = u128::MAX;
        });
        assert_eq!(state.v[22], u128::from(hi));

        let (state, _) = run_mem(&[0x5E1F_06B6], |state, _| {
            state.v[21] = src;
            state.v[22] = u128::MAX;
        });
        assert_eq!(state.v[22], u128::from(0x0Fu8));

        let (state, _) = run_mem(&[0x5E16_06B6], |state, _| {
            state.v[21] = src;
            state.v[22] = u128::MAX;
        });
        assert_eq!(state.v[22], u128::from(0xBBAAu16));

        let (state, _) = run_mem(&[0x5E14_06B6], |state, _| {
            state.v[21] = src;
            state.v[22] = u128::MAX;
        });
        assert_eq!(state.v[22], u128::from(0xBBAA_9988u32));

        // Same-register source/destination reads before writing.
        let (state, _) = run_mem(&[0x4E08_06B5], |state, _| {
            state.v[21] = src;
        });
        assert_eq!(
            state.v[21],
            u128::from(lo) | (u128::from(lo) << 64)
        );

        let (state, _) = run_mem(&[0x5E18_06B5], |state, _| {
            state.v[21] = src;
        });
        assert_eq!(state.v[21], u128::from(hi));

        // Unallocated: 2D with Q=0, imm5 == 0 / x0000, scalar bit 30 clear,
        // and fixed bit 15 set.
        for word in [
            0x0E08_06B6,
            0x4E00_06B6,
            0x5E00_06B6,
            0x4E10_06B6,
            0x5E10_06B6,
            0x1E08_06B6,
            0x4E08_86B6,
        ] {
            assert_unsupported(word);
        }
    }

    #[test]
    fn simd_ins_general() {
        let original = u128::from(0x1122_3344_5566_7788u64)
            | (u128::from(0x99AA_BBCC_DDEE_FF00u64) << 64);

        // mov v25.d[0], x19 — exact Nix encoding.
        let (state, _) = run_mem(&[0x4E08_1E79], |state, _| {
            state.v[25] = original;
            state.x[19] = 0x0123_4567_89AB_CDEF;
        });
        let expected = (original & !u128::from(u64::MAX))
            | u128::from(0x0123_4567_89AB_CDEFu64);
        assert_eq!(state.v[25], expected);

        // Source Rn == 31 reads xzr while preserving other lanes.
        let (state, _) = run_mem(&[0x4E08_1FF9], |state, _| {
            state.v[25] = original;
        });
        assert_eq!(state.v[25], original & !u128::from(u64::MAX));

        // B lane 1 reads only the low byte of W19.
        let (state, _) = run_mem(&[0x4E03_1E79], |state, _| {
            state.v[25] = original;
            state.x[19] = 0xFFFF_FFFF_FFFF_FF8A;
        });
        let expected = (original & !(0xFFu128 << 8)) | (0x8Au128 << 8);
        assert_eq!(state.v[25], expected);

        // H lane 2 reads only the low halfword.
        let (state, _) = run_mem(&[0x4E0A_1E79], |state, _| {
            state.v[25] = original;
            state.x[19] = 0x1234_5678_9ABC_BEEF;
        });
        let expected = (original & !(0xFFFFu128 << 32)) | (0xBEEFu128 << 32);
        assert_eq!(state.v[25], expected);

        // S lane 2 reads only the low word.
        let (state, _) = run_mem(&[0x4E14_1E79], |state, _| {
            state.v[25] = original;
            state.x[19] = 0x89AB_CDEF_1234_5678;
        });
        let expected =
            (original & !(0xFFFF_FFFFu128 << 64)) | (0x1234_5678u128 << 64);
        assert_eq!(state.v[25], expected);

        // D lane 1 replaces the upper doubleword and preserves the lower.
        let (state, _) = run_mem(&[0x4E18_1E79], |state, _| {
            state.v[25] = original;
            state.x[19] = 0x0123_4567_89AB_CDEF;
        });
        let expected = (original & u128::from(u64::MAX))
            | (u128::from(0x0123_4567_89AB_CDEFu64) << 64);
        assert_eq!(state.v[25], expected);

        // imm5 with multiple low bits: lowest set bit chooses B lane 3.
        let (state, _) = run_mem(&[0x4E07_1E79], |state, _| {
            state.v[25] = original;
            state.x[19] = 0xAABB_CCDD_EEFF_0011;
        });
        let expected = (original & !(0xFFu128 << 24)) | (0x11u128 << 24);
        assert_eq!(state.v[25], expected);

        // B lane 15 is the highest valid byte lane.
        let (state, _) = run_mem(&[0x4E1F_1E79], |state, _| {
            state.v[25] = original;
            state.x[19] = 0xFFFF_FFFF_FFFF_FF5A;
        });
        let expected = (original & !(0xFFu128 << 120)) | (0x5Au128 << 120);
        assert_eq!(state.v[25], expected);

        // imm5 == 0 / x0000 are unallocated; bit 30 must be set; other subop invalid.
        assert_unsupported(0x4E00_1E79);
        assert_unsupported(0x4E10_1E79);
        assert_unsupported(0x0E08_1E79);
        assert_unsupported(0x4E08_1679);
    }

    #[test]
    fn simd_scvtf_ucvtf_integer_conversion() {
        // scvtf d31, d31 — Nix's first integer-to-float conversion.
        let (state, _) = run_mem(&[0x5E61_DBFF], |state, _| {
            state.v[31] = u128::from((-1234567890123456789i64) as u64)
                | (u128::from(0xDEAD_BEEFu64) << 64);
        });
        assert_eq!(state.v[31], u128::from(0xC3B1_2210_F47D_E981u64));

        let (state, _) = run_mem(&[0x5E61_DBFF], |state, _| {
            state.v[31] = u128::from(i64::MIN as u64)
                | (u128::from(u64::MAX) << 64);
        });
        assert_eq!(state.v[31], u128::from(0xC3E0_0000_0000_0000u64));

        let (state, _) = run_mem(&[0x5E21_DBFF], |state, _| {
            state.v[31] = u128::from(0xFFFF_FFFDu32) | (u128::MAX << 32);
        });
        assert_eq!(state.v[31], u128::from(0xC040_0000u32));

        let (state, _) = run_mem(&[0x7E61_DBFF], |state, _| {
            state.v[31] = u128::from(u64::MAX) | (u128::from(1u64) << 64);
        });
        assert_eq!(state.v[31], u128::from(0x43F0_0000_0000_0000u64));

        let (state, _) = run_mem(&[0x7E21_DBFF], |state, _| {
            state.v[31] = u128::from(0xFFFF_FFFFu32) | (u128::MAX << 32);
        });
        assert_eq!(state.v[31], u128::from(0x4F80_0000u32));

        // Scalar half: signed/unsigned, exact, tie-to-even, and overflow.
        for (raw, expected) in [
            (0x8000u16, 0xF800u64),
            (0xFFFFu16, 0xBC00u64),
            (0x0801u16, 0x6800u64),
            (0x0803u16, 0x6802u64),
        ] {
            let (state, _) = run_mem(&[0x5E79_DBFF], |state, _| {
                state.v[31] = u128::from(raw) | (u128::from(0xAAAA_BEEFu32) << 16);
            });
            assert_eq!(state.v[31], u128::from(expected));
        }
        for (raw, expected) in [
            (0xFFE0u16, 0x7BFFu64),
            (0xFFF0u16, 0x7C00u64),
            (0xFFFFu16, 0x7C00u64),
            (0x0000u16, 0x0000u64),
        ] {
            let (state, _) = run_mem(&[0x7E79_DBFF], |state, _| {
                state.v[31] = u128::from(raw) | (u128::from(0xAAAA_BEEFu32) << 16);
            });
            assert_eq!(state.v[31], u128::from(expected));
        }

        // Vector double signed/unsigned, Q=1.
        let (state, _) = run_mem(&[0x4E61_DBFF], |state, _| {
            state.v[31] = u128::from(7u64) | (u128::from(i64::MAX as u64) << 64);
        });
        assert_eq!(
            state.v[31],
            u128::from(0x401C_0000_0000_0000u64)
                | (u128::from(0x43E0_0000_0000_0000u64) << 64)
        );
        let (state, _) = run_mem(&[0x6E61_DBFF], |state, _| {
            state.v[31] = u128::from(u64::MAX) | (u128::from(1u64 << 63) << 64);
        });
        assert_eq!(
            state.v[31],
            u128::from(0x43F0_0000_0000_0000u64)
                | (u128::from(0x43E0_0000_0000_0000u64) << 64)
        );

        // Vector single signed Q=1 and Q=0, plus unsigned Q=1.
        let (state, _) = run_mem(&[0x4E21_DBFF], |state, _| {
            state.v[31] = u128::from(0u32)
                | (u128::from(1u32) << 32)
                | (u128::from(0xFFFF_FFFFu32) << 64)
                | (u128::from(0x8000_0000u32) << 96);
        });
        assert_eq!(
            state.v[31],
            (u128::from(0x3F80_0000u32) << 32)
                | (u128::from(0xBF80_0000u32) << 64)
                | (u128::from(0xCF00_0000u32) << 96)
        );
        let (state, _) = run_mem(&[0x0E21_DBFF], |state, _| {
            state.v[31] = u128::from(2u32)
                | (u128::from(0xFFFF_FFFEu32) << 32)
                | (u128::from(0xDEAD_BEEFu32) << 64);
        });
        assert_eq!(
            state.v[31],
            u128::from(0x4000_0000u32) | (u128::from(0xC000_0000u32) << 32)
        );
        let (state, _) = run_mem(&[0x6E21_DBFF], |state, _| {
            state.v[31] = u128::from(1u32)
                | (u128::from(0xFFFF_FFFFu32) << 32)
                | (u128::from(0x8000_0000u32) << 64);
        });
        assert_eq!(
            state.v[31],
            u128::from(0x3F80_0000u32)
                | (u128::from(0x4F80_0000u32) << 32)
                | (u128::from(0x4F00_0000u32) << 64)
        );

        // Vector half signed Q=1 and unsigned Q=0.
        let (state, _) = run_mem(&[0x4E79_DBFF], |state, _| {
            state.v[31] = u128::from(0u16)
                | (u128::from(1u16) << 16)
                | (u128::from(0xFFFFu16) << 32)
                | (u128::from(0x8000u16) << 48)
                | (u128::from(0x0801u16) << 64)
                | (u128::from(0x0803u16) << 80)
                | (u128::from(0x7FFFu16) << 96)
                | (u128::from(2u16) << 112);
        });
        assert_eq!(
            state.v[31],
            u128::from(0x0000u16)
                | (u128::from(0x3C00u16) << 16)
                | (u128::from(0xBC00u16) << 32)
                | (u128::from(0xF800u16) << 48)
                | (u128::from(0x6800u16) << 64)
                | (u128::from(0x6802u16) << 80)
                | (u128::from(0x7800u16) << 96)
                | (u128::from(0x4000u16) << 112)
        );
        let (state, _) = run_mem(&[0x2E79_DBFF], |state, _| {
            state.v[31] = u128::from(0xFFFFu16)
                | (u128::from(0xFFF0u16) << 16)
                | (u128::from(0xFFE0u16) << 32)
                | (u128::from(1u16) << 48)
                | (u128::MAX << 64);
        });
        assert_eq!(
            state.v[31],
            u128::from(0x7C00u16)
                | (u128::from(0x7C00u16) << 16)
                | (u128::from(0x7BFFu16) << 32)
                | (u128::from(0x3C00u16) << 48)
        );

        assert_unsupported(0x1E61_DBFF); // scalar form with Q=0
        assert_unsupported(0x0E61_DBFF); // vector 2D with Q=0
        assert_unsupported(0x4E39_DBFF); // half form with sz=0
        assert_unsupported(0x4E69_DBFF); // bit20/bit19 mismatch
        assert_unsupported(0x4E78_DBFF); // cleared fixed bit16
        assert_unsupported(0xCE79_DBFF); // set reserved bit23
    }

    #[test]
    fn simd_register_offset_load_store() {
        // ldr q31, [x3, x1] — the third word Nix executes.
        let a = 0x0123_4567_89AB_CDEF_FEDC_BA98_7654_3210u128;
        let (state, _) = run_mem(&[0x3CE1_687F], |state, space| {
            state.x[3] = 0x8000;
            state.x[1] = 0x20;
            space.write(0x8020, &a.to_le_bytes()).unwrap();
        });
        assert_eq!(state.v[31], a);

        let (_, space) = run_mem(&[0x3CA1_687F], |state, _| {
            state.x[3] = 0x8000;
            state.x[1] = 0x20;
            state.v[31] = a;
        });
        assert_eq!(read_vec(&space, 0x8020), a);

        // Scaled offset: ldr q31, [x3, x1, lsl #4] (S=1).
        let (state, _) = run_mem(&[0x3CE1_787F], |state, space| {
            state.x[3] = 0x8000;
            state.x[1] = 2;
            space.write(0x8020, &a.to_le_bytes()).unwrap();
        });
        assert_eq!(state.v[31], a);

        // 32-bit extended register and sign extension.
        let (state, _) = run_mem(&[0x3CE1_487F], |state, space| {
            state.x[3] = 0x8000;
            state.x[1] = 0x1_0000_0020; // uxtw drops the high half
            space.write(0x8020, &a.to_le_bytes()).unwrap();
        });
        assert_eq!(state.v[31], a);

        let (state, _) = run_mem(&[0x3CE1_C87F], |state, space| {
            state.x[3] = 0x8004;
            state.x[1] = 0xFFFF_FFFF_FFFF_FFFC; // sxtw -> -4
            space.write(0x8000, &a.to_le_bytes()).unwrap();
        });
        assert_eq!(state.v[31], a);

        // Scalar SIMD&FP register offset loads/stores zero/slice the vector.
        let (state, _) = run_mem(&[0x3C61_687F], |state, space| {
            state.x[3] = 0x8000;
            state.x[1] = 1;
            state.v[31] = u128::MAX;
            space.write(0x8001, &[0xAB]).unwrap();
        });
        assert_eq!(state.v[31], 0xAB);

        let (state, _) = run_mem(&[0x7C61_687F], |state, space| {
            state.x[3] = 0x8000;
            state.x[1] = 1;
            state.v[31] = u128::MAX;
            space.write(0x8001, &0xBEEFu16.to_le_bytes()).unwrap();
        });
        assert_eq!(state.v[31], 0xBEEF);

        let (state, _) = run_mem(&[0xBC61_687F], |state, space| {
            state.x[3] = 0x8000;
            state.x[1] = 1;
            state.v[31] = u128::MAX;
            space.write(0x8001, &0xDEAD_BEEFu32.to_le_bytes()).unwrap();
        });
        assert_eq!(state.v[31], 0xDEAD_BEEF);

        let (state, _) = run_mem(&[0xFC61_687F], |state, space| {
            state.x[3] = 0x8000;
            state.x[1] = 1;
            state.v[31] = u128::MAX;
            space.write(0x8001, &0x1122_3344_5566_7788u64.to_le_bytes()).unwrap();
        });
        assert_eq!(state.v[31], 0x1122_3344_5566_7788);

        let (_, space) = run_mem(&[0xBC21_687F], |state, _| {
            state.x[3] = 0x8000;
            state.x[1] = 1;
            state.v[31] = u128::from(0xDEAD_BEEFu32);
        });
        assert_eq!(space.read_u32(0x8001).unwrap(), 0xDEAD_BEEF);

        // Invalid layouts and options.
        assert_unsupported(0x7CE1_687F); // Q load with size=01, opc=11
        assert_unsupported(0x3CE1_687F & !(1 << 21)); // fixed bit21 clear
        assert_unsupported(0x3CE1_687F & !(0x2 << 13)); // option 000
        assert_unsupported(0x3CE1_687F & !(1 << 11)); // fixed bits11:10 != 10
    }

    #[test]
    fn simd_permute_uzp_trn_zip() {
        // uzp1 v2.4s, v31.4s, v2.4s — the second word Nix executes.
        let (state, _) = run(&[0x4E82_1BE2]);
        assert_eq!(state.v[2], 0);

        let a = u128::from(0x1111_1111u32)
            | (u128::from(0x2222_2222u32) << 32)
            | (u128::from(0x3333_3333u32) << 64)
            | (u128::from(0x4444_4444u32) << 96);
        let b = u128::from(0x5555_5555u32)
            | (u128::from(0x6666_6666u32) << 32)
            | (u128::from(0x7777_7777u32) << 64)
            | (u128::from(0x8888_8888u32) << 96);
        let pack4 = |lanes: [u32; 4]| -> u128 {
            lanes
                .iter()
                .enumerate()
                .fold(0u128, |acc, (i, v)| acc | (u128::from(*v) << (i * 32)))
        };
        let cases = [
            (0x4E82_1BE2u32, [0x1111_1111, 0x3333_3333, 0x5555_5555, 0x7777_7777]), // uzp1
            (0x4E82_5BE2u32, [0x2222_2222, 0x4444_4444, 0x6666_6666, 0x8888_8888]), // uzp2
            (0x4E82_2BE2u32, [0x1111_1111, 0x5555_5555, 0x3333_3333, 0x7777_7777]), // trn1
            (0x4E82_6BE2u32, [0x2222_2222, 0x6666_6666, 0x4444_4444, 0x8888_8888]), // trn2
            (0x4E82_3BE2u32, [0x1111_1111, 0x5555_5555, 0x2222_2222, 0x6666_6666]), // zip1
            (0x4E82_7BE2u32, [0x3333_3333, 0x7777_7777, 0x4444_4444, 0x8888_8888]), // zip2
        ];
        for (word, expected) in cases {
            let (state, _) = run_mem(&[word], |state, _| {
                state.v[31] = a;
                state.v[2] = b;
            });
            assert_eq!(state.v[2], pack4(expected), "word {word:#010x}");
        }

        // Q=0 operates on the low 64 bits for each source.
        let (state, _) = run_mem(&[0x0E82_1BE2], |state, _| {
            state.v[31] = u128::from(0x1111_1111_u64 | (0x2222_2222_u64 << 32));
            state.v[2] = u128::from(0x5555_5555_u64 | (0x6666_6666_u64 << 32));
        });
        assert_eq!(
            state.v[2],
            u128::from(0x1111_1111_u32)
                | (u128::from(0x5555_5555_u32) << 32)
        );

        // 2d lanes and 16b lanes.
        let (state, _) = run_mem(&[0x4EC2_1BE2], |state, _| {
            state.v[31] = (1u128 << 64) | 0;
            state.v[2] = (4u128 << 64) | 3;
        });
        assert_eq!(state.v[2], (3u128 << 64) | 0);

        let (state, _) = run_mem(&[0x4E02_1BE2], |state, _| {
            state.v[31] = u128::from_le_bytes([0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15]);
            state.v[2] = u128::from_le_bytes([16, 17, 18, 19, 20, 21, 22, 23, 24, 25, 26, 27, 28, 29, 30, 31]);
        });
        assert_eq!(
            state.v[2],
            u128::from_le_bytes([0, 2, 4, 6, 8, 10, 12, 14, 16, 18, 20, 22, 24, 26, 28, 30])
        );

        // Invalid encodings: reserved opcodes, U=1, bit21=1, Q=0 with 64-bit
        // lanes, and fixed bits violated.
        assert_unsupported(0x4E82_0BE2);
        assert_unsupported(0x4E82_8BE2);
        assert_unsupported(0x6E82_1BE2);
        assert_unsupported(0x4EA2_1BE2);
        assert_unsupported(0x0EC2_1BE2);
        assert_unsupported(0x4E82_13E2);
        assert_unsupported(0x4E82_1FE2);
    }

    #[test]
    fn simd_three_same_add_sub() {
        // add v2.2d, v31.2d, v30.2d — the first word Nix executes that the
        // decoder did not cover.
        let (state, _) = run(&[0x4EFE_87E2]);
        assert_eq!(
            state.v[2],
            u128::from(0u64.wrapping_add(0)) | (u128::from(0u64) << 64)
        );
        let a = 0x0123_4567_89AB_CDEF_FEDC_BA98_7654_3210u128;
        let b = 0x1111_2222_3333_4444_5555_6666_7777_8888u128;
        let (state, _) = run_mem(&[0x4EFE_87E2], |state, _| {
            state.v[31] = a;
            state.v[30] = b;
        });
        let low = (a as u64).wrapping_add(b as u64);
        let high = ((a >> 64) as u64).wrapping_add((b >> 64) as u64);
        assert_eq!(state.v[2], u128::from(low) | (u128::from(high) << 64));

        // sub v1.4s, v2.4s, v3.4s (U=1, size=2, Q=1)
        let (state, _) = run_mem(&[0x6EA3_8441], |state, _| {
            state.v[2] = 0x0000_0002_0000_0001_FFFF_FFFF_8000_0000u128;
            state.v[3] = 0x0000_0005_0000_0003_0000_0001_8000_0000u128;
        });
        // Explicit lanes: 0x80000000-0x80000000=0, ffffffff-1=fffffffe,
        // 1-3=fffffffe, 2-5=fffffffd.
        let expected = u128::from(0u64)
            | (u128::from(0xFFFF_FFFEu64) << 32)
            | (u128::from(0xFFFF_FFFEu64) << 64)
            | (u128::from(0xFFFF_FFFDu64) << 96);
        assert_eq!(state.v[1], expected);

        // add v0.16b, v1.16b, v2.16b wraps per byte; q=0 form only writes low half.
        let (state, _) = run_mem(&[0x4E22_8420], |state, _| {
            state.v[1] = u128::from_le_bytes([0xF0; 16]);
            state.v[2] = u128::from_le_bytes([0x20; 16]);
        });
        assert_eq!(state.v[0], u128::from_le_bytes([0x10; 16]));

        let (state, _) = run_mem(&[0x0E22_8420], |state, _| {
            state.v[0] = u128::MAX;
            state.v[1] = u128::from_le_bytes([0x01; 16]);
            state.v[2] = u128::from_le_bytes([0x02; 16]);
        });
        let mut expected_bytes = [0u8; 16];
        expected_bytes[..8].fill(0x03);
        assert_eq!(state.v[0], u128::from_le_bytes(expected_bytes));

        // add v0.8h, v1.8h, v2.8h with 16-bit wrap.
        let (state, _) = run(&[0x4E62_8420]);
        assert_eq!(state.v[0], 0);

        // 64-bit lanes with Q=0 are unallocated.
        assert_unsupported(0x0EFE_87E2);
        // Opcode outside the implemented three-same subset.
        assert_unsupported(0x4E20_FC20);
    }

    #[test]
    fn simd_modified_immediate() {
        let (state, _) = run_mem(&[0x4F00_041F], |state, _| {
            state.v[31] = u128::MAX;
        });
        assert_eq!(state.v[31], 0);

        let (state, _) = run(&[0x4F05_E560]); // movi v0.16b, #0xab
        assert_eq!(state.v[0], u128::from_le_bytes([0xAB; 16]));

        let (state, _) = run(&[0x4F00_C642]); // movi v2.4s, #0x12, msl #8
        assert_eq!(state.v[2], 0x0000_12FF_0000_12FF_0000_12FF_0000_12FF);

        let (state, _) = run(&[0x6F04_E423]); // movi v3.2d, #0xff000000000000ff
        assert_eq!(state.v[3], 0xFF00_0000_0000_00FF_FF00_0000_0000_00FF);

        let old = 0x1111_1111_2222_2222_3333_3333_4444_4444u128;
        let (state, _) = run_mem(&[0x4F00_1640], |state, _| {
            state.v[0] = old;
        });
        let old_low = old as u64;
        let old_high = (old >> 64) as u64;
        let imm = 0x0000_0012_0000_0012u64;
        let expected = u128::from(old_low | imm) | (u128::from(old_high | imm) << 64);
        assert_eq!(state.v[0], expected);

        let (state, _) = run_mem(&[0x6F00_1640], |state, _| {
            state.v[0] = u128::MAX;
        });
        assert_eq!(state.v[0], 0xFFFF_FFED_FFFF_FFED_FFFF_FFED_FFFF_FFED);

        assert_unsupported(0x2F00_F401);
    }

    #[test]
    fn fp_load_store_immediate_and_unscaled() {
        let value = 0x0123_4567_89AB_CDEF_FEDC_BA98_7654_3210u128;

        let (_, space) = run_mem(&[0x3D80_0000], |state, _| {
            state.x[0] = 0x8000;
            state.v[0] = value;
        });
        assert_eq!(read_vec(&space, 0x8000), value);

        let (state, _) = run_mem(&[0x3DC0_0841], |state, space| {
            state.x[2] = 0x8000;
            space.write(0x8020, &value.to_le_bytes()).unwrap();
        });
        assert_eq!(state.v[1], value);

        let (_, space) = run_mem(&[0x3C9F_0080], |state, _| {
            state.x[4] = 0x8100;
            state.v[0] = value;
        });
        assert_eq!(read_vec(&space, 0x80F0), value);

        let (state, _) = run_mem(&[0x3CDF_0041], |state, space| {
            state.x[2] = 0x8100;
            space.write(0x80F0, &value.to_le_bytes()).unwrap();
        });
        assert_eq!(state.v[1], value);

        let (_, space) = run_mem(&[0xBD00_0020], |state, _| {
            state.x[1] = 0x8000;
            state.v[0] = 0xFFFF_FFFF_DEAD_BEEF_CAFE_BABE_1234_5678u128;
        });
        assert_eq!(space.read_u32(0x8000).unwrap(), 0x1234_5678);

        let (state, _) = run_mem(&[0xBD40_0021], |state, space| {
            state.x[1] = 0x8000;
            state.v[1] = u128::MAX;
            space.write_u32(0x8000, 0x1234_5678).unwrap();
        });
        assert_eq!(state.v[1], 0x1234_5678);

        assert_unsupported(0xFD80_0000);
    }

    #[test]
    fn fp_pair_load_store_with_addressing() {
        let a = 0x0123_4567_89AB_CDEF_FEDC_BA98_7654_3210u128;
        let b = 0x1122_3344_5566_7788_99AA_BBCC_DDEE_FF00u128;

        let (_, space) = run_mem(&[0xAD01_0000], |state, _| {
            state.x[0] = 0x8000;
            state.v[0] = a;
        });
        assert_eq!(read_vec(&space, 0x8020), a);
        assert_eq!(read_vec(&space, 0x8030), a);

        let (_, space) = run_mem(&[0xAD01_0400], |state, _| {
            state.x[0] = 0x8000;
            state.v[0] = a;
            state.v[1] = b;
        });
        assert_eq!(read_vec(&space, 0x8020), a);
        assert_eq!(read_vec(&space, 0x8030), b);

        let (state, _) = run_mem(&[0xAD41_0C02], |state, space| {
            state.x[0] = 0x8000;
            space.write(0x8020, &a.to_le_bytes()).unwrap();
            space.write(0x8030, &b.to_le_bytes()).unwrap();
        });
        assert_eq!(state.v[2], a);
        assert_eq!(state.v[3], b);

        let (state, space) = run_mem(&[0xAD82_0060], |state, _| {
            state.x[3] = 0x8100;
            state.v[0] = a;
        });
        assert_eq!(state.x[3], 0x8140);
        assert_eq!(read_vec(&space, 0x8140), a);
        assert_eq!(read_vec(&space, 0x8150), a);

        let (state, space) = run_mem(&[0xAD82_0460], |state, _| {
            state.x[3] = 0x8100;
            state.v[0] = a;
            state.v[1] = b;
        });
        assert_eq!(state.x[3], 0x8140);
        assert_eq!(read_vec(&space, 0x8140), a);
        assert_eq!(read_vec(&space, 0x8150), b);

        let (state, _) = run_mem(&[0xACC1_1464], |state, space| {
            state.x[3] = 0x8100;
            space.write(0x8100, &a.to_le_bytes()).unwrap();
            space.write(0x8110, &b.to_le_bytes()).unwrap();
        });
        assert_eq!(state.x[3], 0x8120);
        assert_eq!(state.v[4], a);
        assert_eq!(state.v[5], b);

        let (state, _) = run_mem(&[0xADC1_1464], |state, space| {
            state.x[3] = 0x8100;
            space.write(0x8120, &a.to_le_bytes()).unwrap();
            space.write(0x8130, &b.to_le_bytes()).unwrap();
        });
        assert_eq!(state.x[3], 0x8120);
        assert_eq!(state.v[4], a);
        assert_eq!(state.v[5], b);

        let (state, space) = run_mem(&[0xAC81_1464], |state, _| {
            state.x[3] = 0x8140;
            state.v[4] = a;
            state.v[5] = b;
        });
        assert_eq!(state.x[3], 0x8160);
        assert_eq!(read_vec(&space, 0x8140), a);
        assert_eq!(read_vec(&space, 0x8150), b);
    }

    #[test]
    fn scalar_pair_addressing_and_ldpsw() {
        let (state, space) = run_mem(&[0xA881_0440], |state, _| {
            state.x[0] = 0x11;
            state.x[1] = 0x22;
            state.x[2] = 0x8100;
        });
        assert_eq!(state.x[2], 0x8110);
        assert_eq!(space.read_u64(0x8100).unwrap(), 0x11);
        assert_eq!(space.read_u64(0x8108).unwrap(), 0x22);

        let (state, _) = run_mem(&[0xA8C1_0440], |state, space| {
            state.x[2] = 0x8100;
            space.write(0x8100, &0x33u64.to_le_bytes()).unwrap();
            space.write(0x8108, &0x44u64.to_le_bytes()).unwrap();
            space.write(0x8110, &0x55u64.to_le_bytes()).unwrap();
            space.write(0x8118, &0x66u64.to_le_bytes()).unwrap();
        });
        assert_eq!(state.x[0], 0x33);
        assert_eq!(state.x[1], 0x44);
        assert_eq!(state.x[2], 0x8110);

        let (state, space) = run_mem(&[0xA981_0440], |state, _| {
            state.x[0] = 0x11;
            state.x[1] = 0x22;
            state.x[2] = 0x8100;
        });
        assert_eq!(state.x[2], 0x8110);
        assert_eq!(space.read_u64(0x8110).unwrap(), 0x11);
        assert_eq!(space.read_u64(0x8118).unwrap(), 0x22);

        let (state, _) = run_mem(&[0xA9C1_0440], |state, space| {
            state.x[2] = 0x8100;
            space.write(0x8110, &0x33u64.to_le_bytes()).unwrap();
            space.write(0x8118, &0x44u64.to_le_bytes()).unwrap();
        });
        assert_eq!(state.x[0], 0x33);
        assert_eq!(state.x[1], 0x44);
        assert_eq!(state.x[2], 0x8110);

        let (state, _) = run_mem(&[0x6940_0460], |state, space| {
            state.x[3] = 0x8100;
            space.write_u32(0x8100, 0x8000_0001).unwrap();
            space.write_u32(0x8104, 0x7FFF_FFFF).unwrap();
        });
        assert_eq!(state.x[0], 0xFFFF_FFFF_8000_0001);
        assert_eq!(state.x[1], 0x7FFF_FFFF);

        assert_unsupported(0x6900_0460); // stgp (memory tagging)
    }

    #[test]
    fn multiply_three_source() {
        let (state, _) = run_mem(&[0x9B02_0C20], |state, _| {
            state.x[1] = 7;
            state.x[2] = 9;
            state.x[3] = 100;
        });
        assert_eq!(state.x[0], 163);

        let (state, _) = run_mem(&[0x1B06_9CA4], |state, _| {
            state.x[5] = 4;
            state.x[6] = 3;
            state.x[7] = 10;
        });
        assert_eq!(state.x[4], 0xFFFF_FFFE);

        let (state, _) = run_mem(&[0x9B22_0C20], |state, _| {
            state.x[1] = 0xFFFF_FFFF;
            state.x[2] = 5;
            state.x[3] = 3;
        });
        assert_eq!(state.x[0], 0xFFFF_FFFF_FFFF_FFFE);

        let (state, _) = run_mem(&[0x9B22_8C20], |state, _| {
            state.x[1] = 0xFFFF_FFFF;
            state.x[2] = 7;
            state.x[3] = 10;
        });
        assert_eq!(state.x[0], 17);

        let (state, _) = run_mem(&[0x9BA2_0C20], |state, _| {
            state.x[1] = 0xFFFF_FFFF;
            state.x[2] = 2;
            state.x[3] = 5;
        });
        assert_eq!(state.x[0], 0x2_0000_0003);

        let (state, _) = run_mem(&[0x9BA2_8C20], |state, _| {
            state.x[1] = 0xFFFF_FFFF;
            state.x[2] = 2;
            state.x[3] = 10;
        });
        assert_eq!(
            state.x[0],
            10u64.wrapping_sub(0xFFFF_FFFFu64.wrapping_mul(2))
        );

        let (state, _) = run_mem(&[0x9B42_7C20], |state, _| {
            state.x[1] = u64::MAX - 1;
            state.x[2] = 3;
        });
        assert_eq!(state.x[0], u64::MAX);

        let (state, _) = run_mem(&[0x9BC2_7C20], |state, _| {
            state.x[1] = u64::MAX;
            state.x[2] = u64::MAX;
        });
        assert_eq!(state.x[0], 0xFFFF_FFFF_FFFF_FFFE);

        for word in [0x9B62_0C20, 0x9B42_7820, 0x1B42_7C20] {
            assert_unsupported(word);
        }
    }

    #[test]
    fn divide_and_variable_shift() {
        let (state, _) = run_mem(&[0x1AC2_0820], |state, _| {
            state.x[1] = 100;
            state.x[2] = 7;
        });
        assert_eq!(state.x[0], 14);

        let (state, _) = run_mem(&[0x1AC2_0820], |state, _| {
            state.x[1] = 5;
            state.x[2] = 0;
        });
        assert_eq!(state.x[0], 0);

        let (state, _) = run_mem(&[0x9AC5_0C83], |state, _| {
            state.x[4] = (-100i64) as u64;
            state.x[5] = 7;
        });
        assert_eq!(state.x[3], (-14i64) as u64);

        let (state, _) = run_mem(&[0x9AC0_2080], |state, _| {
            state.x[4] = 1;
            state.x[0] = 68;
        });
        assert_eq!(state.x[0], 16);

        let (state, _) = run_mem(&[0x1AC2_2420], |state, _| {
            state.x[1] = 0x8000_0000;
            state.x[2] = 33;
        });
        assert_eq!(state.x[0], 0x4000_0000);

        let (state, _) = run_mem(&[0x9AC2_2820], |state, _| {
            state.x[1] = 0x8000_0000_0000_0000;
            state.x[2] = 4;
        });
        assert_eq!(state.x[0], 0xF800_0000_0000_0000);

        let (state, _) = run_mem(&[0x9AC2_2C20], |state, _| {
            state.x[1] = 1;
            state.x[2] = 1;
        });
        assert_eq!(state.x[0], 0x8000_0000_0000_0000);

        assert_unsupported(0x1AC2_0020);
    }

    #[test]
    fn one_source_data_processing() {
        let (state, _) = run_mem(&[0x5AC0_02D6], |state, _| {
            state.x[22] = 0xFFFF_FFFF_F0F0_000F;
        });
        assert_eq!(state.x[22], u64::from(0xF0F0_000Fu32.reverse_bits()));

        let (state, _) = run_mem(&[0x5AC0_12D6], |state, _| {
            state.x[22] = 0xFFFF_FFFF_0000_0100;
        });
        assert_eq!(state.x[22], 23);

        let (state, _) = run_mem(&[0xDAC0_1062], |state, _| {
            state.x[3] = 1;
        });
        assert_eq!(state.x[2], 63);

        let (state, _) = run_mem(&[0xDAC0_14A4], |state, _| {
            state.x[5] = 0;
        });
        assert_eq!(state.x[4], 63);

        let (state, _) = run_mem(&[0x5AC0_0820], |state, _| {
            state.x[1] = 0x1122_3344;
        });
        assert_eq!(state.x[0], 0x4433_2211);

        let (state, _) = run_mem(&[0x5AC0_0420], |state, _| {
            state.x[1] = 0x1122_3344;
        });
        assert_eq!(state.x[0], 0x2211_4433);

        let (state, _) = run_mem(&[0xDAC0_0420], |state, _| {
            state.x[1] = 0x1122_3344_5566_7788;
        });
        assert_eq!(state.x[0], 0x2211_4433_6655_8877);

        let (state, _) = run_mem(&[0xDAC0_0820], |state, _| {
            state.x[1] = 0x1122_3344_5566_7788;
        });
        assert_eq!(state.x[0], 0x4433_2211_8877_6655);

        let (state, _) = run_mem(&[0xDAC0_0C20], |state, _| {
            state.x[1] = 0x1122_3344_5566_7788;
        });
        assert_eq!(state.x[0], 0x8877_6655_4433_2211);

        assert_unsupported(0x5AC0_1820); // ctz not implemented
        assert_unsupported(0x5AC0_0C20); // rev64 requires 64-bit
    }

    #[test]
    fn exclusive_and_ordered_load_store() {
        // ldxr w2, [x1]
        let (state, _) = run_mem(&[0x885F_7C22], |state, space| {
            state.x[1] = 0x8000;
            space.write_u32(0x8000, 0x1234_5678).unwrap();
        });
        assert_eq!(state.x[2], 0x1234_5678);
        assert_eq!(state.exclusive, Some((0x8000, 0x1234_5678, 4)));

        // ldxr + stlxr success
        let mut space = space_with(&[0x885F_7C02, 0x8803_FC81]);
        space.map(0x8000, PAGE_SIZE, Permissions::READ_WRITE).unwrap();
        space.write_u32(0x8000, 0x1111_1111).unwrap();
        let mut state = CpuState::new(CODE, 0x8000);
        state.x[0] = 0x8000;
        state.x[1] = 0x2222_2222;
        state.x[4] = 0x8000;
        step(&mut state, &mut space).unwrap();
        assert_eq!(state.x[2], 0x1111_1111);
        assert_eq!(state.exclusive, Some((0x8000, 0x1111_1111, 4)));
        step(&mut state, &mut space).unwrap();
        assert_eq!(state.x[3], 0);
        assert_eq!(space.read_u32(0x8000).unwrap(), 0x2222_2222);
        assert_eq!(state.exclusive, None);

        // ldxr + stlxr failure when memory changed
        let mut space = space_with(&[0x885F_7C02, 0x8803_FC81]);
        space.map(0x8000, PAGE_SIZE, Permissions::READ_WRITE).unwrap();
        space.write_u32(0x8000, 0x1111_1111).unwrap();
        let mut state = CpuState::new(CODE, 0x8000);
        state.x[0] = 0x8000;
        state.x[1] = 0x2222_2222;
        state.x[4] = 0x8000;
        step(&mut state, &mut space).unwrap();
        space.write_u32(0x8000, 0x3333_3333).unwrap();
        step(&mut state, &mut space).unwrap();
        assert_eq!(state.x[3], 1);
        assert_eq!(space.read_u32(0x8000).unwrap(), 0x3333_3333);
        assert_eq!(state.exclusive, None);

        // stlr w0, [x1]
        let (_, space) = run_mem(&[0x889F_FC20], |state, _| {
            state.x[0] = 0x1234_5678;
            state.x[1] = 0x8000;
        });
        assert_eq!(space.read_u32(0x8000).unwrap(), 0x1234_5678);

        // ldar w0, [x1]
        let (state, _) = run_mem(&[0x88DF_FC20], |state, space| {
            state.x[0] = u64::MAX;
            state.x[1] = 0x8000;
            space.write_u32(0x8000, 0xCAFE_BABE).unwrap();
        });
        assert_eq!(state.x[0], 0xCAFE_BABE);

        // stllr / ldlar variants with bit15 clear
        let (_, space) = run_mem(&[0x889F_7C20], |state, _| {
            state.x[0] = 0xABCD_1234;
            state.x[1] = 0x8000;
        });
        assert_eq!(space.read_u32(0x8000).unwrap(), 0xABCD_1234);

        let (state, _) = run_mem(&[0x88DF_7C20], |state, space| {
            state.x[1] = 0x8000;
            space.write_u32(0x8000, 0xDEAD_BEEF).unwrap();
        });
        assert_eq!(state.x[0], 0xDEAD_BEEF);

        // 64-bit stlr / ldar
        let (_, space) = run_mem(&[0xC89F_FC20], |state, _| {
            state.x[0] = 0x1122_3344_5566_7788;
            state.x[1] = 0x8000;
        });
        assert_eq!(space.read_u64(0x8000).unwrap(), 0x1122_3344_5566_7788);

        let (state, _) = run_mem(&[0xC8DF_FC20], |state, space| {
            state.x[1] = 0x8000;
            space.write(0x8000, &0x8877_6655_4433_2211u64.to_le_bytes()).unwrap();
        });
        assert_eq!(state.x[0], 0x8877_6655_4433_2211);

        // ldxp x1, x2, [x3]
        let (state, _) = run_mem(&[0xC87F_0861], |state, space| {
            state.x[3] = 0x8000;
            space.write(0x8000, &0x1111_2222_3333_4444u64.to_le_bytes()).unwrap();
            space.write(0x8008, &0x5555_6666_7777_8888u64.to_le_bytes()).unwrap();
        });
        assert_eq!(state.x[1], 0x1111_2222_3333_4444);
        assert_eq!(state.x[2], 0x5555_6666_7777_8888);
        assert!(matches!(state.exclusive, Some((0x8000, _, 16))));

        // ldxp w1, w2, [x3]
        let (state, _) = run_mem(&[0x887F_0861], |state, space| {
            state.x[3] = 0x8000;
            space.write_u32(0x8000, 0x1111_2222).unwrap();
            space.write_u32(0x8004, 0x3333_4444).unwrap();
        });
        assert_eq!(state.x[1], 0x1111_2222);
        assert_eq!(state.x[2], 0x3333_4444);
        assert!(matches!(state.exclusive, Some((0x8000, _, 8))));

        // ldxp w1, w2, [x3] + stxp w3, w1, w2, [x4]
        let mut space = space_with(&[0x887F_0861, 0x8823_0881]);
        space.map(0x8000, PAGE_SIZE, Permissions::READ_WRITE).unwrap();
        space.write_u32(0x8000, 0x1111_2222).unwrap();
        space.write_u32(0x8004, 0x3333_4444).unwrap();
        let mut state = CpuState::new(CODE, 0x8000);
        state.x[3] = 0x8000;
        state.x[4] = 0x8000;
        step(&mut state, &mut space).unwrap();
        assert_eq!(state.x[1], 0x1111_2222);
        assert_eq!(state.x[2], 0x3333_4444);
        step(&mut state, &mut space).unwrap();
        assert_eq!(state.x[3], 0);
        assert_eq!(space.read_u32(0x8000).unwrap(), 0x1111_2222);
        assert_eq!(space.read_u32(0x8004).unwrap(), 0x3333_4444);
        assert_eq!(state.exclusive, None);

        // clrex clears reservation
        let (state, _) = run_mem(&[0xD503_3F5F], |state, _| {
            state.exclusive = Some((0x8000, 0, 4));
        });
        assert_eq!(state.exclusive, None);
        assert_eq!(state.pc, CODE + 4);

        assert_unsupported(0xC863_0861); // ldxp with reserved rs field
    }

    #[test]
    fn hints_barriers_and_invalid_system() {
        let (state, _) = run(&[
            0xD503_201F, // nop
            0xD503_203F, // yield
            0xD503_3BBF, // dmb ish
            0xD503_3B9F, // dsb ish
            0xD503_3FDF, // isb
            0xD503_30FF, // sb
        ]);
        assert_eq!(state.pc, CODE + 24);
        assert_eq!(state.nzcv, 0);

        assert_unsupported(0xD503_3000);
    }
}
