//! aarch64 Linux ELF loader.
//!
//! [`load`] parses an ELF64 executable, validates the aarch64 machine, class
//! and endianness, and maps every `PT_LOAD` segment into a guest address
//! space with the segment's permissions. Both `ET_EXEC` and `ET_DYN` images
//! are supported; `ET_DYN` takes a load bias. Dynamic executables (`PT_INTERP`)
//! are rejected until the dynamic linker lands.
//!
//! [`build_initial_stack`] lays out the Linux process stack: `argc`, `argv`,
//! `envp`, then the aux vector (`AT_*`) built from [`LoadedImage::auxv`].

use std::collections::BTreeMap;
use std::fmt;

use crate::memory::{AddressSpace, MemoryError, Permissions, PAGE_SIZE};

/// ELF magic bytes.
pub const ELF_MAGIC: [u8; 4] = [0x7F, b'E', b'L', b'F'];
/// `EM_AARCH64`.
pub const EM_AARCH64: u16 = 183;
/// Executable file type.
pub const ET_EXEC: u16 = 2;
/// Position-independent executable file type.
pub const ET_DYN: u16 = 3;

/// `PT_LOAD`.
const PT_LOAD: u32 = 1;
/// `PT_INTERP`.
const PT_INTERP: u32 = 3;
/// Segment is executable.
const PF_X: u32 = 1;
/// Segment is writable.
const PF_W: u32 = 2;
/// Segment is readable.
const PF_R: u32 = 4;

/// `AT_NULL`, end of the aux vector.
pub const AT_NULL: u64 = 0;
/// `AT_PHDR`, address of the program headers.
pub const AT_PHDR: u64 = 3;
/// `AT_PHENT`, size of one program header.
pub const AT_PHENT: u64 = 4;
/// `AT_PHNUM`, number of program headers.
pub const AT_PHNUM: u64 = 5;
/// `AT_PAGESZ`, system page size.
pub const AT_PAGESZ: u64 = 6;
/// `AT_BASE`, interpreter base address (zero for static executables).
pub const AT_BASE: u64 = 7;
/// `AT_FLAGS`, processor-specific flags.
pub const AT_FLAGS: u64 = 8;
/// `AT_ENTRY`, executable entry point.
pub const AT_ENTRY: u64 = 9;

/// Default top of the initial process stack.
pub const DEFAULT_STACK_TOP: u64 = 0x0000_7FFF_FFFF_0000;
/// Default size of the initial process stack.
///
/// The runtime maps this eagerly instead of growing the stack on fault, so it
/// matches the default 8 MiB `RLIMIT_STACK` soft limit.
pub const DEFAULT_STACK_SIZE: u64 = 8 * 1024 * 1024;

/// A parsed `Elf64_Phdr`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ProgramHeader {
    /// Segment type.
    pub p_type: u32,
    /// Segment flags.
    pub flags: u32,
    /// File offset.
    pub offset: u64,
    /// Virtual address.
    pub vaddr: u64,
    /// Physical address.
    pub paddr: u64,
    /// Size in the file.
    pub filesz: u64,
    /// Size in memory.
    pub memsz: u64,
    /// Alignment.
    pub align: u64,
}

impl ProgramHeader {
    /// Guest permissions described by the segment flags.
    pub fn permissions(&self) -> Permissions {
        Permissions {
            read: self.flags & PF_R != 0,
            write: self.flags & PF_W != 0,
            execute: self.flags & PF_X != 0,
        }
    }
}

/// A successfully loaded executable.
#[derive(Clone, Debug)]
pub struct LoadedImage {
    /// Entry point, with the load bias applied.
    pub entry: u64,
    /// Bias added to every virtual address (`0` for `ET_EXEC`).
    pub load_bias: u64,
    /// Lowest loaded address.
    pub base: u64,
    /// First address past the loaded image.
    pub end: u64,
    /// Address of the program headers in guest memory (`AT_PHDR`).
    pub phdr_addr: u64,
    /// Number of program headers (`AT_PHNUM`).
    pub phnum: u16,
    /// Size of one program header (`AT_PHENT`).
    pub phentsize: u16,
    /// The parsed program headers.
    pub phdrs: Vec<ProgramHeader>,
}

