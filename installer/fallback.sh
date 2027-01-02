# shellcheck shell=bash
# Legacy staging path for old payloads; live installer state is under /run/anix.
stage=/iso/anix

log() {
  printf 'anix-install-fallback: %s\n' "$*"
}

wipe_file() {
  local file=$1
  [ -f "$file" ] || return 0
  timeout 30 shred -u -n 1 "$file" >/dev/null 2>&1 || {
    local size
    size=$(wc -c < "$file" 2>/dev/null || echo 0)
    [ "$size" -gt 0 ] || size=1
    timeout 10 dd if=/dev/zero of="$file" bs=1 count="$size" conv=notrunc status=none >/dev/null 2>&1 || true
    rm -f "$file" || true
  }
  return 0
}

if [ -e /run/anix/recovery-hold ]; then
  log "recovery hold present; refusing to wipe staging or reboot automatically"
  exit 0
fi

windows_id=$(
  {
    timeout 10 efibootmgr 2>/dev/null || true
  } | awk '/^Boot[0-9A-Fa-f][0-9A-Fa-f][0-9A-Fa-f][0-9A-Fa-f]\*? / {
    id=substr($1,5,4)
    line=$0
    sub(/^Boot[0-9A-Fa-f][0-9A-Fa-f][0-9A-Fa-f][0-9A-Fa-f]\*? /, "", line)
    if (line ~ /Windows Boot Manager/) { print id; exit }
  }'
) || true
case "$windows_id" in
  [0-9A-Fa-f][0-9A-Fa-f][0-9A-Fa-f][0-9A-Fa-f]) ;;
  *) windows_id="" ;;
esac

if [ -n "$windows_id" ]; then
  log "arming Windows Boot Manager Boot$windows_id for next boot"
  if ! timeout 10 efibootmgr -n "$windows_id" >/dev/null 2>&1; then
    log "WARN: could not arm BootNext for Windows Boot Manager Boot$windows_id"
  fi
else
  log "WARN: Windows Boot Manager entry not found; clearing BootNext"
  timeout 10 efibootmgr -N >/dev/null 2>&1 || true
fi

log "wiping installer staging secrets and recovery files"
for file in install.json repo.tar host_keys.tar authorized_keys install.log recovery.txt; do
  wipe_file "$stage/$file"
done
for file in authorized_keys tailscale-auth-key tailscale-hostname install.json install.log recovery.txt; do
  wipe_file "/run/anix/$file"
done
wipe_file /root/.ssh/authorized_keys
timeout 10 sync || true
log "rebooting"
timeout 30 systemctl reboot -ff || log "ERROR: systemctl reboot failed"
