//! JIT launch probe and executable code cache.
//!
//! The runtime always has the ARM64 interpreter, and may additionally
//! translate guest code to host machine code. This module owns the platform
//! checks for that optional backend, as described by
//! `docs/ios-rescope-plan.md` ("JIT enablement"):
//!
//! - [`probe`] tries to allocate executable memory once at launch and returns
//!   a [`JitStatus`]. It never fails or panics: when the host refuses, the
//!   status keeps the interpreter backend and records the operating system
//!   reason.
//! - [`CodeCache`] is a bounded block of executable memory. Generated code is
//!   written while the block is writable, then [`CodeCache::seal`] flushes the
//!   instruction cache and makes the block executable.
//!
//! Write and execute are never enabled together where the host can enforce
//! it. On Apple platforms with a `MAP_JIT` region, the per-thread
//! `pthread_jit_write_protect_np` toggle enforces W^X while the page table
//! stays readable, writable and executable. Everywhere else the block is
//! mapped read/write, written, and switched to read/execute with `mprotect`
//! at seal time, so it is never writable and executable at once.

use std::fmt;
use std::io;

#[cfg(test)]
use std::sync::atomic::{AtomicIsize, Ordering};

/// Largest block a [`CodeCache`] may reserve.
///
/// Generated code lives in bounded per-guest memory. 16 MiB is far above the
/// working set of translated blocks while keeping one guest from exhausting
/// the address space.
pub const MAX_CODE_CACHE_SIZE: usize = 16 * 1024 * 1024;

/// Length of the throwaway mapping used by [`probe`].
///
/// A multiple of both the 4 KiB Linux page and the 16 KiB Apple arm64 page, so
/// `munmap` releases it whole on every supported host.
const PROBE_LEN: usize = 16 * 1024;

const PROT_READ_WRITE: libc::c_int = libc::PROT_READ | libc::PROT_WRITE;
const PROT_READ_EXEC: libc::c_int = libc::PROT_READ | libc::PROT_EXEC;
const PROT_READ_WRITE_EXEC: libc::c_int = libc::PROT_READ | libc::PROT_WRITE | libc::PROT_EXEC;

#[cfg(target_vendor = "apple")]
const MAP_ANON: libc::c_int = libc::MAP_ANON;
#[cfg(not(target_vendor = "apple"))]
const MAP_ANON: libc::c_int = libc::MAP_ANONYMOUS;

/// Backend the runtime uses to execute guest code.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum JitBackend {
    /// Translate guest code to host machine code.
    Jit,
    /// Execute guest code with the portable ARM64 interpreter.
    Interpreter,
}

impl JitBackend {
    /// Stable lowercase name, used in status output.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Jit => "jit",
            Self::Interpreter => "interpreter",
        }
    }
}

/// Outcome of the launch probe.
///
/// The runtime panel shows [`Display`](fmt::Display) or the stable
/// [`serialize`](JitStatus::serialize) form, and uses `available` to decide
/// whether to offer JIT opt-in.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct JitStatus {
    /// Whether executable code generation is usable on this host.
    pub available: bool,
    /// Backend the runtime should use.
    pub backend: JitBackend,
    /// Why JIT is unavailable, when it is.
    pub reason: Option<String>,
}

impl JitStatus {
    /// Status when the probe succeeded and the JIT backend is usable.
    pub fn jit() -> Self {
        Self {
            available: true,
            backend: JitBackend::Jit,
            reason: None,
        }
    }

    /// Status when the probe failed and the interpreter must be used.
    pub fn interpreter(reason: impl Into<String>) -> Self {
        Self {
            available: false,
            backend: JitBackend::Interpreter,
            reason: Some(reason.into()),
        }
    }

    /// Stable single-line form for logs and the runtime panel.
    ///
    /// Semicolons inside the reason are replaced with commas so the result
    /// stays one `key=value;...` record.
    pub fn serialize(&self) -> String {
        let mut out = format!(
            "backend={};available={}",
            self.backend.as_str(),
            self.available
        );
        if let Some(reason) = &self.reason {
            out.push_str(";reason=");
            out.push_str(&reason.replace(';', ","));
        }
        out
    }
}