impl LoadedImage {
    /// Aux vector entries describing this image.
    pub fn auxv(&self) -> Vec<(u64, u64)> {
        vec![
            (AT_PHDR, self.phdr_addr),
            (AT_PHENT, self.phentsize as u64),
            (AT_PHNUM, self.phnum as u64),
            (AT_PAGESZ, PAGE_SIZE),
            (AT_BASE, 0),
            (AT_FLAGS, 0),
            (AT_ENTRY, self.entry),
        ]
    }
}

/// A failed load or stack setup.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LoadError {
    /// The image ends before a field could be read.
    Truncated {
        /// Bytes needed.
        needed: usize,
        /// Bytes available.
        len: usize,
    },
    /// The image does not start with the ELF magic.
    BadMagic,
    /// The image is not ELF64.
    NotElf64,
    /// The image is not little endian.
    NotLittleEndian,
    /// The image targets a machine other than aarch64.
    UnsupportedMachine(u16),
    /// The image is not an executable.
    UnsupportedType(u16),
    /// The image needs a dynamic linker.
    DynamicExecutable {
        /// Interpreter path from `PT_INTERP`.
        interpreter: String,
    },
    /// A program header is malformed.
    BadProgramHeader {
        /// Index of the header.
        index: usize,
    },
    /// A segment points outside the image.
    SegmentOutsideImage {
        /// Index of the header.
        index: usize,
    },
    /// Guest memory rejected a mapping or access.
    Memory(MemoryError),
    /// The requested stack is too small for its contents.
    StackTooSmall {
        /// Bytes needed.
        need: u64,
        /// Bytes available.
        size: u64,
    },
}

impl fmt::Display for LoadError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Truncated { needed, len } => {
                write!(f, "ELF image truncated: need {needed} bytes, have {len}")
            }
            Self::BadMagic => write!(f, "not an ELF image"),
            Self::NotElf64 => write!(f, "not an ELF64 image"),
            Self::NotLittleEndian => write!(f, "ELF image is not little endian"),
            Self::UnsupportedMachine(machine) => {
                write!(f, "unsupported ELF machine {machine}, expected aarch64")
            }
            Self::UnsupportedType(kind) => {
                write!(f, "unsupported ELF type {kind}, expected an executable")
            }
            Self::DynamicExecutable { interpreter } => write!(
                f,
                "dynamic executables are not supported yet: PT_INTERP requests {interpreter}"
            ),
            Self::BadProgramHeader { index } => {
                write!(f, "malformed program header {index}")
            }
            Self::SegmentOutsideImage { index } => {
                write!(f, "segment {index} points outside the ELF image")
            }
            Self::Memory(err) => write!(f, "guest memory error: {err}"),
            Self::StackTooSmall { need, size } => {
                write!(f, "stack of {size} bytes is too small, need {need}")
            }
        }
    }
}

impl std::error::Error for LoadError {}

impl From<MemoryError> for LoadError {
    fn from(err: MemoryError) -> Self {
        Self::Memory(err)
    }
}

struct ElfHeader {
    etype: u16,
    entry: u64,
    phoff: u64,
    phentsize: u16,
    phnum: u16,
    phdrs: Vec<ProgramHeader>,
}

