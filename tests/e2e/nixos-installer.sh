#!/usr/bin/env bash
# Boot the NixOS installer live image in QEMU and check that it reaches the
# bare-metal installer service with the staging payload mounted.
set -euo pipefail

repo_root=$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)
"$repo_root/tests/e2e/bare-metal.sh"
workdir=$(mktemp -d "${TMPDIR:-/tmp}/anix-nixos-e2e.XXXXXX")
trap 'rm -rf "$workdir"' EXIT

cd "$repo_root"
staging=$(nix build --no-link --print-out-paths ".#packages.x86_64-linux.anix-installer")
entry="$staging/loader/entries/anix-installer.conf"
for file in "$staging/EFI/anix/vmlinuz" "$staging/EFI/anix/initrd" \
  "$staging/anix/nix-store.squashfs" "$entry"; do
  [ -f "$file" ] || { echo "missing installer staging file: $file" >&2; exit 1; }
done

options=$(awk '/^options / { sub(/^options /, ""); print }' "$entry")
[ -n "$options" ] || { echo "installer loader entry has no options line" >&2; exit 1; }
cmdline="$options console=ttyS0"

disk="$workdir/stage.img"
truncate -s 3G "$disk"
mkfs.vfat -F 32 -n ANIXSTAGE "$disk" >/dev/null
export MTOOLS_SKIP_CHECK=1
mmd -i "$disk" ::/anix
mcopy -i "$disk" "$staging/anix/nix-store.squashfs" ::/anix/nix-store.squashfs

log="$workdir/serial.log"
timeout_s=${ANIX_E2E_QEMU_TIMEOUT:-300}
accel=("-accel" "tcg,thread=multi")
if [ -r /dev/kvm ] && [ -w /dev/kvm ]; then
  accel=(-enable-kvm -cpu host)
fi

set +e
timeout -k 5s "$timeout_s" qemu-system-x86_64 -m 2048 -smp 2 "${accel[@]}" \
  -kernel "$staging/EFI/anix/vmlinuz" \
  -initrd "$staging/EFI/anix/initrd" \
  -append "$cmdline" \
  -drive "file=$disk,if=ide,format=raw" \
  -nic none -display none -monitor none -serial stdio -no-reboot \
  >"$log" 2>&1
rc=$?
set -e
if [ "$rc" -ne 0 ] && [ "$rc" -ne 124 ]; then
  tail -120 "$log" || true
  echo "qemu exited with status $rc" >&2
  exit 1
fi

if ! grep -q 'anix-install: no /iso/anix/install.json; starting interactive mode' "$log"; then
  tail -200 "$log" || true
  echo "installer live service did not start; serial log above" >&2
  exit 1
fi

echo "NixOS installer live boot e2e passed"
