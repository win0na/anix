#!/usr/bin/env bash
# Check that the committed anix-ios C header matches the Rust exports.
#
# The Rust crate is the source of truth and the header is what Swift and the
# Xcode target see. This runs without a Swift toolchain: it extracts the
# exported symbol names and the ABI version from crates/anix-ios/src and
# compares them with apps/ios/Sources/AnixCore/Generated/anix_ios.h.
set -euo pipefail

script_dir="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
repo_root="$(cd "$script_dir/.." && pwd)"
cd "$repo_root"

crate_dir=crates/anix-ios
header=apps/ios/Sources/AnixCore/Generated/anix_ios.h

fail() {
  echo "check-ffi: $*" >&2
  exit 1
}

[[ -d $crate_dir/src ]] || fail "$crate_dir/src is missing"
[[ -f $header ]] || fail "$header is missing"

# Every export is `extern "C" fn NAME`, optionally with `unsafe` before it.
rust_symbols=$(
  grep -rhoE 'extern "C" fn [A-Za-z_][A-Za-z0-9_]*' "$crate_dir/src" |
    sed -E 's/^extern "C" fn //' | sort -u
) || true
[[ -n $rust_symbols ]] || fail "could not extract any exported symbols from $crate_dir/src"

# Declarations start in column 0 as `RETURN TYPE name(`; comments and enum
# values do not match.
header_symbols=$(
  sed -nE 's/^[A-Za-z_][A-Za-z0-9_ ]*\**(anix_[a-z0-9_]+)\(.*/\1/p' "$header" |
    sort -u
)
[[ -n $header_symbols ]] || fail "could not extract any declarations from $header"

rust_abi=$(
  sed -nE 's/^pub const ABI_VERSION: u32 = ([0-9]+);$/\1/p' "$crate_dir/src/abi.rs"
)
[[ -n $rust_abi ]] || fail "could not read ABI_VERSION from $crate_dir/src/abi.rs"
header_abi=$(
  sed -nE 's/^#define ANIX_IOS_ABI_VERSION ([0-9]+)$/\1/p' "$header"
)
[[ -n $header_abi ]] || fail "could not read ANIX_IOS_ABI_VERSION from $header"
[[ $rust_abi == "$header_abi" ]] ||
  fail "ABI version mismatch: $crate_dir/src/abi.rs has $rust_abi, $header has $header_abi"

missing=$(comm -23 <(printf '%s\n' "$rust_symbols") <(printf '%s\n' "$header_symbols"))
extra=$(comm -13 <(printf '%s\n' "$rust_symbols") <(printf '%s\n' "$header_symbols"))

status=0
if [[ -n $missing ]]; then
  echo "check-ffi: exported in Rust but missing from $header:" >&2
  while IFS= read -r symbol; do
    echo "  - $symbol" >&2
  done <<<"$missing"
  status=1
fi
if [[ -n $extra ]]; then
  echo "check-ffi: declared in $header but not exported by $crate_dir/src:" >&2
  while IFS= read -r symbol; do
    echo "  + $symbol" >&2
  done <<<"$extra"
  status=1
fi
(( status == 0 )) || exit 1

echo "check-ffi: ok (ABI $rust_abi, $(wc -l <<<"$rust_symbols") symbols)"