/// Loads `image` into `space` with `load_bias` applied to `ET_DYN` images.
pub fn load(
    image: &[u8],
    space: &mut AddressSpace,
    load_bias: u64,
) -> Result<LoadedImage, LoadError> {
    let header = parse_header(image)?;
    let bias = if header.etype == ET_DYN { load_bias } else { 0 };

    if let Some((index, interp)) = header
        .phdrs
        .iter()
        .enumerate()
        .find(|(_, ph)| ph.p_type == PT_INTERP)
    {
        let start = interp.offset as usize;
        let len = interp.filesz as usize;
        let bytes = image
            .get(start..start.saturating_add(len))
            .ok_or(LoadError::SegmentOutsideImage { index })?;
        let interpreter =
            String::from_utf8_lossy(bytes.split(|b| *b == 0).next().unwrap_or(bytes)).into_owned();
        // TODO(docs/ios-rescope-plan.md "Runtime and userland"): load the
        // dynamic linker and hand it the aux vector once it is implemented.
        return Err(LoadError::DynamicExecutable { interpreter });
    }

    let mut page_permissions: BTreeMap<u64, Permissions> = BTreeMap::new();
    let mut base: Option<u64> = None;
    let mut end: Option<u64> = None;

    for (index, ph) in header.phdrs.iter().enumerate() {
        if ph.p_type != PT_LOAD || ph.memsz == 0 {
            continue;
        }
        if ph.filesz > ph.memsz {
            return Err(LoadError::BadProgramHeader { index });
        }
        if ph
            .offset
            .checked_add(ph.filesz)
            .map_or(true, |segment_end| segment_end > image.len() as u64)
        {
            return Err(LoadError::SegmentOutsideImage { index });
        }
        let vaddr = ph.vaddr.checked_add(bias).ok_or(LoadError::BadProgramHeader { index })?;
        let segment_end = vaddr
            .checked_add(ph.memsz)
            .ok_or(LoadError::BadProgramHeader { index })?;
        let first = vaddr & !(PAGE_SIZE - 1);
        let last = (segment_end - 1) & !(PAGE_SIZE - 1);
        for page in (first..=last).step_by(PAGE_SIZE as usize) {
            let entry = page_permissions.entry(page).or_insert(Permissions::NONE);
            *entry = entry.union(ph.permissions());
        }
        base = Some(base.map_or(first, |value| value.min(first)));
        end = Some(end.map_or(segment_end, |value| value.max(segment_end)));
    }

    let (base, end) = match (base, end) {
        (Some(base), Some(end)) => (base, end),
        _ => {
            return Err(LoadError::BadProgramHeader { index: 0 });
        }
    };

    // Map writable first so segment contents can be copied in, then apply the
    // union of the segment permissions per page.
    for page in page_permissions.keys() {
        space.map(*page, PAGE_SIZE, Permissions::READ_WRITE)?;
    }
    for ph in header.phdrs.iter().filter(|ph| ph.p_type == PT_LOAD && ph.filesz > 0) {
        let vaddr = ph
            .vaddr
            .checked_add(bias)
            .ok_or(LoadError::BadProgramHeader { index: 0 })?;
        let data = &image[ph.offset as usize..(ph.offset + ph.filesz) as usize];
        space.write(vaddr, data)?;
    }
    for (page, perms) in &page_permissions {
        space.protect(*page, PAGE_SIZE, *perms)?;
    }

    let phdr_addr = header
        .phdrs
        .iter()
        .filter(|ph| ph.p_type == PT_LOAD)
        .find(|ph| ph.offset <= header.phoff && header.phoff < ph.offset + ph.filesz)
        .and_then(|ph| {
            ph.vaddr
                .checked_add(bias)?
                .checked_add(header.phoff - ph.offset)
        })
        .ok_or(LoadError::BadProgramHeader { index: 0 })?;

    Ok(LoadedImage {
        entry: header
            .entry
            .checked_add(bias)
            .ok_or(LoadError::BadProgramHeader { index: 0 })?,
        load_bias: bias,
        base,
        end,
        phdr_addr,
        phnum: header.phnum,
        phentsize: header.phentsize,
        phdrs: header.phdrs,
    })
}

