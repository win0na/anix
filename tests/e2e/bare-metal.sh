#!/usr/bin/env bash
# Focused bare-metal installer checks: retry guards, recovery fail-closed
# behavior, boot-health state transitions, and stage.ps1 journal invariants.
set -euo pipefail

repo_root=$(cd "$(dirname "${BASH_SOURCE[0]}")/../.." && pwd)
tmp=$(mktemp -d "${TMPDIR:-/tmp}/anix-bm-test.XXXXXX")
trap 'rm -rf "$tmp"' EXIT
base_path=$PATH

fail() {
  printf 'FAIL: %s\n' "$*" >&2
  exit 1
}

assert_contains() {
  local file=$1 text=$2 label=$3
  grep -Fq -- "$text" "$file" || fail "$label: missing '$text' in $file"
}

assert_not_contains() {
  local file=$1 text=$2 label=$3
  if grep -Fq -- "$text" "$file"; then
    fail "$label: unexpected '$text' in $file"
  fi
}

make_install_stub() {
  local bin=$1
  mkdir -p "$bin"
  cat > "$bin/_anix_stub" <<'STUB'
#!/usr/bin/env bash
set -u
name=${0##*/}
printf '%s %s\n' "$name" "$*" >> "$CMD_LOG"
case "$name" in
  curl) exit 0 ;;
  nix)
    if [ "${STUB_NIX_RC:-0}" -eq 0 ]; then
      printf '%s\n' "${STUB_NIX_DRV:-/nix/store/anix-target.drv}"
    fi
    exit "${STUB_NIX_RC:-0}"
    ;;
  sleep)
    if [ "${STUB_TOUCH_CONFIRM:-0}" = "1" ] && [ -n "${STUB_CONFIRM:-}" ]; then
      : > "$STUB_CONFIRM"
    fi
    read -r -t "${STUB_SLEEP:-0.01}" _ < /dev/null || true
    ;;
  timeout)
    while [ "$#" -gt 0 ]; do
      case "$1" in
        -k|--kill-after|-s|--signal) shift 2 ;;
        -*) shift ;;
        *) shift; break ;;
      esac
    done
    exec "$@"
    ;;
  readlink)
    case "$*" in
      *esp-uuid*) printf '%s\n' "$STUB_WORK/dev/sda2" ;;
      *win-uuid*) printf '%s\n' "$STUB_WORK/dev/sda1" ;;
      *root*) printf '%s\n' "$STUB_WORK/dev/sda5" ;;
      *) printf '%s\n' "$STUB_WORK/dev/unknown" ;;
    esac
    ;;
  lsblk)
    case "$*" in
      *"PARTN,PARTLABEL"*) printf '%b' "${STUB_PARTLABELS:-}" ;;
      *PKNAME*) echo sda ;;
      *PARTN*)
        case "$*" in
          */sda1*) echo 1 ;;
          */sda5*) echo 5 ;;
          */sda4*) echo 4 ;;
          *) printf '%b' "${STUB_PARTNS:-1\n2\n3\n}" ;;
        esac
        ;;
      *) : ;;
    esac
    ;;
  blkid)
    case "$*" in
      *LABEL*) echo ANIXESP ;;
      *TYPE*) exit 0 ;;
      *PARTUUID*) echo "${STUB_ROOT_PARTUUID:-new-root-partuuid}" ;;
      *) exit 0 ;;
    esac
    ;;
  findmnt)
    case "$*" in
      *"-M $STUB_WORK/mnt"*) printf '%s\n' "$STUB_WORK/dev/mapper/cryptroot[/@]" ;;
      *) exit 1 ;;
    esac
    ;;
  sgdisk) touch "$STUB_WORK/dev/sda4"; exit 0 ;;
  mkfs.vfat) exit "${STUB_MKFS_VFAT_RC:-0}" ;;
  sops)
    case "$*" in
      *--value-stdin*) cat >/dev/null 2>&1 || true ;;
    esac
    exit "${STUB_SOPS_RC:-1}"
    ;;
  ssh-to-age) exit 0 ;;
  nixos-enter) echo 1000 ;;
  sync) exit 0 ;;
  efibootmgr)
    if [ "$#" -eq 0 ]; then
      printf 'Boot0001* Linux Boot Manager\nBoot0002* Windows Boot Manager\nBootOrder: 0002,0001\n'
    fi
    exit 0
    ;;
  nmcli)
    case "$*" in
      *"device status"*) printf '%s\n' "${STUB_WIFI_TYPE-wifi}" ;;
      "connection up anix-installer")
        file="$STUB_WORK/nmcli-up.count"
        count=0
        [ -f "$file" ] && count=$(cat "$file")
        count=$((count + 1))
        printf '%s\n' "$count" > "$file"
        [ "$count" -ge "${STUB_NMCLI_SUCCESS_ON:-1}" ]
        ;;
      *) exit 0 ;;
    esac
    ;;
  tailscale)
    case "$*" in
      "up "*|*" up "*)
        file="$STUB_WORK/tailscale-up.count"
        count=0
        [ -f "$file" ] && count=$(cat "$file")
        count=$((count + 1))
        printf '%s\n' "$count" > "$file"
        [ "$count" -ge "${STUB_TS_SUCCESS_ON:-1}" ]
        ;;
      *) exit 0 ;;
    esac
    ;;
  parted|partprobe|ntfsresize|mkfs.btrfs|cryptsetup|systemd-cryptenroll|mount|umount|btrfs|tar|nixos-install|chown|systemctl) exit 0 ;;
  *) exit 0 ;;
esac
STUB
  chmod +x "$bin/_anix_stub"
  local name
  for name in curl nix sleep timeout readlink lsblk blkid findmnt parted ntfsresize sgdisk \
    partprobe mkfs.vfat mkfs.btrfs cryptsetup systemd-cryptenroll mount umount btrfs \
    tar nixos-install nixos-enter chown sops ssh-to-age efibootmgr systemctl nmcli tailscale sync; do
    ln -s _anix_stub "$bin/$name"
  done
}

make_install_copy() {
  local work=$1
  python3 - "$repo_root/installer/install.sh" "$work/install.sh" "$work" <<'PY'
import sys
src, dst, work = sys.argv[1:4]
text = open(src).read()
for old, new in [
    ("/dev/disk/by-partuuid", work + "/by-partuuid"),
    ("/sys/class/block", work + "/sys"),
    ("/iso/anix", work + "/stage"),
    ("/run/anix-tailscale-key", work + "/run-anix-tailscale-key"),
    ("/run/anix", work + "/run-anix"),
    ("/tmp/luks.key", work + "/luks.key"),
    ("/mnt", work + "/mnt"),
    ('"/dev/', '"' + work + '/dev/'),
    ('[ -b "$root_dev" ]', '[ -e "$root_dev" ]'),
]:
    text = text.replace(old, new)
open(dst, "w").write("#!/usr/bin/env bash\nset -euo pipefail\n" + text)
PY
  chmod +x "$work/install.sh"
}

