#if DEBUG
import Foundation

/// Hand-assembled aarch64 ELF images for runtime handle tests.
///
/// Mirrors the images in `crates/anix-ios/src/test_image.rs`: raw instruction
/// words, a single `PT_LOAD` segment, and no external toolchain or fixtures.
enum RuntimeTestELF {
    private static let base: UInt64 = 0x0040_0000
    private static let codeOffset = 0x78

    /// `write(1, "ok\n", 3); exit(3);`
    static func writeExit() -> Data {
        build(
            code: [
                0xD280_0020, // movz x0, #1      ; fd = stdout
                0x1000_00E1, // adr  x1, msg     ; buffer
                0xD280_0062, // movz x2, #3      ; count
                0xD280_0808, // movz x8, #64     ; __NR_write
                0xD400_0001, // svc  #0
                0xD280_0060, // movz x0, #3      ; exit status
                0xD280_0BA8, // movz x8, #93     ; __NR_exit
                0xD400_0001, // svc  #0
            ],
            data: Array("ok\n".utf8)
        )
    }

    /// An image whose only instruction branches to itself.
    static func loopForever() -> Data {
        build(code: [0x1400_0000], data: []) // b #0
    }

    /// `openat(0, "/dev/anix-audio", O_WRONLY); write(fd, pcm, 8);
    /// exit(0);` with two stereo S16LE frames `[0, 16384, -16384, -32768]`.
    static func audioWrite() -> Data {
        var data = Array("/dev/anix-audio\0".utf8)
        for sample in [Int16(0), 16_384, -16_384, -32_768] {
            let bits = UInt16(bitPattern: sample)
            data.append(UInt8(truncatingIfNeeded: bits))
            data.append(UInt8(truncatingIfNeeded: bits >> 8))
        }
        return build(
            code: [
                0xD280_0000, // movz x0, #0        ; dirfd ignored for absolute path
                0x1000_0161, // adr  x1, path      ; device path
                0xD280_0022, // movz x2, #1        ; O_WRONLY
                0xD280_0708, // movz x8, #56       ; __NR_openat
                0xD400_0001, // svc  #0
                0x1000_0161, // adr  x1, pcm       ; samples after the path
                0xD280_0102, // movz x2, #8        ; 8 bytes = 2 stereo S16LE frames
                0xD280_0808, // movz x8, #64       ; __NR_write
                0xD400_0001, // svc  #0
                0xD280_0000, // movz x0, #0        ; exit status
                0xD280_0BA8, // movz x8, #93       ; __NR_exit
                0xD400_0001, // svc  #0
            ],
            data: data
        )
    }

    /// Creates the executable's parent directories and writes the ELF image.
    static func install(
        root: URL,
        elfName: String = "bin/anix",
        image: Data
    ) throws {
        let destination = root.appendingPathComponent(elfName, isDirectory: false)
        try FileManager.default.createDirectory(
            at: destination.deletingLastPathComponent(),
            withIntermediateDirectories: true,
            attributes: nil
        )
        try image.write(to: destination, options: .atomic)
        try FileManager.default.setAttributes(
            [.posixPermissions: 0o755],
            ofItemAtPath: destination.path
        )
    }

    private static func build(code: [UInt32], data: [UInt8]) -> Data {
        var segment: [UInt8] = []
        segment.reserveCapacity(code.count * 4 + data.count)
        for word in code {
            segment.append(UInt8(truncatingIfNeeded: word))
            segment.append(UInt8(truncatingIfNeeded: word >> 8))
            segment.append(UInt8(truncatingIfNeeded: word >> 16))
            segment.append(UInt8(truncatingIfNeeded: word >> 24))
        }
        segment.append(contentsOf: data)

        let fileSize = codeOffset + segment.count
        var image = [UInt8](repeating: 0, count: fileSize)

        image.replaceSubrange(0..<4, with: [0x7F, 0x45, 0x4C, 0x46]) // \x7fELF
        image[4] = 2 // ELFCLASS64
        image[5] = 1 // ELFDATA2LSB
        image[6] = 1 // EV_CURRENT
        putU16(&image, at: 16, 2) // ET_EXEC
        putU16(&image, at: 18, 183) // EM_AARCH64
        putU32(&image, at: 20, 1) // EV_CURRENT
        putU64(&image, at: 24, base + UInt64(codeOffset)) // e_entry
        putU64(&image, at: 32, 64) // e_phoff
        putU16(&image, at: 52, 64) // e_ehsize
        putU16(&image, at: 54, 56) // e_phentsize
        putU16(&image, at: 56, 1) // e_phnum

        let programHeader = 64
        putU32(&image, at: programHeader, 1) // PT_LOAD
        putU32(&image, at: programHeader + 4, 5) // PF_R | PF_X
        putU64(&image, at: programHeader + 8, 0) // p_offset
        putU64(&image, at: programHeader + 16, base) // p_vaddr
        putU64(&image, at: programHeader + 24, base) // p_paddr
        putU64(&image, at: programHeader + 32, UInt64(fileSize)) // p_filesz
        putU64(&image, at: programHeader + 40, UInt64(fileSize)) // p_memsz
        putU64(&image, at: programHeader + 48, 0x1000) // p_align

        image.replaceSubrange(codeOffset..<fileSize, with: segment)
        return Data(image)
    }

    private static func putBytes(_ image: inout [UInt8], at offset: Int, _ bytes: [UInt8]) {
        image.replaceSubrange(offset..<(offset + bytes.count), with: bytes)
    }

    private static func putU16(_ image: inout [UInt8], at offset: Int, _ value: UInt16) {
        putBytes(&image, at: offset, [
            UInt8(truncatingIfNeeded: value),
            UInt8(truncatingIfNeeded: value >> 8),
        ])
    }

    private static func putU32(_ image: inout [UInt8], at offset: Int, _ value: UInt32) {
        putBytes(&image, at: offset, [
            UInt8(truncatingIfNeeded: value),
            UInt8(truncatingIfNeeded: value >> 8),
            UInt8(truncatingIfNeeded: value >> 16),
            UInt8(truncatingIfNeeded: value >> 24),
        ])
    }

    private static func putU64(_ image: inout [UInt8], at offset: Int, _ value: UInt64) {
        putBytes(&image, at: offset, [
            UInt8(truncatingIfNeeded: value),
            UInt8(truncatingIfNeeded: value >> 8),
            UInt8(truncatingIfNeeded: value >> 16),
            UInt8(truncatingIfNeeded: value >> 24),
            UInt8(truncatingIfNeeded: value >> 32),
            UInt8(truncatingIfNeeded: value >> 40),
            UInt8(truncatingIfNeeded: value >> 48),
            UInt8(truncatingIfNeeded: value >> 56),
        ])
    }
}
#endif
