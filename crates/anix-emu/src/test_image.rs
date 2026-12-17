//! Hand-assembled aarch64 Linux test images and temporary directories.
//!
//! The tiny program is equivalent to
//!
//! ```c
//! write(1, "ok\n", 3);
//! exit(3);
//! ```
//!
//! and is built from raw instruction words so the tests need no external
//! toolchain and no binary fixtures.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

pub const ET_EXEC: u16 = 2;
/// Base address of the `ET_EXEC` test image.
pub const EXEC_BASE: u64 = 0x0040_0000;
/// File offset (and offset from the image base) of the first instruction.
pub const CODE_OFFSET: u64 = 0x78;

/// `write(1, "ok\n", 3); exit(3);`
const WRITE_EXIT: [u32; 8] = [
    0xD280_0020, // movz x0, #1      ; fd = stdout
    0x1000_00E1, // adr  x1, msg     ; buffer
    0xD280_0062, // movz x2, #3      ; count
    0xD280_0808, // movz x8, #64     ; __NR_write
    0xD400_0001, // svc  #0
    0xD280_0060, // movz x0, #3      ; exit status
    0xD280_0BA8, // movz x8, #93     ; __NR_exit
    0xD400_0001, // svc  #0
];

/// The static `write`/`exit` program as an ELF image of type `etype`.
pub fn tiny_elf(etype: u16) -> Vec<u8> {
    build(etype, &WRITE_EXIT, b"ok\n")
}

/// An ELF image whose only instruction branches to itself.
pub fn loop_elf() -> Vec<u8> {
    build(ET_EXEC, &[0x1400_0000], b"") // b #0
}

/// An ELF image with a `PT_INTERP` program header.
pub fn elf_with_interp(interp: &str) -> Vec<u8> {
    let base = EXEC_BASE;
    let phnum = 2u16;
    let headers = 64 + phnum as usize * 56;
    let interp_offset = headers;
    let interp_bytes = interp.as_bytes();
    let mut image = vec![0u8; headers + interp_bytes.len() + 1];
    write_header(&mut image, ET_EXEC, base + headers as u64, phnum);

    // PT_LOAD covering the headers.
    let ph = 64;
    put_u32(&mut image, ph, 1); // PT_LOAD
    put_u32(&mut image, ph + 4, 5); // PF_R | PF_X
    put_u64(&mut image, ph + 8, 0); // offset
    put_u64(&mut image, ph + 16, base); // vaddr
    put_u64(&mut image, ph + 24, base); // paddr
    put_u64(&mut image, ph + 32, headers as u64); // filesz
    put_u64(&mut image, ph + 40, headers as u64); // memsz
    put_u64(&mut image, ph + 48, 0x1000); // align

    // PT_INTERP pointing at the interpreter path.
    let ph = 64 + 56;
    put_u32(&mut image, ph, 3); // PT_INTERP
    put_u64(&mut image, ph + 8, interp_offset as u64);
    put_u64(&mut image, ph + 16, base + interp_offset as u64);
    put_u64(&mut image, ph + 32, interp_bytes.len() as u64 + 1);
    put_u64(&mut image, ph + 40, interp_bytes.len() as u64 + 1);
    put_u64(&mut image, ph + 48, 1);

    image[interp_offset..interp_offset + interp_bytes.len()].copy_from_slice(interp_bytes);
    image
}

fn build(etype: u16, code: &[u32], data: &[u8]) -> Vec<u8> {
    let base = if etype == ET_EXEC { EXEC_BASE } else { 0 };
    let entry = base + CODE_OFFSET;
    let mut code_bytes: Vec<u8> = code.iter().flat_map(|word| word.to_le_bytes()).collect();
    code_bytes.extend_from_slice(data);
    let filesz = CODE_OFFSET as usize + code_bytes.len();
    let mut image = vec![0u8; filesz];
    write_header(&mut image, etype, entry, 1);

    let ph = 64;
    put_u32(&mut image, ph, 1); // PT_LOAD
    put_u32(&mut image, ph + 4, 5); // PF_R | PF_X
    put_u64(&mut image, ph + 8, 0); // offset
    put_u64(&mut image, ph + 16, base); // vaddr
    put_u64(&mut image, ph + 24, base); // paddr
    put_u64(&mut image, ph + 32, filesz as u64); // filesz
    put_u64(&mut image, ph + 40, filesz as u64); // memsz
    put_u64(&mut image, ph + 48, 0x1000); // align

    image[CODE_OFFSET as usize..].copy_from_slice(&code_bytes);
    image
}

fn write_header(image: &mut [u8], etype: u16, entry: u64, phnum: u16) {
    image[0..4].copy_from_slice(b"\x7fELF");
    image[4] = 2; // ELFCLASS64
    image[5] = 1; // ELFDATA2LSB
    image[6] = 1; // EV_CURRENT
    put_u16(image, 16, etype);
    put_u16(image, 18, 183); // EM_AARCH64
    put_u32(image, 20, 1); // EV_CURRENT
    put_u64(image, 24, entry);
    put_u64(image, 32, 64); // e_phoff
    put_u16(image, 52, 64); // e_ehsize
    put_u16(image, 54, 56); // e_phentsize
    put_u16(image, 56, phnum);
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
pub struct TempDir {
    path: PathBuf,
}

impl TempDir {
    /// Creates a unique directory under the system temporary directory.
    pub fn new(tag: &str) -> Self {
        static COUNTER: AtomicU64 = AtomicU64::new(0);
        let unique = COUNTER.fetch_add(1, Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!(
            "anix-emu-{tag}-{}-{unique}",
            std::process::id()
        ));
        std::fs::create_dir_all(&path).expect("create temporary directory");
        Self { path }
    }

    /// The directory path.
    pub fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.path);
    }
}