setup_install_case() {
  local name=$1
  work=$tmp/$name
  rm -rf "$work"
  mkdir -p "$work/bin" "$work/stage" "$work/sys/sda1" "$work/sys/sda2" \
    "$work/dev" "$work/by-partuuid" "$work/mnt" "$work/run-anix"
  touch "$work/dev/sda1" "$work/dev/sda2" "$work/dev/sda4" "$work/dev/sda5"
  printf '1000\n' > "$work/sys/sda1/start"
  printf '10000000\n' > "$work/sys/sda1/size"
  printf '10011000\n' > "$work/sys/sda2/start"
  cat > "$work/stage/install.json" <<'JSON'
{
  "host": "anix",
  "user": "winona",
  "root_size_gb": 1,
  "wifi": {"ssid": "", "psk": ""},
  "tailscale": {"installer_authkey": ""},
  "esp_partition_uuid": "esp-uuid",
  "staging_partition_uuid": "stage-uuid",
  "root_partition_uuid": "",
  "windows_partition_uuid": "win-uuid"
}
JSON
  : > "$work/stage/repo.tar"
  make_install_stub "$work/bin"
  make_install_copy "$work"
  CMD_LOG=$work/cmd.log
  : > "$CMD_LOG"
  unset STUB_PARTLABELS STUB_PARTNS STUB_ROOT_PARTUUID STUB_MKFS_VFAT_RC \
    STUB_SOPS_RC STUB_TOUCH_CONFIRM STUB_SLEEP STUB_NIX_RC STUB_NIX_DRV \
    STUB_WIFI_TYPE STUB_NMCLI_SUCCESS_ON STUB_TS_SUCCESS_ON
  export PATH="$work/bin:$base_path" CMD_LOG STUB_WORK=$work \
    STUB_CONFIRM=$work/run-anix/recovery-saved
}

run_install() {
  local work=$1
  set +e
  PATH="$work/bin:$base_path" "$work/install.sh" >"$work/stdout.log" 2>&1
  rc=$?
  set -e
  return 0
}

test_install_retry_existing_partition() {
  setup_install_case retry-existing
  local work=$work
  export STUB_PARTLABELS='1\n2\n5 anix-luks\n'
  export STUB_ROOT_PARTUUID='existing-root-partuuid'
  export STUB_MKFS_VFAT_RC=1
  printf 'stale\n' > "$work/stage/recovery.txt"
  run_install "$work"
  [ "$rc" -ne 0 ] || fail "existing partition retry should stop at stubbed mkfs.vfat"
  assert_not_contains "$work/cmd.log" "ntfsresize" "retry existing partition"
  assert_not_contains "$work/cmd.log" "parted -s" "retry existing partition"
  assert_not_contains "$work/cmd.log" "sgdisk -n" "retry existing partition"
  assert_contains "$work/stdout.log" "reusing existing anix-luks partition" "retry existing partition"
  assert_contains "$work/stdout.log" "(PARTUUID existing-root-partuuid)" "retry existing partition"
  for file in install.json repo.tar install.log; do
    [ ! -e "$work/stage/$file" ] || fail "staging $file survived failure cleanup"
  done
  [ ! -e "$work/stage/recovery.txt" ] || fail "stale staging recovery file was not removed on failure"
  echo "ok: install retry reuses existing anix-luks partition"
}

test_install_retry_existing_free_space() {
  setup_install_case retry-free-space
  local work=$work
  printf '7777776\n' > "$work/sys/sda1/size"
  export STUB_PARTLABELS='1\n2\n'
  export STUB_PARTNS='1\n2\n3\n'
  export STUB_ROOT_PARTUUID='shrunk-root-partuuid'
  export STUB_MKFS_VFAT_RC=1
  run_install "$work"
  [ "$rc" -ne 0 ] || fail "free-space retry should stop at stubbed mkfs.vfat"
  assert_not_contains "$work/cmd.log" "ntfsresize" "retry existing free space"
  assert_not_contains "$work/cmd.log" "parted -s" "retry existing free space"
  assert_contains "$work/cmd.log" "sgdisk -n 4:" "retry existing free space"
  assert_contains "$work/stdout.log" "using existing free space for root partition" "retry existing free space"
  assert_contains "$work/stdout.log" "(PARTUUID shrunk-root-partuuid)" "retry existing free space"
  for file in install.json repo.tar install.log; do
    [ ! -e "$work/stage/$file" ] || fail "staging $file survived failure cleanup"
  done
  echo "ok: install retry reuses freed space without shrinking C: again"
}

test_install_fresh_shrink() {
  setup_install_case fresh-shrink
  local work=$work
  export STUB_MKFS_VFAT_RC=1
  run_install "$work"
  [ "$rc" -ne 0 ] || fail "fresh shrink should stop at stubbed mkfs.vfat"
  assert_contains "$work/cmd.log" "nix eval" "fresh shrink"
  assert_contains "$work/cmd.log" "ntfsresize -f" "fresh shrink"
  assert_contains "$work/cmd.log" "parted -s" "fresh shrink"
  assert_contains "$work/cmd.log" "sgdisk -n 4:" "fresh shrink"
  nix_line=$(grep -n "nix eval" "$work/cmd.log" | head -n 1 | cut -d: -f1)
  shrink_line=$(grep -n "ntfsresize -f" "$work/cmd.log" | head -n 1 | cut -d: -f1)
  [ "$nix_line" -lt "$shrink_line" ] || fail "target evaluation did not run before NTFS shrink"
  assert_contains "$work/stdout.log" "created root partition" "fresh shrink"
  assert_contains "$work/stdout.log" "(PARTUUID new-root-partuuid)" "fresh shrink"
  for file in install.json repo.tar install.log; do
    [ ! -e "$work/stage/$file" ] || fail "staging $file survived failure cleanup"
  done
  echo "ok: install fresh run shrinks Windows once and records root PARTUUID"
}

test_install_preflight_failure_closed() {
  setup_install_case preflight-fail
  local work=$work
  export STUB_NIX_RC=1
  run_install "$work"
  [ "$rc" -ne 0 ] || fail "preflight failure should stop install"
  assert_contains "$work/cmd.log" "nix eval" "preflight failure"
  assert_contains "$work/stdout.log" "preflighting target anix evaluation before disk changes" "preflight failure"
  assert_contains "$work/stdout.log" "target anix evaluation failed before disk changes" "preflight failure"
  assert_not_contains "$work/cmd.log" "ntfsresize" "preflight failure"
  assert_not_contains "$work/cmd.log" "parted -s" "preflight failure"
  assert_not_contains "$work/cmd.log" "sgdisk" "preflight failure"
  assert_not_contains "$work/cmd.log" "cryptsetup" "preflight failure"
  assert_not_contains "$work/cmd.log" "mkfs.vfat" "preflight failure"
  assert_not_contains "$work/stdout.log" "created root partition" "preflight failure"
  for file in install.json repo.tar install.log; do
    [ ! -e "$work/stage/$file" ] || fail "staging $file survived preflight failure cleanup"
  done
  echo "ok: target evaluation failure fails closed before disk changes"
}

prepare_full_case() {
  local name=$1
  setup_install_case "$name"
  local work=$work
  mkdir -p "$work/run-anix/repo/local/secrets" "$work/mnt/etc/ssh"
  printf 'keys: {}\n' > "$work/run-anix/repo/local/.sops.yaml"
  printf 'luks-recovery-passphrase: old\n' > "$work/run-anix/repo/local/secrets/secrets.yaml"
  printf 'key\n' > "$work/mnt/etc/ssh/ssh_host_ed25519_key"
  printf 'stale\n' > "$work/stage/recovery.txt"
  printf 'host-key-secret\n' > "$work/stage/host_keys.tar"
  printf 'ssh-ed25519 AAAA\n' > "$work/stage/authorized_keys"
}

test_install_full_sops_and_build_dir() {
  prepare_full_case full-sops
  local work=$work
  export STUB_MKFS_VFAT_RC=0 STUB_SOPS_RC=0 STUB_TOUCH_CONFIRM=1
  run_install "$work"
  [ "$rc" -eq 0 ] || fail "full install should succeed (rc=$rc)"
  assert_contains "$work/stdout.log" "LUKS recovery passphrase stored in sops" "full sops"
  assert_contains "$work/stdout.log" "recovery copy confirmed; rebooting into NixOS" "full sops"
  assert_contains "$work/cmd.log" "systemctl reboot" "full sops"
  assert_contains "$work/cmd.log" "nixos-install" "full sops"
  assert_contains "$work/cmd.log" "--option build-dir $work/mnt/var/lib/anix-build" "build-dir"
  [ -d "$work/mnt/var/lib/anix-build" ] || fail "disk-backed build dir was not created"
  for file in install.json repo.tar host_keys.tar authorized_keys install.log recovery.txt; do
    [ ! -e "$work/stage/$file" ] || fail "staging $file survived success exit"
  done
  [ ! -e "$work/run-anix/recovery.txt" ] || fail "/run recovery file survived reboot path"
  echo "ok: install completion stores sops recovery, uses disk build-dir, and wipes staging recovery"
}