impl fmt::Display for JitStatus {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.available {
            write!(f, "JIT available (backend: {})", self.backend.as_str())
        } else {
            write!(f, "JIT unavailable (backend: {})", self.backend.as_str())?;
            if let Some(reason) = &self.reason {
                write!(f, ": {reason}")?;
            }
            Ok(())
        }
    }
}

/// A failed code cache operation.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum JitError {
    /// A reservation had length zero.
    InvalidSize {
        /// Requested length in bytes.
        len: usize,
    },
    /// A reservation exceeded [`MAX_CODE_CACHE_SIZE`].
    TooLarge {
        /// Requested length in bytes.
        len: usize,
        /// Largest accepted length.
        max: usize,
    },
    /// The host refused to reserve code memory.
    Reserve {
        /// Requested length in bytes.
        len: usize,
        /// Operating system error number.
        errno: i32,
    },
    /// The host refused to make the block executable.
    Protect {
        /// Operating system error number.
        errno: i32,
    },
    /// The block was sealed and is no longer writable.
    Sealed,
    /// A write did not fit in the reserved block.
    OutOfSpace {
        /// Bytes already written.
        written: usize,
        /// Bytes the rejected write wanted to add.
        len: usize,
        /// Reserved capacity in bytes.
        capacity: usize,
    },
}

impl fmt::Display for JitError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidSize { len } => write!(f, "code cache size {len} is invalid"),
            Self::TooLarge { len, max } => {
                write!(
                    f,
                    "code cache request of {len} bytes exceeds the {max} byte limit"
                )
            }
            Self::Reserve { len, errno } => write!(
                f,
                "cannot reserve {len} bytes of code memory: {}",
                io::Error::from_raw_os_error(*errno)
            ),
            Self::Protect { errno } => write!(
                f,
                "cannot make code cache executable: {}",
                io::Error::from_raw_os_error(*errno)
            ),
            Self::Sealed => write!(f, "code cache is sealed and no longer writable"),
            Self::OutOfSpace {
                written,
                len,
                capacity,
            } => write!(
                f,
                "writing {len} bytes at offset {written} exceeds the {capacity} byte code cache"
            ),
        }
    }
}

impl std::error::Error for JitError {}

/// How write/execute separation is enforced for a code cache.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum WriteMode {
    /// `MAP_JIT` region; the per-thread write-protect toggle enforces W^X.
    #[cfg(target_vendor = "apple")]
    ThreadToggle,
    /// Ordinary mapping; `mprotect` switches it between writable and
    /// executable.
    Mprotect,
}

/// A bounded block of executable memory.
///
/// The block starts writable. [`write`](CodeCache::write) appends generated
/// code and [`seal`](CodeCache::seal) flushes the instruction cache and makes
/// the block executable. Once sealed it is no longer writable and further
/// writes are rejected with [`JitError::Sealed`]. The mapping is released on
/// drop.
pub struct CodeCache {
    ptr: *mut u8,
    len: usize,
    written: usize,
    sealed: bool,
    mode: WriteMode,
}

// SAFETY: a `CodeCache` owns its mapping exclusively, and no method touches it
// from another thread implicitly; moving it moves that ownership. The MAP_JIT
// write-protect toggle is per-thread, and `write`, `seal` and `drop` restore
// it on whichever thread runs them.
unsafe impl Send for CodeCache {}

