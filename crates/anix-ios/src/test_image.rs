//! Hand-assembled aarch64 ELF images and temporary directories for FFI tests.
//!
//! The images mirror the pattern of `anix_emu`'s test helper: raw instruction
//! words, a single `PT_LOAD` segment, and no external toolchain or binary
//! fixtures. They are private to this crate's tests.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

/// `ET_EXEC`.
const ET_EXEC: u16 = 2;
/// `EM_AARCH64`.
const EM_AARCH64: u16 = 183;
/// Base address of the test images.
const BASE: u64 = 0x0040_0000;
/// File offset (and offset from the base) of the first instruction.
const CODE_OFFSET: u64 = 0x78;

/// `write(1, "ok\n", 3); exit(3);`
pub(crate) fn write_exit() -> Vec<u8> {
    build(
        &[
            0xD280_0020, // movz x0, #1      ; fd = stdout
            0x1000_00E1, // adr  x1, msg     ; buffer
            0xD280_0062, // movz x2, #3      ; count
            0xD280_0808, // movz x8, #64     ; __NR_write
            0xD400_0001, // svc  #0
            0xD280_0060, // movz x0, #3      ; exit status
            0xD280_0BA8, // movz x8, #93     ; __NR_exit
            0xD400_0001, // svc  #0
        ],
        b"ok\n",
    )
}

/// An image whose only instruction branches to itself.
pub(crate) fn loop_forever() -> Vec<u8> {
    build(&[0x1400_0000], b"") // b #0
}

/// `read(0, sp, 5); write(1, sp, n); exit(0);`
pub(crate) fn echo_stdin() -> Vec<u8> {
    build(
        &[
            0xD280_0000, // movz x0, #0      ; fd = stdin
            0x9100_03E1, // mov  x1, sp      ; buffer
            0xD280_00A2, // movz x2, #5      ; count
            0xD280_07E8, // movz x8, #63     ; __NR_read
            0xD400_0001, // svc  #0
            0xAA00_03E2, // mov  x2, x0      ; count = read result
            0xD280_0020, // movz x0, #1      ; fd = stdout
            0x9100_03E1, // mov  x1, sp      ; buffer
            0xD280_0808, // movz x8, #64     ; __NR_write
            0xD400_0001, // svc  #0
            0xD280_0000, // movz x0, #0      ; exit status
            0xD280_0BA8, // movz x8, #93     ; __NR_exit
            0xD400_0001, // svc  #0
        ],
        b"",
    )
}

fn build(code: &[u32], data: &[u8]) -> Vec<u8> {
    let mut segment: Vec<u8> = code.iter().flat_map(|word| word.to_le_bytes()).collect();
    segment.extend_from_slice(data);
    let filesz = CODE_OFFSET as usize + segment.len();
    let mut image = vec![0u8; filesz];

    image[0..4].copy_from_slice(b"\x7fELF");
    image[4] = 2; // ELFCLASS64
    image[5] = 1; // ELFDATA2LSB
    image[6] = 1; // EV_CURRENT
    put_u16(&mut image, 16, ET_EXEC);
    put_u16(&mut image, 18, EM_AARCH64);
    put_u32(&mut image, 20, 1); // EV_CURRENT
    put_u64(&mut image, 24, BASE + CODE_OFFSET); // e_entry
    put_u64(&mut image, 32, 64); // e_phoff
    put_u16(&mut image, 52, 64); // e_ehsize
    put_u16(&mut image, 54, 56); // e_phentsize
    put_u16(&mut image, 56, 1); // e_phnum

    let ph = 64;
    put_u32(&mut image, ph, 1); // PT_LOAD
    put_u32(&mut image, ph + 4, 5); // PF_R | PF_X
    put_u64(&mut image, ph + 8, 0); // offset
    put_u64(&mut image, ph + 16, BASE); // vaddr
    put_u64(&mut image, ph + 24, BASE); // paddr
    put_u64(&mut image, ph + 32, filesz as u64); // filesz
    put_u64(&mut image, ph + 40, filesz as u64); // memsz
    put_u64(&mut image, ph + 48, 0x1000); // align

    image[CODE_OFFSET as usize..].copy_from_slice(&segment);
    image
}

fn put_u16(image: &mut [u8], offset: usize, value: u16) {
    image[offset..offset + 2].copy_from_slice(&value.to_le_bytes());
}

fn put_u32(image: &mut [u8], offset: usize, value: u32) {
    image[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
}

fn put_u64(image: &mut [u8], offset: usize, value: u64) {
    image[offset..offset + 8].copy_from_slice(&value.to_le_bytes());
}

/// A temporary directory removed when dropped.
pub(crate) struct TempDir {
    path: PathBuf,
}

impl TempDir {
    /// Creates a unique directory under the system temporary directory.
    pub(crate) fn new(tag: &str) -> Self {
        static COUNTER: AtomicU64 = AtomicU64::new(0);
        let unique = COUNTER.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "anix-ios-{tag}-{}-{unique}",
            std::process::id()
        ));
        std::fs::create_dir_all(&path).expect("create temporary directory");
        Self { path }
    }

    /// The directory path.
    pub(crate) fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.path);
    }
}