test_install_recovery_fail_closed() {
  prepare_full_case full-sops-fail
  local work=$work
  export STUB_MKFS_VFAT_RC=0 STUB_SOPS_RC=1 STUB_TOUCH_CONFIRM=0 STUB_SLEEP=0.01
  run_install "$work"
  [ "$rc" -eq 0 ] || fail "failed sops save should save local copy and reboot after bounded wait (rc=$rc)"
  assert_contains "$work/stdout.log" "saving recovery passphrase to $work/mnt/root/anix-luks-recovery.txt" "recovery local copy"
  assert_contains "$work/stdout.log" "recovery passphrase saved to $work/mnt/root/anix-luks-recovery.txt; rebooting into NixOS" "recovery local copy"
  assert_not_contains "$work/stdout.log" "recovery passphrase is stored in sops" "recovery local copy"
  assert_contains "$work/cmd.log" "systemctl reboot" "recovery local copy"
  local local_recovery="$work/mnt/root/anix-luks-recovery.txt"
  [ -s "$local_recovery" ] || fail "local recovery copy missing or empty"
  python3 - "$local_recovery" <<'PY' || fail "local recovery copy mode is not 600"
import os, sys
sys.exit(0 if (os.stat(sys.argv[1]).st_mode & 0o777) == 0o600 else 1)
PY
  grep -Eq '^[A-Za-z0-9_-]+$' "$local_recovery" || fail "local recovery copy is not a single generated token"
  [ ! -e "$work/run-anix/recovery-hold" ] || fail "recovery hold flag survived successful local copy"
  for file in install.json repo.tar host_keys.tar authorized_keys install.log recovery.txt; do
    [ ! -e "$work/stage/$file" ] || fail "staging $file survived recovery fallback cleanup"
  done
  [ ! -e "$work/run-anix/recovery.txt" ] || fail "/run recovery file survived reboot path"
  echo "ok: failed sops save persists recovery on encrypted root and reboots after bounded wait"
}

test_install_network_retries() {
  setup_install_case network-retries
  local work=$work
  python3 - "$work/stage/install.json" <<'PY'
import json, sys
path = sys.argv[1]
data = json.load(open(path))
data["wifi"] = {"ssid": "TestWifi", "psk": "test-secret"}
data["tailscale"] = {"installer_authkey": "tskey-test"}
json.dump(data, open(path, "w"))
PY
  export STUB_NMCLI_SUCCESS_ON=2 STUB_TS_SUCCESS_ON=2 STUB_MKFS_VFAT_RC=1
  run_install "$work"
  [ "$rc" -ne 0 ] || fail "network retry test should stop at stubbed mkfs.vfat"
  assert_contains "$work/stdout.log" "Wi-Fi join attempt 1/12 failed" "wifi retry"
  assert_contains "$work/cmd.log" "connection up anix-installer" "wifi retry"
  [ "$(cat "$work/nmcli-up.count")" -eq 2 ] || fail "wifi retry did not retry connection up once"
  assert_contains "$work/stdout.log" "Tailscale join attempt 1/12 failed" "tailscale retry"
  [ "$(cat "$work/tailscale-up.count")" -eq 2 ] || fail "tailscale retry did not retry enrollment once"
  assert_contains "$work/cmd.log" "tailscale up --auth-key=file:$work/run-anix-tailscale-key --hostname=anix-installer" "tailscale retry"
  echo "ok: install waits for wifi and retries wifi and Tailscale enrollment"
}

make_fallback_copy() {
  local work=$1
  python3 - "$repo_root/installer/fallback.sh" "$work/fallback.sh" "$work" <<'PY'
import sys
src, dst, work = sys.argv[1:4]
text = open(src).read()
text = text.replace("/iso/anix", work + "/stage")
text = text.replace("/run/anix", work + "/run-anix")
open(dst, "w").write("#!/usr/bin/env bash\nset -euo pipefail\n" + text)
PY
  chmod +x "$work/fallback.sh"
}

test_install_fallback() {
  local work=$tmp/install-fallback
  rm -rf "$work"
  mkdir -p "$work/bin" "$work/stage" "$work/run-anix"
  cat > "$work/bin/_fallback_stub" <<'STUB'
#!/usr/bin/env bash
set -u
name=${0##*/}
printf '%s %s\n' "$name" "$*" >> "$CMD_LOG"
case "$name" in
  timeout)
    while [ "$#" -gt 0 ]; do
      case "$1" in
        -k|--kill-after|-s|--signal) shift 2 ;;
        -*) shift ;;
        *) shift; break ;;
      esac
    done
    exec "$@"
    ;;
  efibootmgr)
    if [ "$#" -eq 0 ]; then
      cat "$EFI_OUT"
    fi
    exit 0
    ;;
  shred)
    file="${@: -1}"
    rm -f "$file"
    exit 0
    ;;
  dd|sync|systemctl) exit 0 ;;
  *) exit 0 ;;
esac
STUB
  chmod +x "$work/bin/_fallback_stub"
  local name
  for name in timeout efibootmgr shred dd sync systemctl; do
    ln -s _fallback_stub "$work/bin/$name"
  done
  make_fallback_copy "$work"
  printf 'secret\n' > "$work/stage/install.json"
  printf 'archive\n' > "$work/stage/repo.tar"
  printf 'recovery\n' > "$work/stage/recovery.txt"

  printf 'Boot0001* Linux Boot Manager\nBoot0002* Windows Boot Manager\nBootOrder: 0002,0001\n' > "$work/efi-windows.txt"
  printf 'Boot0001* Linux Boot Manager\nBootOrder: 0001\n' > "$work/efi-linux.txt"

  CMD_LOG=$work/cmd.log
  : > "$CMD_LOG"
  PATH="$work/bin:$base_path" CMD_LOG="$CMD_LOG" EFI_OUT=$work/efi-windows.txt "$work/fallback.sh" > "$work/out.log" 2>&1 ||
    fail "fallback script failed with Windows entry"
  assert_contains "$CMD_LOG" "efibootmgr -n 0002" "installer fallback windows"
  assert_contains "$CMD_LOG" "systemctl reboot -ff" "installer fallback windows"
  assert_not_contains "$CMD_LOG" "efibootmgr -N" "installer fallback windows"
  for file in install.json repo.tar recovery.txt; do
    [ ! -e "$work/stage/$file" ] || fail "installer fallback left staging secret $file"
  done

  printf 'secret\n' > "$work/stage/install.json"
  : > "$CMD_LOG"
  PATH="$work/bin:$base_path" CMD_LOG="$CMD_LOG" EFI_OUT=$work/efi-linux.txt "$work/fallback.sh" > "$work/out.log" 2>&1 ||
    fail "fallback script failed without Windows entry"
  assert_contains "$CMD_LOG" "efibootmgr -N" "installer fallback no windows"
  assert_contains "$CMD_LOG" "systemctl reboot -ff" "installer fallback no windows"
  [ ! -e "$work/stage/install.json" ] || fail "installer fallback left staging secret without Windows"

  printf 'secret\n' > "$work/stage/install.json"
  : > "$work/run-anix/recovery-hold"
  : > "$CMD_LOG"
  PATH="$work/bin:$base_path" CMD_LOG="$CMD_LOG" EFI_OUT=$work/efi-windows.txt "$work/fallback.sh" > "$work/out.log" 2>&1 ||
    fail "fallback hold script failed"
  assert_not_contains "$CMD_LOG" "systemctl reboot" "installer fallback hold"
  [ -e "$work/stage/install.json" ] || fail "installer fallback hold wiped staging"
  echo "ok: installer fallback arms Windows, clears BootNext, wipes staging, and honors recovery hold"
}