impl CodeCache {
    /// Reserves `len` bytes, rounded up to a whole number of pages.
    ///
    /// `len` must be non-zero and at most [`MAX_CODE_CACHE_SIZE`]. On Apple
    /// hosts a `MAP_JIT` region is preferred; when the kernel rejects it, the
    /// block falls back to an ordinary writable mapping sealed with
    /// `mprotect`.
    pub fn reserve(len: usize) -> Result<Self, JitError> {
        if len == 0 {
            return Err(JitError::InvalidSize { len });
        }
        if len > MAX_CODE_CACHE_SIZE {
            return Err(JitError::TooLarge {
                len,
                max: MAX_CODE_CACHE_SIZE,
            });
        }
        let page = page_size();
        let len = (len + page - 1) & !(page - 1);
        let (ptr, mode) = reserve_code_region(len)?;
        Ok(Self {
            ptr,
            len,
            written: 0,
            sealed: false,
            mode,
        })
    }

    /// Appends generated code to the block.
    ///
    /// Fails with [`JitError::Sealed`] once [`seal`](CodeCache::seal) ran, or
    /// with [`JitError::OutOfSpace`] when `bytes` does not fit. The
    /// instruction cache is flushed for the written range.
    pub fn write(&mut self, bytes: &[u8]) -> Result<(), JitError> {
        if self.sealed {
            return Err(JitError::Sealed);
        }
        if bytes.is_empty() {
            return Ok(());
        }
        let end = self
            .written
            .checked_add(bytes.len())
            .ok_or(JitError::OutOfSpace {
                written: self.written,
                len: bytes.len(),
                capacity: self.len,
            })?;
        if end > self.len {
            return Err(JitError::OutOfSpace {
                written: self.written,
                len: bytes.len(),
                capacity: self.len,
            });
        }
        match self.mode {
            #[cfg(target_vendor = "apple")]
            WriteMode::ThreadToggle => {
                // SAFETY: `self.ptr` is a live MAP_JIT mapping owned by
                // `self`, and the destination range was bounds checked
                // against `self.len`. `bytes` cannot alias the mapping: no API
                // hands out a readable view of it. The write scope restores
                // thread write protection even on unwind.
                unsafe {
                    let _scope = WriteScope::enter();
                    std::ptr::copy_nonoverlapping(
                        bytes.as_ptr(),
                        self.ptr.add(self.written),
                        bytes.len(),
                    );
                    flush_instruction_cache(self.ptr.add(self.written), bytes.len());
                }
            }
            WriteMode::Mprotect => {
                // SAFETY: the block is still writable, so it was never
                // switched to executable-only, and the destination range was
                // bounds checked against `self.len`. `bytes` cannot alias the
                // mapping.
                unsafe {
                    std::ptr::copy_nonoverlapping(
                        bytes.as_ptr(),
                        self.ptr.add(self.written),
                        bytes.len(),
                    );
                    flush_instruction_cache(self.ptr.add(self.written), bytes.len());
                }
            }
        }
        self.written = end;
        Ok(())
    }

    /// Flushes the instruction cache and makes the block executable.
    ///
    /// Sealing an already sealed block is a no-op. On Apple hosts with a
    /// `MAP_JIT` region this re-enables thread write protection; elsewhere it
    /// switches the mapping from read/write to read/execute with `mprotect`.
    /// When the protection change fails the block stays writable and the
    /// runtime should disable JIT.
    pub fn seal(&mut self) -> Result<(), JitError> {
        if self.sealed {
            return Ok(());
        }
        // SAFETY: `self.ptr`/`self.len` describe a live mapping owned by
        // `self`.
        unsafe { flush_instruction_cache(self.ptr, self.len) };
        match self.mode {
            #[cfg(target_vendor = "apple")]
            WriteMode::ThreadToggle => {
                // SAFETY: enabling write protection only restores the thread
                // default; it is idempotent.
                unsafe { set_thread_write_protection(true) };
            }
            WriteMode::Mprotect => {
                // SAFETY: `self.ptr`/`self.len` describe a live mapping owned
                // by `self`; changing its protection does not move it.
                let result = unsafe { libc::mprotect(self.ptr.cast(), self.len, PROT_READ_EXEC) };
                if result != 0 {
                    return Err(JitError::Protect {
                        errno: last_errno(),
                    });
                }
            }
        }
        self.sealed = true;
        Ok(())
    }