fn parse_header(image: &[u8]) -> Result<ElfHeader, LoadError> {
    if image.len() < 16 {
        return Err(LoadError::Truncated {
            needed: 16,
            len: image.len(),
        });
    }
    if image[0..4] != ELF_MAGIC {
        return Err(LoadError::BadMagic);
    }
    if image[4] != 2 {
        return Err(LoadError::NotElf64);
    }
    if image[5] != 1 {
        return Err(LoadError::NotLittleEndian);
    }
    if image.len() < 64 {
        return Err(LoadError::Truncated {
            needed: 64,
            len: image.len(),
        });
    }

    let etype = read_u16(image, 16)?;
    let machine = read_u16(image, 18)?;
    if machine != EM_AARCH64 {
        return Err(LoadError::UnsupportedMachine(machine));
    }
    if etype != ET_EXEC && etype != ET_DYN {
        return Err(LoadError::UnsupportedType(etype));
    }
    let entry = read_u64(image, 24)?;
    let phoff = read_u64(image, 32)?;
    let phentsize = read_u16(image, 54)?;
    let phnum = read_u16(image, 56)?;
    if phnum == 0 || phentsize as usize != 56 {
        return Err(LoadError::BadProgramHeader { index: 0 });
    }
    let table_end = phoff
        .checked_add(phnum as u64 * phentsize as u64)
        .ok_or(LoadError::BadProgramHeader { index: 0 })?;
    if table_end > image.len() as u64 {
        return Err(LoadError::Truncated {
            needed: table_end as usize,
            len: image.len(),
        });
    }

    let mut phdrs = Vec::with_capacity(phnum as usize);
    for index in 0..phnum as usize {
        let offset = phoff as usize + index * phentsize as usize;
        phdrs.push(ProgramHeader {
            p_type: read_u32(image, offset)?,
            flags: read_u32(image, offset + 4)?,
            offset: read_u64(image, offset + 8)?,
            vaddr: read_u64(image, offset + 16)?,
            paddr: read_u64(image, offset + 24)?,
            filesz: read_u64(image, offset + 32)?,
            memsz: read_u64(image, offset + 40)?,
            align: read_u64(image, offset + 48)?,
        });
    }

    Ok(ElfHeader {
        etype,
        entry,
        phoff,
        phentsize,
        phnum,
        phdrs,
    })
}

fn read_u16(image: &[u8], offset: usize) -> Result<u16, LoadError> {
    let bytes = image.get(offset..offset + 2).ok_or(LoadError::Truncated {
        needed: offset + 2,
        len: image.len(),
    })?;
    Ok(u16::from_le_bytes([bytes[0], bytes[1]]))
}

fn read_u32(image: &[u8], offset: usize) -> Result<u32, LoadError> {
    let bytes = image.get(offset..offset + 4).ok_or(LoadError::Truncated {
        needed: offset + 4,
        len: image.len(),
    })?;
    Ok(u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]))
}

fn read_u64(image: &[u8], offset: usize) -> Result<u64, LoadError> {
    let bytes = image.get(offset..offset + 8).ok_or(LoadError::Truncated {
        needed: offset + 8,
        len: image.len(),
    })?;
    Ok(u64::from_le_bytes([
        bytes[0], bytes[1], bytes[2], bytes[3], bytes[4], bytes[5], bytes[6], bytes[7],
    ]))
}