test_initrd_fallback_runtime() {
  local work=$tmp/initrd-fallback
  rm -rf "$work"
  mkdir -p "$work/bin" "$work/mnt"
  python3 - "$repo_root/hosts/anix/initrd-unlock.nix" "$work/fallback.sh" "$work" <<'PY'
import re, sys
src, dst, work = sys.argv[1:4]
text = open(src).read()
marker = 'initrdFallback = pkgs.writeShellScript "anix-initrd-fallback" \'\''
start = text.index(marker) + len(marker)
end = text.index("'';", start)
script = text[start:end]
script = script.replace("''${", "${")
script = re.sub(r"\$\{pkgs\.[^}]+\}/bin/([A-Za-z0-9_-]+)", r"\1", script)
script = script.replace("/dev/disk/by-label/ANIXESP", work + "/esp-dev")
script = script.replace("/run/anix-initrd-esp", work + "/mnt")
open(dst, "w").write("#!/usr/bin/env bash\n" + script)
PY
  chmod +x "$work/fallback.sh"
  cat > "$work/bin/_initrd_stub" <<'STUB'
#!/usr/bin/env bash
set -u
name=${0##*/}
printf '%s %s\n' "$name" "$*" >> "$CMD_LOG"
case "$name" in
  sleep) exit 0 ;;
  timeout)
    while [ "$#" -gt 0 ]; do
      case "$1" in
        -k|--kill-after|-s|--signal) shift 2 ;;
        -*) shift ;;
        *) shift; break ;;
      esac
    done
    exec "$@"
    ;;
  efibootmgr)
    if [ "$#" -eq 0 ]; then
      cat "$EFI_OUT"
    fi
    exit 0
    ;;
  mount) exit "${STUB_MOUNT_RC:-0}" ;;
  umount|sync|systemctl) exit 0 ;;
  *) exit 0 ;;
esac
STUB
  chmod +x "$work/bin/_initrd_stub"
  local name
  for name in sleep timeout efibootmgr mount umount sync systemctl; do
    ln -s _initrd_stub "$work/bin/$name"
  done
  printf 'Boot0001* Linux Boot Manager\nBoot0002* Windows Boot Manager\nBootOrder: 0002,0001\n' > "$work/efi-windows.txt"
  printf 'Boot0001* Linux Boot Manager\nBootOrder: 0001\n' > "$work/efi-linux.txt"
  CMD_LOG=$work/cmd.log
  export CMD_LOG EFI_OUT=$work/efi-windows.txt
  : > "$CMD_LOG"
  PATH="$work/bin:$base_path" "$work/fallback.sh" > "$work/out.log" 2>&1 ||
    fail "initrd fallback failed with Windows entry"
  assert_contains "$CMD_LOG" "efibootmgr -n 0002" "initrd fallback windows"
  assert_contains "$CMD_LOG" "systemctl reboot -ff" "initrd fallback windows"

  rm -f "$work/mnt/anix-initrd-fallback-count"
  EFI_OUT=$work/efi-linux.txt
  : > "$CMD_LOG"
  PATH="$work/bin:$base_path" "$work/fallback.sh" > "$work/out.log" 2>&1 ||
    fail "initrd fallback failed on first no-Windows attempt"
  assert_contains "$CMD_LOG" "systemctl reboot -ff" "initrd fallback retry once"
  [ "$(cat "$work/mnt/anix-initrd-fallback-count" 2>/dev/null)" = "1" ] ||
    fail "initrd fallback did not persist attempt counter"

  : > "$CMD_LOG"
  PATH="$work/bin:$base_path" "$work/fallback.sh" > "$work/out.log" 2>&1 ||
    fail "initrd fallback failed on second no-Windows attempt"
  assert_not_contains "$CMD_LOG" "systemctl reboot" "initrd fallback no loop"
  assert_contains "$work/out.log" "fallback already attempted once" "initrd fallback no loop"

  rm -f "$work/mnt/anix-initrd-fallback-count"
  : > "$CMD_LOG"
  PATH="$work/bin:$base_path" STUB_MOUNT_RC=1 "$work/fallback.sh" > "$work/out.log" 2>&1 ||
    fail "initrd fallback failed when ESP mount fails"
  assert_not_contains "$CMD_LOG" "systemctl reboot" "initrd fallback mount failure"
  assert_contains "$work/out.log" "ANIXESP mount failed" "initrd fallback mount failure"
  echo "ok: initrd fallback reboots once without Windows entry, persists counter, and avoids loops"
}

test_boot_health() {
  local work=$tmp/boot-health
  rm -rf "$work"
  mkdir -p "$work/bin" "$work/state"
  python3 - "$repo_root/hosts/anix/boot-health.nix" "$work/script.sh" "$work/state" <<'PY'
import sys
src, dst, state = sys.argv[1:4]
text = open(src).read()
start = text.index("script = ''") + len("script = ''")
end = text.index("\n    '';", start)
script = text[start:end].replace("state=/var/lib/anix", "state=" + state)
open(dst, "w").write("#!/usr/bin/env bash\n" + script)
PY
  chmod +x "$work/script.sh"
  cat > "$work/bin/_bh_stub" <<'STUB'
#!/usr/bin/env bash
set -u
name=${0##*/}
printf '%s %s\n' "$name" "$*" >> "$CMD_LOG"
case "$name" in
  efibootmgr)
    case "${1:-}" in
      "")
        order=0002,0001
        [ -f "$EFI_STATE/order" ] && order=$(cat "$EFI_STATE/order")
        printf 'Boot0001* Linux Boot Manager\nBoot0002* Windows Boot Manager\nBootOrder: %s\n' "$order"
        ;;
      -o) printf '%s\n' "$2" > "$EFI_STATE/order" ;;
      -n|-N) : ;;
    esac
    ;;
  systemctl)
    case "$*" in
      *is-active*) [ "${HEALTHY:-1}" = "1" ] || exit 1 ;;
      *) : ;;
    esac
    ;;
  tailscale) printf '{"BackendState":"Running","Self":{"Online":true}}\n' ;;
  jq) [ "${HEALTHY:-1}" = "1" ] ;;
  sleep) read -r -t 0.001 _ < /dev/null || true ;;
  *) : ;;