    /// Reserved capacity in bytes (a whole number of pages).
    pub fn capacity(&self) -> usize {
        self.len
    }

    /// Bytes written so far.
    pub fn written(&self) -> usize {
        self.written
    }

    /// Whether the block is still writable.
    pub fn is_writable(&self) -> bool {
        !self.sealed
    }

    /// Whether [`seal`](CodeCache::seal) completed.
    pub fn is_sealed(&self) -> bool {
        self.sealed
    }

    /// Entry address of the sealed block, or `None` while writable.
    ///
    /// Executing the bytes is the caller's responsibility: the block holds
    /// guest-derived code, which the runtime treats as untrusted.
    pub fn executable_ptr(&self) -> Option<*const u8> {
        if self.sealed {
            Some(self.ptr)
        } else {
            None
        }
    }
}

impl Drop for CodeCache {
    fn drop(&mut self) {
        #[cfg(target_vendor = "apple")]
        if self.mode == WriteMode::ThreadToggle && !self.sealed {
            // Do not leave the thread in write mode after the cache is gone.
            // SAFETY: restoring write protection has no preconditions.
            unsafe { set_thread_write_protection(true) };
        }
        release_region(self.ptr, self.len);
    }
}

impl fmt::Debug for CodeCache {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CodeCache")
            .field("ptr", &self.ptr)
            .field("capacity", &self.len)
            .field("written", &self.written)
            .field("sealed", &self.sealed)
            .field("mode", &self.mode)
            .finish()
    }
}

/// Probes the host for executable code memory.
///
/// Never fails and never panics: it maps a small throwaway region, checks that
/// the host allows executable memory, unmaps it and reports a [`JitStatus`].
/// When the host refuses, the status keeps the interpreter backend and the
/// operating system error as the reason.
pub fn probe() -> JitStatus {
    match probe_executable_memory() {
        Ok(()) => JitStatus::jit(),
        Err(reason) => JitStatus::interpreter(reason),
    }
}

#[cfg(target_vendor = "apple")]
fn probe_executable_memory() -> Result<(), String> {
    let flags = libc::MAP_PRIVATE | MAP_ANON | libc::MAP_JIT;
    match reserve_region(PROBE_LEN, PROT_READ_WRITE_EXEC, flags) {
        Ok(ptr) => {
            release_region(ptr, PROBE_LEN);
            Ok(())
        }
        Err(jit_errno) => {
            let jit_error = io::Error::from_raw_os_error(jit_errno);
            let ptr = reserve_region(PROBE_LEN, libc::PROT_NONE, libc::MAP_PRIVATE | MAP_ANON)
                .map_err(|errno| {
                    format!(
                        "mmap(MAP_JIT, RWX) failed: {jit_error}; anonymous mmap failed: {}",
                        io::Error::from_raw_os_error(errno)
                    )
                })?;
            // SAFETY: `ptr` is a live PROT_NONE mapping of PROBE_LEN bytes
            // owned here; mprotect changes its protection without moving it.
            let result = unsafe { libc::mprotect(ptr.cast(), PROBE_LEN, PROT_READ_WRITE_EXEC) };
            let protect_errno = last_errno();
            release_region(ptr, PROBE_LEN);
            if result == 0 {
                Ok(())
            } else {
                Err(format!(
                    "mmap(MAP_JIT, RWX) failed: {jit_error}; mprotect(RWX) failed: {}",
                    io::Error::from_raw_os_error(protect_errno)
                ))
            }
        }
    }
}

#[cfg(not(target_vendor = "apple"))]
fn probe_executable_memory() -> Result<(), String> {
    let ptr = reserve_region(
        PROBE_LEN,
        PROT_READ_WRITE_EXEC,
        libc::MAP_PRIVATE | MAP_ANON,
    )
    .map_err(|errno| {
        format!(
            "anonymous RWX mmap failed: {}",
            io::Error::from_raw_os_error(errno)
        )
    })?;
    release_region(ptr, PROBE_LEN);
    Ok(())
}

