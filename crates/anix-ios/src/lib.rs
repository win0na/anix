//! iOS FFI and Swift bindings.

/// Returns the ABI version of the anix iOS core.
///
/// This placeholder export keeps the static library real until the
/// UniFFI-generated interface replaces it.
#[no_mangle]
pub extern "C" fn anix_ios_abi_version() -> u32 {
    1
}

#[cfg(test)]
mod tests {
    use super::anix_ios_abi_version;

    #[test]
    fn abi_version_is_positive() {
        assert!(anix_ios_abi_version() > 0);
    }
}