esac
STUB
  chmod +x "$work/bin/_bh_stub"
  local name
  for name in efibootmgr systemctl tailscale jq sleep; do
    ln -s _bh_stub "$work/bin/$name"
  done

  local case_dir
  case_dir=$work/case
  rm -rf "$case_dir" "$work/state"
  mkdir -p "$case_dir" "$work/state"
  printf 'promote\n' > "$work/state/promote"
  : > "$case_dir/cmd.log"
  PATH="$work/bin:$base_path" HEALTHY=1 CMD_LOG="$case_dir/cmd.log" EFI_STATE="$case_dir" "$work/script.sh" > "$case_dir/out.log" 2>&1 ||
    fail "boot-health healthy promote run failed"
  [ -e "$work/state/promoted" ] || fail "healthy promote did not write promoted marker"
  [ ! -e "$work/state/promote" ] || fail "healthy promote did not consume promote marker"
  assert_contains "$case_dir/cmd.log" "efibootmgr -o 0001,0002" "healthy promote"
  assert_contains "$case_dir/cmd.log" "efibootmgr -N" "healthy promote"
  assert_not_contains "$case_dir/cmd.log" "efibootmgr -n 0002" "healthy promote"

  rm -rf "$case_dir" "$work/state"; mkdir -p "$case_dir" "$work/state"
  : > "$case_dir/cmd.log"
  PATH="$work/bin:$base_path" HEALTHY=1 CMD_LOG="$case_dir/cmd.log" EFI_STATE="$case_dir" "$work/script.sh" > "$case_dir/out.log" 2>&1 ||
    fail "boot-health healthy pending run failed"
  assert_contains "$case_dir/cmd.log" "efibootmgr -n 0001" "healthy pending re-arm"

  rm -rf "$case_dir" "$work/state"; mkdir -p "$case_dir" "$work/state"
  printf 'done\n' > "$work/state/promoted"
  : > "$case_dir/cmd.log"
  PATH="$work/bin:$base_path" HEALTHY=1 CMD_LOG="$case_dir/cmd.log" EFI_STATE="$case_dir" "$work/script.sh" > "$case_dir/out.log" 2>&1 ||
    fail "boot-health healthy promoted run failed"
  assert_not_contains "$case_dir/cmd.log" "efibootmgr -n " "healthy promoted"

  rm -rf "$case_dir" "$work/state"; mkdir -p "$case_dir" "$work/state"
  : > "$case_dir/cmd.log"
  PATH="$work/bin:$base_path" HEALTHY=0 CMD_LOG="$case_dir/cmd.log" EFI_STATE="$case_dir" "$work/script.sh" > "$case_dir/out.log" 2>&1 ||
    fail "boot-health unhealthy pending run failed"
  assert_contains "$case_dir/cmd.log" "efibootmgr -n 0002" "unhealthy pending"
  assert_contains "$case_dir/cmd.log" "systemctl reboot -f" "unhealthy pending"

  rm -rf "$case_dir" "$work/state"; mkdir -p "$case_dir" "$work/state"
  printf 'done\n' > "$work/state/promoted"
  : > "$case_dir/cmd.log"
  PATH="$work/bin:$base_path" HEALTHY=0 CMD_LOG="$case_dir/cmd.log" EFI_STATE="$case_dir" "$work/script.sh" > "$case_dir/out.log" 2>&1 ||
    fail "boot-health unhealthy promoted run failed"
  assert_not_contains "$case_dir/cmd.log" "efibootmgr -n " "unhealthy promoted"
  assert_not_contains "$case_dir/cmd.log" "systemctl reboot" "unhealthy promoted"
  assert_contains "$case_dir/out.log" "promotion complete, staying on NixOS" "unhealthy promoted"
  echo "ok: boot-health arms Windows only before promotion and re-arms NixOS while pending"
}

test_static_invariants() {
  python3 - "$repo_root" <<'PY'
import sys
root = sys.argv[1]
def read(path):
    return open(root + "/" + path).read()
def need(cond, msg):
    if not cond:
        raise SystemExit("FAIL: " + msg)

stage = read("installer/windows/stage.ps1")
save = stage[stage.index("function Save-Journal"):stage.index("function Remove-BundlePayload")]
need("if ($DryRun) { return }" in save, "Save-Journal must skip -DryRun")
need("Move-Item" in save, "Save-Journal must write journal atomically")
need("journal already exists" in stage, "stage must refuse any existing journal")
need("$old.status -in @('armed', 'complete')" not in stage, "stage must not overwrite failed journals")
planned = stage.index("$state.plannedPartitions = @(")
planned_save = stage.index("Save-Journal $state", planned)
resize = stage.index("Resize-Partition -DriveLetter C", planned)
create = stage.index("New-Partition -DiskNumber", planned)
need(planned < planned_save < resize < create, "planned partitions must be journaled before resize and create")
restore = stage[stage.index("function Restore-StageState"):stage.index("function Convert-PartitionToEfiDevicePath")]
need("plannedPartitions" in restore and "rollback reconciling planned partition" in restore, "rollback must reconcile planned partitions")
remove = stage[stage.index("function Remove-BundlePayload"):stage.index("function Get-EfiDescription")]
need("'esp'" in remove and "'payload'" in remove, "bundle cleanup must remove esp and payload")
need("icacls.exe" in stage and "S-1-5-18" in stage and "S-1-5-32-544" in stage, "stage must restrict WorkRoot ACLs")
dry = stage.index("$state.status = 'dry-run'")
need("Save-Journal" not in stage[dry:dry + 200], "dry-run must not save journal")

initrd = read("hosts/anix/initrd-unlock.nix")
defs = read("installer/default.nix")
install = read("installer/install.sh")
docs = read("docs/bare-metal.md")
need("--state=mem:" in initrd, "initrd tailscaled must use mem: ephemeral state")
need("--hostname=anix-initrd" in initrd, "initrd hostname must remain anix-initrd")
need("--state=mem:" in defs and "extraDaemonFlags" in defs, "installer tailscaled must use mem: ephemeral state")
need("--hostname=anix-installer" in install, "installer hostname must remain anix-installer")
need("anix.cachix.org" in defs and "anix.cachix.org-1:/Y3ChA8woDKcAZC1vxrkRpje+Vg0vthRNM2f0XugW4k=" in defs, "installer must configure Cachix")
need("mkdir -p /mnt/var/lib/anix-build" in install and "--option build-dir /mnt/var/lib/anix-build" in install, "installer must create and pass disk build-dir")
extract = install.index("tar -xf \"$stage/repo.tar\"")
eval = install.index("nix eval")
need(install.count("tar -xf \"$stage/repo.tar\"") == 1, "repo.tar must be extracted once")
need(extract < eval < install.index("ntfsresize -f"), "target evaluation must precede NTFS shrink")
need(eval < install.index("sgdisk -n") and eval < install.index("cryptsetup luksFormat"), "target evaluation must precede partition and LUKS changes")
need("path:/run/anix/repo#nixosConfigurations.$host.config.system.build.toplevel.drvPath" in install, "preflight must evaluate nixosConfigurations target toplevel")
cleanup_fn = install[install.index("wipe_file()"):install.index("record_root_uuid")]
need("shred" in cleanup_fn and "dd if=/dev/zero" in cleanup_fn, "staging file cleanup must shred or overwrite")
need('wipe_file "$stage/recovery.txt"' in cleanup_fn, "staging recovery cleanup must use wipe_file")
need("cleanup_staging_secrets()" in cleanup_fn, "staging secret cleanup helper must exist")
for secret in ("install.json", "repo.tar", "host_keys.tar", "authorized_keys", "install.log"):
    need(secret in cleanup_fn, "staging secret cleanup must include " + secret)
need(install.count('rm -f "$stage/recovery.txt"') == 0, "staging recovery must not be removed without wiping")
need("trap 'rm -f /tmp/luks.key; cleanup_staging_secrets; cleanup_staging_recovery' EXIT" in install, "exit trap must wipe staging secrets and recovery")
recovery_gen = install.index("recovery=$(head -c 32 /dev/urandom")
need(recovery_gen < install.index("cleanup_staging_recovery", recovery_gen), "stale staging recovery must be wiped before generating new passphrase")
hostcfg = read("hosts/common/anix.nix")
need("extra-substituters = [ \"https://anix.cachix.org\" ]" in hostcfg, "installed host must use anix Cachix substituter")
need("anix.cachix.org-1:/Y3ChA8woDKcAZC1vxrkRpje+Vg0vthRNM2f0XugW4k=" in hostcfg, "installed host must trust anix Cachix public key")
need("save_local_recovery" in install, "install.sh must persist recovery locally when sops fails")
need("findmnt -rn -M /mnt -o SOURCE" in install, "local recovery write must verify mounted LUKS root")
need("/mnt/root/anix-luks-recovery.txt" in install, "local recovery copy path missing")
need("recovery-hold" in install, "failed local recovery write must hold installer")
need("recovery_timeout=${ANIX_RECOVERY_TIMEOUT:-300}" in install, "recovery confirmation wait must be bounded")
need("nmcli -t -f TYPE device status" in install, "installer must wait for a Wi-Fi device")
need("timeout 30 nmcli connection up anix-installer" in install, "installer must retry Wi-Fi association")
need("timeout 30 tailscale up" in install, "installer must retry Tailscale enrollment")
need("onFailure = [ \"anix-install-fallback.service\" ]" in defs, "installer service must trigger fallback on failure")
need("TimeoutStartSec = 14400" in defs and "TimeoutStopSec = 30" in defs and "KillMode = \"control-group\"" in defs, "installer service must have bounded start and kill controls")
need("anix-install-fallback" in defs and "fallbackScript" in defs, "installer fallback unit missing")
need("TimeoutStartSec = 480" in defs, "fallback unit timeout must bound slow staging wipes")
fallback_unit = defs[defs.index("systemd.services.anix-install-fallback"):defs.index("systemd.services.anix-install =")]
need("TimeoutStartSec = 480" in fallback_unit, "fallback unit timeout must cover bounded wipe and reboot steps")
fallback = read("installer/fallback.sh")
need("timeout 10 efibootmgr -n" in fallback, "fallback must bound Windows BootNext arming")
need("efibootmgr -N" in fallback, "fallback must clear BootNext when Windows entry is missing")
need("systemctl reboot -ff" in fallback, "fallback must force reboot")
need("recovery-hold" in fallback, "fallback must honor recovery hold")
need("/run/anix-initrd-esp" in initrd and "anix-initrd-fallback-count" in initrd, "initrd fallback must persist a no-Windows attempt count")
need("\"vfat\"" in initrd and "${pkgs.util-linux}" in initrd, "initrd fallback needs vfat and util-linux for ESP counter")
need('"$attempts" -lt 1' in initrd and "fallback already attempted once" in initrd, "initrd fallback must avoid endless reboot loop")
need("timeout 30 ${pkgs.tailscale}/bin/tailscale" in initrd, "initrd Tailscale attempts must be bounded")
need("function Get-CBitLockerStatus" in stage and "Get-BitLockerVolume -MountPoint 'C:'" in stage, "stage must query BitLocker with Get-BitLockerVolume")
need("-RebootCount 3" in stage and "Resume-CBitLockerProtection" in stage, "stage must suspend and resume BitLocker")
main_start = stage.index("$state.plannedPartitions = @(")
resize_main = stage.index("Resize-Partition -DriveLetter C -Size $newSize", main_start)
intent = stage.index("$state.bitlockerSuspended = $true", main_start)
intent_save = stage.index("Save-Journal $state", intent)
suspend_call = stage.index("Suspend-CBitLockerForResize -Status $bitlockerStatus", main_start)
need(intent < intent_save < suspend_call < resize_main, "BitLocker suspend intent must be journaled before suspension and resize")
need("Suspend-CBitLockerForResize -Status $bitlockerStatus -DryRun" in stage[resize_main:], "dry-run must check BitLocker without mutating")
need("BitLocker" in docs, "docs must cover BitLocker suspension")
need("/root/anix-luks-recovery.txt" in docs, "docs must cover local recovery fallback")
PY
  echo "ok: stage.ps1 journal, cleanup, ACL, preflight, cache, and ephemeral Tailscale invariants"
}