/// Reserves a code region, preferring a `MAP_JIT` region on Apple hosts.
#[cfg(target_vendor = "apple")]
fn reserve_code_region(len: usize) -> Result<(*mut u8, WriteMode), JitError> {
    let flags = libc::MAP_PRIVATE | MAP_ANON | libc::MAP_JIT;
    match reserve_region(len, PROT_READ_WRITE_EXEC, flags) {
        Ok(ptr) => Ok((ptr, WriteMode::ThreadToggle)),
        Err(_) => reserve_region(len, PROT_READ_WRITE, libc::MAP_PRIVATE | MAP_ANON)
            .map(|ptr| (ptr, WriteMode::Mprotect))
            .map_err(|errno| JitError::Reserve { len, errno }),
    }
}

/// Reserves a writable code region.
#[cfg(not(target_vendor = "apple"))]
fn reserve_code_region(len: usize) -> Result<(*mut u8, WriteMode), JitError> {
    reserve_region(len, PROT_READ_WRITE, libc::MAP_PRIVATE | MAP_ANON)
        .map(|ptr| (ptr, WriteMode::Mprotect))
        .map_err(|errno| JitError::Reserve { len, errno })
}

/// Maps an anonymous region with `prot` and `flags`.
fn reserve_region(len: usize, prot: libc::c_int, flags: libc::c_int) -> Result<*mut u8, i32> {
    // SAFETY: a fresh anonymous mapping has no aliasing or lifetime
    // preconditions; the returned pointer is owned by the caller until it is
    // passed to `release_region`.
    let ptr = unsafe { libc::mmap(std::ptr::null_mut(), len, prot, flags, -1, 0) };
    if ptr == libc::MAP_FAILED {
        return Err(last_errno());
    }
    #[cfg(test)]
    LIVE_MAPPINGS.fetch_add(1, Ordering::SeqCst);
    Ok(ptr.cast())
}

/// Releases a region returned by [`reserve_region`].
fn release_region(ptr: *mut u8, len: usize) {
    // SAFETY: `ptr` and `len` come from a successful `reserve_region` and are
    // released exactly once, by `CodeCache::drop` or by the probe.
    unsafe { libc::munmap(ptr.cast(), len) };
    #[cfg(test)]
    LIVE_MAPPINGS.fetch_sub(1, Ordering::SeqCst);
}

/// Host page size, used to round code cache reservations.
fn page_size() -> usize {
    // SAFETY: `sysconf` has no memory-safety preconditions.
    let size = unsafe { libc::sysconf(libc::_SC_PAGESIZE) };
    if size > 0 {
        size as usize
    } else {
        // Every supported host is at least 4 KiB; this only covers a
        // `sysconf` failure that should not happen.
        4096
    }
}

fn last_errno() -> i32 {
    io::Error::last_os_error().raw_os_error().unwrap_or(0)
}

/// Flushes the instruction cache for `len` bytes at `start`.
///
/// On Apple hosts this calls `sys_icache_invalidate`. On AArch64 Linux it runs
/// the architectural maintenance: clean data cache lines to the point of
/// unification, invalidate the matching instruction cache lines, and
/// synchronize (`dc cvau`, `dsb ish`, `ic ivau`, `dsb ish`, `isb`) using the
/// line sizes from `CTR_EL0`. On x86 and other hosts whose instruction cache
/// is coherent with data writes it does nothing.
///
/// # Safety
/// `start` must point into a live mapping of at least `len` bytes, and the
/// range must not be executed while it is flushed.
unsafe fn flush_instruction_cache(start: *mut u8, len: usize) {
    if len == 0 {
        return;
    }
    #[cfg(target_vendor = "apple")]
    {
        // SAFETY: the caller guarantees the range is mapped.
        unsafe { sys_icache_invalidate(start.cast(), len) };
    }
    #[cfg(all(not(target_vendor = "apple"), target_arch = "aarch64"))]
    {
        // SAFETY: the caller guarantees the range is mapped.
        unsafe { flush_instruction_cache_aarch64(start, len) };
    }
    #[cfg(all(not(target_vendor = "apple"), not(target_arch = "aarch64")))]
    {
        // x86 and friends keep the instruction cache coherent with data
        // writes, so no maintenance is needed.
        let _ = (start, len);
    }
}

