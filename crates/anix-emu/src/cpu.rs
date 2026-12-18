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
    /// SIMD/floating-point vector registers `v0` through `v31`.
    pub v: [u128; 32],
    /// Thread pointer register `tpidr_el0`.
    pub tpidr_el0: u64,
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

    // ldr / str (register offset)
    if word & 0x3F20_0C00 == 0x3820_0800 {
        let size = (word >> 30) & 0x3;
        let opc = (word >> 22) & 0x3;
        let option = (word >> 13) & 0x7;
        if option & 0x2 == 0 {
            return Err(unsupported(pc, word));
        }
        if size == 3 && opc == 2 {
            // PRFM (register offset) is a hint; there is no cache model.
            return Ok(Step::Continue);
        }
        let kind = load_store_kind(pc, word)?;
        let scale = (word >> 12) & 0x1 != 0;
        let rm = ((word >> 16) & 0x1F) as u8;
        let rn = ((word >> 5) & 0x1F) as u8;
        let offset = extend_register(state.reg(rm), option, if scale { size } else { 0 });
        let addr = state.reg_or_sp(rn).wrapping_add(offset);
        execute_load_store(state, memory, pc, word, kind, addr)?;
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

        assert_unsupported(0xD51B_00E5); // msr dczid_el0, x5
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