test_stage_journal_invariants() {
  python3 - "$repo_root" <<'PY'
import sys
root = sys.argv[1]
stage = open(root + "/installer/windows/stage.ps1").read()
def need(cond, msg):
    if not cond:
        raise SystemExit("FAIL: " + msg)

owned_decl = stage.index("$journalOwned = $false")
reset = stage.index("if ($Reset) {")
refuse = stage.index("Refusing to run: journal already exists")
owned_true = stage.index("$journalOwned = $true")
catch = stage.index("\ncatch {")
need(owned_decl < reset < refuse < owned_true < catch, "journal ownership must start false and be set only after refusal and initial save")
reset_end = stage.index("  if (-not $DryRun) {\n    New-Item -ItemType Directory -Force -Path $BackupDir", reset)
reset_block = stage[reset:reset_end]
need("journalOwned" not in reset_block, "reset path must not claim journal ownership")
need("Save-Journal" not in reset_block, "reset path must not save a journal")
catch_block = stage[catch:]
guard = "if ($journalOwned -and -not $DryRun) {"
need(guard in catch_block, "catch must gate rollback and journal save on ownership")
pre = catch_block[:catch_block.index(guard)]
need("Restore-StageState" not in pre and "Save-Journal" not in pre, "catch must not touch journal before ownership guard")
late = catch_block[catch_block.index(guard):]
owned_part, unowned_part = late.split("} else {", 1)
need("Restore-StageState -State $state" in owned_part, "owned failure must roll back")
need("Save-Journal $state" in owned_part, "owned failure must save failed journal")
need("Save-Journal" not in unowned_part, "unowned failure must not save journal")
newboot = stage.index("$state.newBootEntry = $newName")
arm_save = stage.index("Save-Journal $state", newboot)
set_new = stage.index("Set-EfiBytes -Name $newName", newboot)
need(newboot < arm_save < set_new, "newBootEntry must be journaled before EFI boot variables are written")
PY
  echo "ok: stage.ps1 refusal/reset paths preserve journals and Boot#### is journaled before arming"
}

test_stage_reset_root_invariants() {
  python3 - "$repo_root" <<'PY'
import sys
root = sys.argv[1]
stage = open(root + "/installer/windows/stage.ps1").read()
docs = open(root + "/docs/bare-metal.md").read()
def need(cond, msg):
    if not cond:
        raise SystemExit("FAIL: " + msg)

need("$LinuxFsTypeGuid = '{0fc63daf-8483-4772-8e79-3d69d8477de4}'" in stage, "stage must define the Linux filesystem GPT type")
write_log = stage[stage.index("function Write-Log"):stage.index("function Save-Journal")]
need("Write-Host" in write_log and "Write-Output" not in write_log, "Write-Log must not pollute function return values")
root_fn = stage[stage.index("function Get-InstallerRootPartitions"):stage.index("function Restore-StageState")]
need("anix-luks" in root_fn, "root partition detection must reference anix-luks")
need("GptType" in root_fn, "root partition detection must match GPT type")
need("IsSystem" in root_fn and "IsBoot" in root_fn and "IsActive" in root_fn, "root partition detection must exclude reserved partitions")
need("$cEnd" in root_fn and "$upperOffset" in root_fn, "root partition detection must bound offset between C: and staged ESP")
restore = stage[stage.index("function Restore-StageState"):stage.index("function Convert-PartitionToEfiDevicePath")]
stage_remove = restore.index("Remove-Partition -DiskNumber $diskNumber -PartitionNumber $number -Confirm:$false -ErrorAction Stop")
root_detect = restore.index("Get-InstallerRootPartitions -State $State")
root_remove = restore.index("rollback removed installer root partition", root_detect)
resize = restore.index("Resize-Partition -DriveLetter C")
need(stage_remove < root_detect < root_remove < resize, "staged partitions and installer anix-luks root must be removed before C: expansion")
need("already absent" in restore, "missing installer root partition must be idempotent success")
need("$rootClear" in restore and "skipping C: expansion" in restore, "failed root removal must not expand C:")
reset = stage.index("if ($Reset) {")
reset_end = stage.index("  if (-not $DryRun) {\n    New-Item -ItemType Directory -Force -Path $BackupDir", reset)
reset_block = stage[reset:reset_end]
failed = reset_block.index("if (-not (Restore-StageState -State $resetState))")
removed = reset_block.index("Remove-Item -LiteralPath $JournalPath -Force")
need(failed < removed and "exit 1" in reset_block[failed:removed], "failed reset must keep journal and exit nonzero")
need("-Reset -ForceRollback" in docs, "docs must document -Reset -ForceRollback for NixOS boot entries")
need("anix-luks" in docs, "docs must document installer anix-luks root rollback")
need("staging secrets" in docs and "failure" in docs, "docs must state staging secrets are wiped on failure")
PY
  echo "ok: stage.ps1 reset removes installer anix-luks root before C: expansion and docs cover -ForceRollback"
}