/// AArch64 instruction cache maintenance for a freshly written range.
///
/// # Safety
/// `start` must point into a live mapping of at least `len` bytes, and the
/// range must not be executed concurrently.
#[cfg(all(not(target_vendor = "apple"), target_arch = "aarch64"))]
unsafe fn flush_instruction_cache_aarch64(start: *mut u8, len: usize) {
    use std::arch::asm;

    // CTR_EL0 encodes the minimum cache line sizes: IminLine in bits 0-3 and
    // DminLine in bits 16-19, as log2 of the number of 4-byte words.
    let ctr: u64;
    // SAFETY: reading CTR_EL0 is unprivileged and has no memory effects.
    unsafe { asm!("mrs {}, ctr_el0", out(reg) ctr, options(nomem, nostack)) };
    let data_line = 4usize << ((ctr >> 16) & 0xf);
    let instruction_line = 4usize << (ctr & 0xf);
    let end = start as usize + len;

    let mut addr = start as usize & !(data_line - 1);
    while addr < end {
        // SAFETY: cleaning a data cache line for an address in the caller's
        // mapping has no side effects beyond cache maintenance.
        unsafe { asm!("dc cvau, {}", in(reg) addr, options(nostack)) };
        addr += data_line;
    }
    // SAFETY: barrier instructions have no operands.
    unsafe { asm!("dsb ish", options(nostack)) };

    let mut addr = start as usize & !(instruction_line - 1);
    while addr < end {
        // SAFETY: invalidating an instruction cache line for an address in
        // the caller's mapping has no side effects beyond cache maintenance.
        unsafe { asm!("ic ivau, {}", in(reg) addr, options(nostack)) };
        addr += instruction_line;
    }
    // SAFETY: barrier instructions have no operands.
    unsafe { asm!("dsb ish", "isb", options(nostack)) };
}

#[cfg(target_vendor = "apple")]
extern "C" {
    /// Toggles `MAP_JIT` write protection for the calling thread.
    fn pthread_jit_write_protect_np(enabled: libc::c_int);
    /// Flushes the instruction cache over an address range.
    fn sys_icache_invalidate(start: *mut libc::c_void, len: libc::size_t);
}

/// Enables or disables `MAP_JIT` write protection for the current thread.
///
/// # Safety
/// The toggle is thread-local and applies to every `MAP_JIT` page the thread
/// can reach. The caller must own the code it writes and must not execute
/// generated code on this thread while protection is disabled.
#[cfg(target_vendor = "apple")]
unsafe fn set_thread_write_protection(enabled: bool) {
    // SAFETY: the caller guarantees the toggle is safe for its mappings; the
    // FFI call itself has no pointer arguments.
    unsafe { pthread_jit_write_protect_np(enabled as libc::c_int) };
}

/// Restores `MAP_JIT` thread write protection when dropped.
#[cfg(target_vendor = "apple")]
struct WriteScope;

#[cfg(target_vendor = "apple")]
impl WriteScope {
    /// Disables `MAP_JIT` write protection until the guard drops.
    ///
    /// # Safety
    /// Same contract as [`set_thread_write_protection`]: the caller owns the
    /// pages it writes and keeps this thread from executing them meanwhile.
    unsafe fn enter() -> Self {
        // SAFETY: forwarded from the caller.
        unsafe { set_thread_write_protection(false) };
        Self
    }
}

#[cfg(target_vendor = "apple")]
impl Drop for WriteScope {
    fn drop(&mut self) {
        // SAFETY: enabling write protection only restores the thread default;
        // it cannot invalidate any Rust reference.
        unsafe { set_thread_write_protection(true) };
    }
}