/// Writes the initial Linux process stack and returns the initial `sp`.
///
/// The layout is the standard `argc`, `argv`, `envp`, aux vector sequence,
/// with `sp` 16-byte aligned as the aarch64 ABI requires at process entry.
pub fn build_initial_stack<S: AsRef<[u8]>>(
    space: &mut AddressSpace,
    stack_top: u64,
    stack_size: u64,
    argv: &[S],
    envp: &[S],
    auxv: &[(u64, u64)],
) -> Result<u64, LoadError> {
    if stack_top % PAGE_SIZE != 0 || stack_size == 0 || stack_size % PAGE_SIZE != 0 {
        return Err(LoadError::Memory(MemoryError::Misaligned { addr: stack_top }));
    }
    let stack_base = stack_top
        .checked_sub(stack_size)
        .ok_or(LoadError::Memory(MemoryError::InvalidRange {
            addr: stack_top,
            len: stack_size,
        }))?;

    let strings_len: u64 = argv
        .iter()
        .chain(envp)
        .map(|item| item.as_ref().len() as u64 + 1)
        .sum();
    let pointer_words =
        1 + argv.len() as u64 + 1 + envp.len() as u64 + 1 + 2 * (auxv.len() as u64 + 1);
    let body = pointer_words * 8 + strings_len;
    if body > stack_size {
        return Err(LoadError::StackTooSmall {
            need: body,
            size: stack_size,
        });
    }

    let pad = (stack_top - body) % 16;
    let strings_end = stack_top - pad;
    let strings_start = strings_end - strings_len;
    let sp = strings_start - pointer_words * 8;

    space.map(stack_base, stack_size, Permissions::READ_WRITE)?;

    let mut cursor = strings_start;
    let mut argv_ptrs = Vec::with_capacity(argv.len());
    for arg in argv {
        let bytes = arg.as_ref();
        space.write(cursor, bytes)?;
        space.write(cursor + bytes.len() as u64, &[0])?;
        argv_ptrs.push(cursor);
        cursor += bytes.len() as u64 + 1;
    }
    let mut envp_ptrs = Vec::with_capacity(envp.len());
    for env in envp {
        let bytes = env.as_ref();
        space.write(cursor, bytes)?;
        space.write(cursor + bytes.len() as u64, &[0])?;
        envp_ptrs.push(cursor);
        cursor += bytes.len() as u64 + 1;
    }
    debug_assert_eq!(cursor, strings_end);

    let mut slot = sp;
    space.write_u64(slot, argv.len() as u64)?;
    slot += 8;
    for pointer in argv_ptrs {
        space.write_u64(slot, pointer)?;
        slot += 8;
    }
    space.write_u64(slot, 0)?;
    slot += 8;
    for pointer in envp_ptrs {
        space.write_u64(slot, pointer)?;
        slot += 8;
    }
    space.write_u64(slot, 0)?;
    slot += 8;
    for (key, value) in auxv {
        space.write_u64(slot, *key)?;
        slot += 8;
        space.write_u64(slot, *value)?;
        slot += 8;
    }
    space.write_u64(slot, AT_NULL)?;
    slot += 8;
    space.write_u64(slot, 0)?;
    slot += 8;
    debug_assert_eq!(slot, strings_start);

    Ok(sp)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_image::{elf_with_interp, tiny_elf};

    fn load_tiny(etype: u16, bias: u64) -> (AddressSpace, LoadedImage) {
        let image = tiny_elf(etype);
        let mut space = AddressSpace::new();
        let loaded = load(&image, &mut space, bias).expect("image loads");
        (space, loaded)
    }

    #[test]
    fn loads_static_exec() {
        let (space, loaded) = load_tiny(ET_EXEC, 0);
        assert_eq!(loaded.entry, 0x0040_0078);
        assert_eq!(loaded.phdr_addr, 0x0040_0040);
        assert_eq!(loaded.load_bias, 0);
        assert_eq!(loaded.phnum, 1);
        assert_eq!(space.read_u32(loaded.entry).unwrap(), 0xD280_0020);
        let perms = space.permissions(loaded.entry).unwrap();
        assert!(perms.execute && perms.read);
        assert!(!perms.write);
    }

    #[test]
    fn loads_et_dyn_with_bias() {
        let (space, loaded) = load_tiny(ET_DYN, 0x0040_0000);
        assert_eq!(loaded.entry, 0x0040_0078);
        assert_eq!(loaded.phdr_addr, 0x0040_0040);
        assert_eq!(loaded.load_bias, 0x0040_0000);
        assert_eq!(space.read_u32(loaded.entry).unwrap(), 0xD280_0020);
    }

    #[test]
    fn rejects_dynamic_executables() {
        let image = elf_with_interp("/lib/ld-musl-aarch64.so.1");
        let mut space = AddressSpace::new();
        let err = load(&image, &mut space, 0).unwrap_err();
        match err {
            LoadError::DynamicExecutable { interpreter } => {
                assert_eq!(interpreter, "/lib/ld-musl-aarch64.so.1");
            }
            other => panic!("unexpected error: {other}"),
        }
    }

    #[test]
    fn rejects_wrong_class_endianness_and_machine() {
        let mut image = tiny_elf(ET_EXEC);
        image[4] = 1; // ELFCLASS32
        assert!(matches!(
            load(&image, &mut AddressSpace::new(), 0),
            Err(LoadError::NotElf64)
        ));

        let mut image = tiny_elf(ET_EXEC);
        image[5] = 2; // ELFDATA2MSB
        assert!(matches!(
            load(&image, &mut AddressSpace::new(), 0),
            Err(LoadError::NotLittleEndian)
        ));

        let mut image = tiny_elf(ET_EXEC);
        image[18..20].copy_from_slice(&62u16.to_le_bytes()); // EM_X86_64
        assert!(matches!(
            load(&image, &mut AddressSpace::new(), 0),
            Err(LoadError::UnsupportedMachine(62))
        ));

        let mut image = tiny_elf(ET_EXEC);
        image[0] = b'X';
        assert!(matches!(
            load(&image, &mut AddressSpace::new(), 0),
            Err(LoadError::BadMagic)
        ));
    }

    #[test]
    fn builds_initial_stack() {
        let image = tiny_elf(ET_EXEC);
        let mut space = AddressSpace::new();
        let loaded = load(&image, &mut space, 0).unwrap();
        let auxv = loaded.auxv();
        let sp = build_initial_stack(
            &mut space,
            DEFAULT_STACK_TOP,
            DEFAULT_STACK_SIZE,
            &["tiny", "arg"],
            &["A=B"],
            &auxv,
        )
        .unwrap();
        assert_eq!(sp % 16, 0);

        assert_eq!(space.read_u64(sp).unwrap(), 2);
        let argv0 = space.read_u64(sp + 8).unwrap();
        let argv1 = space.read_u64(sp + 16).unwrap();
        assert_eq!(space.read_u64(sp + 24).unwrap(), 0);
        let env0 = space.read_u64(sp + 32).unwrap();
        assert_eq!(space.read_u64(sp + 40).unwrap(), 0);
        assert_eq!(space.read_c_string(argv0, 16).unwrap(), b"tiny");
        assert_eq!(space.read_c_string(argv1, 16).unwrap(), b"arg");
        assert_eq!(space.read_c_string(env0, 16).unwrap(), b"A=B");

        let aux_start = sp + 48;
        let mut found_entry = false;
        let mut index = 0;
        loop {
            let key = space.read_u64(aux_start + index * 16).unwrap();
            let value = space.read_u64(aux_start + index * 16 + 8).unwrap();
            if key == AT_NULL {
                break;
            }
            if key == AT_ENTRY {
                assert_eq!(value, loaded.entry);
                found_entry = true;
            }
            if key == AT_PHDR {
                assert_eq!(value, loaded.phdr_addr);
            }
            index += 1;
        }
        assert!(found_entry);
    }

    #[test]
    fn default_stack_covers_deep_stack_use() {
        let image = tiny_elf(ET_EXEC);
        let mut space = AddressSpace::new();
        let loaded = load(&image, &mut space, 0).unwrap();
        let sp = build_initial_stack(
            &mut space,
            DEFAULT_STACK_TOP,
            DEFAULT_STACK_SIZE,
            &["tiny"],
            &[] as &[&str],
            &loaded.auxv(),
        )
        .unwrap();
        assert_eq!(sp % 16, 0);
        assert_eq!(DEFAULT_STACK_SIZE, 8 * 1024 * 1024);
        // Deep startup stack use must stay inside the mapped initial stack.
        space.write_u64(DEFAULT_STACK_TOP - 128 * 1024, 0x1234).unwrap();
        assert_eq!(space.read_u64(DEFAULT_STACK_TOP - 128 * 1024).unwrap(), 0x1234);
        assert!(space.is_mapped(DEFAULT_STACK_TOP - DEFAULT_STACK_SIZE));
    }

    #[test]
    fn stack_must_fit() {
        let mut space = AddressSpace::new();
        let err = build_initial_stack(
            &mut space,
            DEFAULT_STACK_TOP,
            PAGE_SIZE,
            &["a".repeat(8192)],
            &[] as &[String],
            &[],
        )
        .unwrap_err();
        assert!(matches!(err, LoadError::StackTooSmall { .. }));
    }
}