test_stage_bitlocker_runtime() {
  local work=$tmp/stage-bitlocker-runtime
  rm -rf "$work"
  mkdir -p "$work"
  python3 - "$repo_root/installer/windows/stage.ps1" "$work/runtime.ps1" <<'PY'
import sys
src, dst = sys.argv[1:3]
text = open(src).read()
start = text.index("function Get-CBitLockerStatus")
end = text.index("function Restore-StageState", start)
functions = text[start:end]
harness = r'''$ErrorActionPreference = 'Stop'
$DryRun = $false
$script:Logs = New-Object System.Collections.ArrayList
$script:Calls = New-Object System.Collections.ArrayList
$script:VolumeStatus = 'FullyEncrypted'
$script:ProtectionStatus = 'On'
$script:LockStatus = 'Unlocked'
$script:KeepProtectionOn = $false
$script:ResumeFails = $false
function Write-Log {
  param([string]$Message)
  [void]$script:Logs.Add($Message)
  Write-Host $Message
}
function Get-BitLockerVolume {
  [CmdletBinding()]
  param([string]$MountPoint)
  [void]$script:Calls.Add(('query:{0}' -f $MountPoint))
  return [pscustomobject]@{
    MountPoint = $MountPoint
    VolumeStatus = $script:VolumeStatus
    ProtectionStatus = $script:ProtectionStatus
    LockStatus = $script:LockStatus
  }
}
function Suspend-BitLocker {
  [CmdletBinding()]
  param([string]$MountPoint, [int]$RebootCount)
  [void]$script:Calls.Add(('suspend:{0}:{1}' -f $MountPoint, $RebootCount))
  if (-not $script:KeepProtectionOn) { $script:ProtectionStatus = 'Off' }
}
function Resume-BitLocker {
  [CmdletBinding()]
  param([string]$MountPoint)
  [void]$script:Calls.Add(('resume:{0}' -f $MountPoint))
  if ($script:ResumeFails) { throw 'mock resume failure' }
  $script:ProtectionStatus = 'On'
}
function Reset-Mocks {
  $script:Logs.Clear()
  $script:Calls.Clear()
  $script:VolumeStatus = 'FullyEncrypted'
  $script:ProtectionStatus = 'On'
  $script:LockStatus = 'Unlocked'
  $script:KeepProtectionOn = $false
  $script:ResumeFails = $false
}
function Test-HasCall {
  param([string]$Prefix)
  return [bool](@($script:Calls | Where-Object { $_ -like ($Prefix + '*') }))
}
'''
test = r'''
Reset-Mocks
$script:VolumeStatus = 'FullyDecrypted'
$script:ProtectionStatus = 'Off'
if (Suspend-CBitLockerForResize -Status (Get-CBitLockerStatus)) { throw 'decrypted should not suspend' }
if (Test-HasCall 'suspend') { throw 'decrypted called suspend' }

Reset-Mocks
if (Suspend-CBitLockerForResize -Status (Get-CBitLockerStatus) -DryRun) { throw 'dry-run should not suspend' }
if ($script:ProtectionStatus -ne 'On') { throw 'dry-run changed protection state' }
if (Test-HasCall 'suspend') { throw 'dry-run called suspend' }

Reset-Mocks
$status = Get-CBitLockerStatus
if (-not (Suspend-CBitLockerForResize -Status $status)) { throw 'encrypted volume did not suspend' }
if ($script:ProtectionStatus -ne 'Off') { throw 'suspend did not turn protection off' }
if (-not (Test-HasCall 'suspend:C::3')) { throw ('missing suspend call: ' + ($script:Calls -join ',')) }

Reset-Mocks
$script:ProtectionStatus = 'Off'
if (Suspend-CBitLockerForResize -Status (Get-CBitLockerStatus)) { throw 'already-off volume suspended again' }
if (Test-HasCall 'suspend') { throw 'already-off called suspend' }

Reset-Mocks
$script:VolumeStatus = 'EncryptionInProgress'
$threw = $false
try { Get-CBitLockerStatus | Out-Null } catch { $threw = $true }
if (-not $threw) { throw 'in-progress conversion should throw' }

Reset-Mocks
$script:LockStatus = 'Locked'
$threw = $false
try { Get-CBitLockerStatus | Out-Null } catch { $threw = $true }
if (-not $threw) { throw 'locked volume should throw' }

Reset-Mocks
$script:ProtectionStatus = 'Unknown'
$threw = $false
try { Get-CBitLockerStatus | Out-Null } catch { $threw = $true }
if (-not $threw) { throw 'unknown protection status should throw' }

Reset-Mocks
$script:LockStatus = 'Unknown'
$threw = $false
try { Get-CBitLockerStatus | Out-Null } catch { $threw = $true }
if (-not $threw) { throw 'unknown lock status should throw' }

Reset-Mocks
$script:KeepProtectionOn = $true
$threw = $false
try { Suspend-CBitLockerForResize -Status (Get-CBitLockerStatus) | Out-Null } catch { $threw = $true }
if (-not $threw) { throw 'failed suspension should throw' }

Reset-Mocks
$script:ProtectionStatus = 'Off'
$state = @{ bitlockerSuspended = $true }
Resume-CBitLockerProtection -State $state
if ($script:ProtectionStatus -ne 'On') { throw 'resume did not turn protection on' }
if ($state.bitlockerSuspended) { throw 'resume did not clear journal flag' }
if (-not (Test-HasCall 'resume:C:')) { throw 'resume did not call Resume-BitLocker' }

Reset-Mocks
$state = @{ bitlockerSuspended = $true }
Resume-CBitLockerProtection -State $state
if (Test-HasCall 'resume') { throw 'already-on resume called Resume-BitLocker' }
if ($state.bitlockerSuspended) { throw 'already-on resume kept journal flag' }

Reset-Mocks
$script:ProtectionStatus = 'Off'
$script:ResumeFails = $true
$state = @{ bitlockerSuspended = $true }
try { Resume-CBitLockerProtection -State $state } catch { throw 'resume must not throw on failure' }
if ($script:ProtectionStatus -ne 'Off') { throw 'failed resume changed state' }
if (-not $state.bitlockerSuspended) { throw 'failed resume cleared journal flag' }
if (-not (($script:Logs -join "`n") -match 'WARNING: could not resume')) { throw 'failed resume did not log warning' }
Write-Output 'runtime BitLocker simulation passed'
'''
open(dst, "w").write(harness + functions + "\n" + test)
PY
  pwsh -NoProfile -File "$work/runtime.ps1" > "$work/out.log" 2>&1 ||
    { cat "$work/out.log" >&2; fail "stage.ps1 BitLocker runtime simulation failed"; }
  echo "ok: stage.ps1 BitLocker checks, suspension, verification, and rollback resume (runtime simulation)"
}
test_stage_reset_runtime() {
  local work=$tmp/stage-reset-runtime
  rm -rf "$work"
  mkdir -p "$work"
  python3 - "$repo_root/installer/windows/stage.ps1" "$work/runtime.ps1" <<'PY'
import sys
src, dst = sys.argv[1:3]
text = open(src).read()
start = text.index("function Get-InstallerRootPartitions")
end = text.index("function Convert-PartitionToEfiDevicePath", start)
functions = text[start:end]
harness = r'''$ErrorActionPreference = 'Stop'
class EfiNative { static [void] EnablePrivilege([string]$name) {} }
$DryRun = $false
$LinuxFsTypeGuid = '{0fc63daf-8483-4772-8e79-3d69d8477de4}'
$script:Logs = New-Object System.Collections.ArrayList
$script:Calls = New-Object System.Collections.ArrayList
$script:Partitions = New-Object System.Collections.ArrayList
$script:FailRemove = -1
function Write-Log {
  param([string]$Message)
  [void]$script:Logs.Add($Message)
  Write-Host $Message
}
function Get-Partition {
  [CmdletBinding()]
  param([int]$DiskNumber, [int]$PartitionNumber, [char]$DriveLetter)
  if ($PSBoundParameters.ContainsKey('DriveLetter')) {
    $match = $script:Partitions | Where-Object { $_.DriveLetter -eq [string]$DriveLetter } | Select-Object -First 1
    if ($null -eq $match) { throw "partition not found: $DriveLetter" }
    return $match
  }
  $out = @()
  foreach ($p in $script:Partitions) {
    if ($PSBoundParameters.ContainsKey('DiskNumber') -and [int]$p.DiskNumber -ne $DiskNumber) { continue }
    if ($PSBoundParameters.ContainsKey('PartitionNumber') -and [int]$p.PartitionNumber -ne $PartitionNumber) { continue }
    $out += $p
  }
  return $out
}
function Remove-Partition {
  [CmdletBinding()]
  param([int]$DiskNumber, [int]$PartitionNumber, [switch]$Confirm)
  [void]$script:Calls.Add("remove:$PartitionNumber")
  if ($PartitionNumber -eq $script:FailRemove) { throw "mock removal failure" }
  for ($i = $script:Partitions.Count - 1; $i -ge 0; $i--) {
    if ([int]$script:Partitions[$i].PartitionNumber -eq $PartitionNumber) { $script:Partitions.RemoveAt($i) }
  }
}
function Remove-PartitionAccessPath {
  [CmdletBinding()]
  param([int]$DiskNumber, [int]$PartitionNumber, [string]$AccessPath)
}
function Resize-Partition {
  [CmdletBinding()]
  param([char]$DriveLetter, [uint64]$Size)
  [void]$script:Calls.Add(('resize:{0}:{1}' -f $DriveLetter, $Size))
  $match = $script:Partitions | Where-Object { $_.DriveLetter -eq [string]$DriveLetter } | Select-Object -First 1
  if ($null -eq $match) { throw "partition not found: $DriveLetter" }
  $match.Size = $Size
}
function Get-Volume { [CmdletBinding()] param([Parameter(ValueFromPipeline)]$InputObject) process { } }
function Dismount-Volume { [CmdletBinding()] param([Parameter(ValueFromPipeline)]$InputObject) process { } }
'''
test = r'''
function New-Part {
  param([int]$Number, [string]$Drive, [uint64]$Offset, [uint64]$Size, [string]$GptType, [bool]$System = $false, [bool]$Boot = $false, [bool]$Active = $false)
  [pscustomobject]@{
    DiskNumber = 0
    PartitionNumber = $Number
    DriveLetter = if ($Drive) { [char]$Drive } else { $null }
    Offset = $Offset
    Size = $Size
    GptType = $GptType
    IsSystem = $System
    IsBoot = $Boot
    IsActive = $Active
  }
}
function Reset-Mocks {
  $script:Logs.Clear()
  $script:Calls.Clear()
  $script:Partitions.Clear()
  $script:FailRemove = -1
}
function New-State {
  @{
    diskNumber = 0
    originalCSize = [uint64]9000000
    createdPartitions = @(4)
    plannedPartitions = @(
      @{ role = 'esp'; offset = [uint64]6000000; size = [uint64]1000000 },
      @{ role = 'stage'; offset = [uint64]7000000; size = [uint64]4000000 }
    )
    espPartition = 4
    stagePartition = 6
  }
}
$basic = '{ebd0a0a2-b9e5-4433-87c0-68b6b72699c7}'
$esp = '{c12a7328-f81f-11d2-ba4b-00a0c93ec93b}'
$linux = '{0fc63daf-8483-4772-8e79-3d69d8477de4}'

Reset-Mocks
[void]$script:Partitions.Add((New-Part 3 'C' 0 1000000 $basic $false $true $false))
[void]$script:Partitions.Add((New-Part 4 '' 5000000 1000000 $esp))
[void]$script:Partitions.Add((New-Part 7 '' 1000000 5000000 $linux))
if (-not (Restore-StageState -State (New-State))) { throw "root-present restore returned false" }
if (($script:Calls -join ',') -ne 'remove:4,remove:7,resize:C:9000000') { throw "root-present order: $($script:Calls -join ',')" }

Reset-Mocks
[void]$script:Partitions.Add((New-Part 3 'C' 0 1000000 $basic $false $true $false))
if (-not (Restore-StageState -State (New-State))) { throw "absent-root restore returned false" }
if (($script:Calls -join ',') -ne 'resize:C:9000000') { throw "absent-root calls: $($script:Calls -join ',')" }
if (-not ($script:Logs -match 'already absent')) { throw "absent root did not report idempotent success" }

Reset-Mocks
[void]$script:Partitions.Add((New-Part 3 'C' 0 1000000 $basic $false $true $false))
[void]$script:Partitions.Add((New-Part 7 '' 1000000 5000000 $linux))
$script:FailRemove = 7
if (Restore-StageState -State (New-State)) { throw "failed root removal returned true" }
if (($script:Calls -join ',') -ne 'remove:7') { throw "failed root removal still touched C:: $($script:Calls -join ',')" }
if (-not ($script:Logs -match 'skipping C: expansion')) { throw "failed root removal did not log skipped C: expansion" }

Reset-Mocks
[void]$script:Partitions.Add((New-Part 3 'C' 0 1000000 $basic $false $true $false))
[void]$script:Partitions.Add((New-Part 8 '' 7000000 1000000 $linux))
[void]$script:Partitions.Add((New-Part 9 '' 2000000 1000000 $basic))
[void]$script:Partitions.Add((New-Part 10 'D' 3000000 1000000 $linux))
if (-not (Restore-StageState -State (New-State))) { throw "unrelated-partition restore returned false" }
if (($script:Calls -join ',') -ne 'resize:C:9000000') { throw "unrelated partition removed or order wrong: $($script:Calls -join ',')" }
if ($script:Partitions.Count -ne 4) { throw "unrelated partition count changed: $($script:Partitions.Count)" }
Write-Output 'runtime reset simulation passed'
'''
open(dst, "w").write(harness + functions + "\n" + test)
PY
  pwsh -NoProfile -File "$work/runtime.ps1" > "$work/out.log" 2>&1 ||
    { cat "$work/out.log" >&2; fail "stage.ps1 reset runtime simulation failed"; }
  echo "ok: stage.ps1 reset removes anix-luks root before C: expansion (runtime simulation)"
}

echo "==> bare-metal synthetic tests"
test_install_retry_existing_partition
test_install_retry_existing_free_space
test_install_fresh_shrink
test_install_preflight_failure_closed
test_install_full_sops_and_build_dir
test_install_recovery_fail_closed
test_install_network_retries
test_install_fallback
test_initrd_fallback_runtime
test_boot_health
test_static_invariants
test_stage_journal_invariants
test_stage_reset_root_invariants
if command -v pwsh >/dev/null 2>&1; then
  test_stage_bitlocker_runtime
  test_stage_reset_runtime
else
  echo "skip: pwsh not in PATH; stage.ps1 BitLocker and reset runtime simulations not run"
fi
echo "bare-metal synthetic tests passed"