#[cfg(test)]
static LIVE_MAPPINGS: AtomicIsize = AtomicIsize::new(0);

#[cfg(test)]
fn live_mappings() -> isize {
    LIVE_MAPPINGS.load(Ordering::SeqCst)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{Mutex, MutexGuard};

    /// Mapping-count assertions race otherwise: cargo runs tests in parallel.
    static TEST_LOCK: Mutex<()> = Mutex::new(());

    fn serial() -> MutexGuard<'static, ()> {
        TEST_LOCK
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    #[test]
    fn probe_returns_status_without_panicking() {
        let _guard = serial();
        let before = live_mappings();
        let status = probe();
        assert_eq!(live_mappings(), before, "probe leaked a mapping");
        assert_eq!(status.available, status.backend == JitBackend::Jit);
        assert_eq!(status.reason.is_none(), status.available);
        assert!(status.serialize().contains("backend="));
    }

    #[test]
    fn code_cache_write_seal_state_machine() {
        let _guard = serial();
        let before = live_mappings();
        let mut cache = CodeCache::reserve(64).unwrap();
        assert_eq!(live_mappings(), before + 1);
        assert!(cache.is_writable());
        assert!(!cache.is_sealed());
        assert!(cache.executable_ptr().is_none());
        assert!(cache.capacity() >= 64);
        assert_eq!(cache.capacity() % page_size(), 0);

        // An AArch64 `nop`, written but never executed: the host is not the
        // guest architecture.
        cache.write(&[0x1f, 0x20, 0x03, 0xd5]).unwrap();
        assert_eq!(cache.written(), 4);

        cache.seal().unwrap();
        assert!(cache.is_sealed());
        assert!(!cache.is_writable());
        assert!(cache.executable_ptr().is_some());
        // Sealing twice is a no-op.
        cache.seal().unwrap();

        drop(cache);
        assert_eq!(live_mappings(), before);
    }

    #[test]
    fn write_after_seal_is_rejected() {
        let _guard = serial();
        let mut cache = CodeCache::reserve(16).unwrap();
        cache.seal().unwrap();
        assert_eq!(cache.write(b"\x00"), Err(JitError::Sealed));
        assert_eq!(cache.write(&[]), Err(JitError::Sealed));
    }

    #[test]
    fn oversized_reservation_is_rejected() {
        let _guard = serial();
        assert_eq!(
            CodeCache::reserve(0).unwrap_err(),
            JitError::InvalidSize { len: 0 }
        );
        assert_eq!(
            CodeCache::reserve(MAX_CODE_CACHE_SIZE + 1).unwrap_err(),
            JitError::TooLarge {
                len: MAX_CODE_CACHE_SIZE + 1,
                max: MAX_CODE_CACHE_SIZE,
            }
        );
    }

    #[test]
    fn write_past_reservation_is_rejected() {
        let _guard = serial();
        let mut cache = CodeCache::reserve(1).unwrap();
        let capacity = cache.capacity();
        cache.write(&vec![0u8; capacity]).unwrap();
        assert_eq!(
            cache.write(&[0]),
            Err(JitError::OutOfSpace {
                written: capacity,
                len: 1,
                capacity,
            })
        );
    }

    #[test]
    fn status_display_and_serialization() {
        let on = JitStatus::jit();
        assert!(on.available);
        assert_eq!(on.backend, JitBackend::Jit);
        assert_eq!(on.reason, None);
        assert_eq!(on.serialize(), "backend=jit;available=true");
        assert_eq!(on.to_string(), "JIT available (backend: jit)");

        let off = JitStatus::interpreter("anonymous RWX mmap failed; denied");
        assert!(!off.available);
        assert_eq!(off.backend, JitBackend::Interpreter);
        assert_eq!(
            off.serialize(),
            "backend=interpreter;available=false;reason=anonymous RWX mmap failed, denied"
        );
        assert_eq!(
            off.to_string(),
            "JIT unavailable (backend: interpreter): anonymous RWX mmap failed; denied"
        );
    }
}
