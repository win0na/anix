# shellcheck shell=bash
stage=/iso/anix
conf="$stage/install.json"
logfile="$stage/install.log"

log() {
  printf 'anix-install: %s\n' "$*" | tee -a "$logfile"
}

fail() {
  log "ERROR: $*"
  exit 1
}

wipe_file() {
  local file=$1
  [ -f "$file" ] || return 0
  shred -u -n 1 "$file" >/dev/null 2>&1 || {
    local size
    size=$(wc -c < "$file" 2>/dev/null || echo 0)
    [ "$size" -gt 0 ] || size=1
    dd if=/dev/zero of="$file" bs=1 count="$size" conv=notrunc status=none >/dev/null 2>&1 || true
    rm -f "$file"
  }
}

cleanup_staging_recovery() {
  wipe_file "$stage/recovery.txt"
}

cleanup_staging_secrets() {
  local file
  for file in "$stage/install.json" "$stage/repo.tar" "$stage/host_keys.tar" \
    "$stage/authorized_keys" "$stage/install.log"; do
    wipe_file "$file"
  done
}

save_local_recovery() {
  local src
  local target=/mnt/root/anix-luks-recovery.txt
  local tmp="$target.tmp"
  src=$(findmnt -rn -M /mnt -o SOURCE 2>/dev/null || true)
  src=${src%%\[*}
  if [ "$src" != "/dev/mapper/cryptroot" ]; then
    log "ERROR: refusing local recovery write; /mnt source is '$src'"
    return 1
  fi
  mkdir -p /mnt/root || return 1
  chmod 700 /mnt/root || return 1
  if ! (umask 077; printf '%s\n' "$recovery" > "$tmp"); then
    rm -f "$tmp" || true
    return 1
  fi
  chmod 600 "$tmp" || { rm -f "$tmp" || true; return 1; }
  chown 0:0 "$tmp" || { rm -f "$tmp" || true; return 1; }
  mv "$tmp" "$target" || { rm -f "$tmp" || true; return 1; }
  if ! timeout 30 sync; then
    rm -f "$target" || true
    return 1
  fi
  if [ ! -s "$target" ]; then
    return 1
  fi
  return 0
}

record_root_uuid() {
  local uuid=$1
  local tmp_conf="$conf.tmp"
  jq --arg uuid "$uuid" '.root_partition_uuid = $uuid' "$conf" > "$tmp_conf" ||
    { rm -f "$tmp_conf"; return 1; }
  mv "$tmp_conf" "$conf" || { rm -f "$tmp_conf"; return 1; }
  sync
}

if [ ! -f "$conf" ]; then
  log "no $conf; starting interactive mode"
  exit 0
fi
trap 'rm -f /tmp/luks.key; cleanup_staging_secrets; cleanup_staging_recovery' EXIT

host=$(jq -r '.host // "anix"' "$conf")
user=$(jq -r '.user // empty' "$conf")
esp_uuid=$(jq -r '.esp_partition_uuid // empty' "$conf")
root_uuid=$(jq -r '.root_partition_uuid // empty' "$conf")
windows_uuid=$(jq -r '.windows_partition_uuid // empty' "$conf")
root_size_gb=$(jq -r '.root_size_gb // 300' "$conf")
wifi_ssid=$(jq -r '.wifi.ssid // empty' "$conf")
wifi_psk=$(jq -r '.wifi.psk // empty' "$conf")
ts_key=$(jq -r '.tailscale.installer_authkey // empty' "$conf")

[ -n "$user" ] || fail "install.json is missing user"
[ -n "$esp_uuid" ] || fail "install.json is missing esp_partition_uuid"

if [ -n "$wifi_ssid" ]; then
  log "connecting Wi-Fi $wifi_ssid"
  wifi_ready=0
  for _ in $(seq 1 60); do
    if timeout 10 nmcli -t -f TYPE device status | grep -qx wifi; then
      wifi_ready=1
      break
    fi
    sleep 1
  done
  [ "$wifi_ready" -eq 1 ] || fail "no Wi-Fi device found within 60s"
  timeout 10 nmcli radio wifi on >/dev/null 2>&1 || true
  timeout 10 nmcli connection delete anix-installer >/dev/null 2>&1 || true
  timeout 10 nmcli connection add type wifi con-name anix-installer ifname '*' \
    wifi.ssid "$wifi_ssid" wifi-sec.key-mgmt wpa-psk wifi-sec.psk "$wifi_psk" \
    connection.autoconnect yes >/dev/null
  wifi_up=0
  for attempt in $(seq 1 12); do
    if timeout 30 nmcli connection up anix-installer >/dev/null; then
      wifi_up=1
      break
    fi
    log "WARN: Wi-Fi join attempt $attempt/12 failed"
    if [ "$attempt" -lt 12 ]; then
      sleep 5
    fi
  done
  [ "$wifi_up" -eq 1 ] || fail "could not join Wi-Fi $wifi_ssid"
fi

log "waiting for network"
network_ready=0
for _ in $(seq 1 60); do
  if curl -fsS --max-time 5 -o /dev/null https://cache.nixos.org/nix-cache-info; then
    network_ready=1
    break
  fi
  sleep 5
done
[ "$network_ready" -eq 1 ] || fail "no network path to cache.nixos.org"
if ! curl -fsS --max-time 5 -o /dev/null https://anix.cachix.org/nix-cache-info; then
  log "WARN: anix.cachix.org is unreachable; nixos-install may build missing paths from source"
fi

if [ -n "$ts_key" ]; then
  printf '%s\n' "$ts_key" > /run/anix-tailscale-key
  chmod 600 /run/anix-tailscale-key
  systemctl start tailscaled.service || true
  ts_up=0
  for attempt in $(seq 1 12); do
    if timeout 30 tailscale up --auth-key=file:/run/anix-tailscale-key \
      --hostname=anix-installer --accept-dns=false --accept-routes=false \
      --operator=root; then
      ts_up=1
      break
    fi
    log "WARN: Tailscale join attempt $attempt/12 failed"
    if [ "$attempt" -lt 12 ]; then
      sleep 5
    fi
  done
  if [ "$ts_up" -ne 1 ]; then
    log "WARN: Tailscale join failed after 12 attempts; continuing with local network"
  fi
fi

esp_dev=$(readlink -f "/dev/disk/by-partuuid/$esp_uuid") || fail "ESP partition not found"
esp_label=$(blkid -s LABEL -o value "$esp_dev" || true)
[ "$esp_label" = "ANIXESP" ] || fail "refusing to format ESP $esp_dev with label $esp_label"

mkdir -p /run/anix/repo
tar -xf "$stage/repo.tar" -C /run/anix/repo
# Use the installer image's locked /etc/nix/nix.conf (Cachix substituter and
# trusted keys) to evaluate the target and fetch locked flake inputs before
# any NTFS resize or partition change.
log "preflighting target $host evaluation before disk changes"
if ! nix eval --raw --no-write-lock-file \
  "path:/run/anix/repo#nixosConfigurations.$host.config.system.build.toplevel.drvPath" \
  > /run/anix/toplevel.drv || [ ! -s /run/anix/toplevel.drv ]; then
  fail "target $host evaluation failed before disk changes"
fi
log "target $host evaluated to $(cat /run/anix/toplevel.drv)"

if [ -z "$root_uuid" ]; then
  [ -n "$windows_uuid" ] || fail "install.json is missing root_partition_uuid and windows_partition_uuid"
  case "$root_size_gb" in
    ''|*[!0-9]*) fail "root_size_gb is not a positive integer: $root_size_gb" ;;
  esac
  [ "$root_size_gb" -gt 0 ] || fail "root_size_gb must be greater than zero"
  win_dev=$(readlink -f "/dev/disk/by-partuuid/$windows_uuid") || fail "Windows partition not found"
  if findmnt -rn -S "$win_dev" >/dev/null 2>&1; then
    fail "Windows partition $win_dev is mounted"
  fi
  win_partn=$(lsblk -no PARTN "$win_dev" | head -n 1)
  win_pkname=$(lsblk -no PKNAME "$win_dev" | head -n 1)
  [ -n "$win_partn" ] && [ -n "$win_pkname" ] || fail "could not identify Windows partition"
  esp_pkname=$(lsblk -no PKNAME "$esp_dev" | head -n 1)
  [ -n "$esp_pkname" ] || fail "could not identify ESP disk"
  [ "$esp_pkname" = "$win_pkname" ] ||
    fail "Windows partition $win_dev and ESP $esp_dev are on different disks"
  root_size_sectors=$((root_size_gb * 2097152))
  existing_partn=$(lsblk -nr -o PARTN,PARTLABEL "/dev/$win_pkname" |
    awk '$2 == "anix-luks" { print $1; exit }')
  if [ -n "$existing_partn" ]; then
    next_partn=$existing_partn
    case "$win_pkname" in
      nvme*|mmcblk*|loop*) root_dev="/dev/${win_pkname}p$next_partn" ;;
      *) root_dev="/dev/${win_pkname}$next_partn" ;;
    esac
    for _ in $(seq 1 10); do
      [ -b "$root_dev" ] && break
      sleep 1
    done
    [ -b "$root_dev" ] || fail "existing root partition $root_dev did not appear"
    root_uuid=$(blkid -s PARTUUID -o value "$root_dev" || true)
    [ -n "$root_uuid" ] || fail "could not read PARTUUID for existing root partition $root_dev"
    record_root_uuid "$root_uuid" || fail "could not record root_partition_uuid in $conf"
    log "reusing existing anix-luks partition $root_dev (PARTUUID $root_uuid)"
  else
    win_name=$(basename "$win_dev")
    esp_name=$(basename "$esp_dev")
    [ -r "/sys/class/block/$win_name/start" ] && [ -r "/sys/class/block/$win_name/size" ] ||
      fail "could not read Windows partition geometry for $win_dev"
    [ -r "/sys/class/block/$esp_name/start" ] ||
      fail "could not read ESP partition geometry for $esp_dev"
    win_start_s=$(cat "/sys/class/block/$win_name/start")
    win_size_s=$(cat "/sys/class/block/$win_name/size")
    esp_start_s=$(cat "/sys/class/block/$esp_name/start")
    win_end_s=$((win_start_s + win_size_s - 1))
    free_start_s=$(( (win_end_s + 1 + 2047) / 2048 * 2048 ))
    free_sectors=$((esp_start_s - free_start_s))
    if [ "$free_sectors" -ge "$root_size_sectors" ]; then
      root_start_s=$free_start_s
      root_end_s=$((root_start_s + root_size_sectors - 1))
      [ "$root_end_s" -lt "$esp_start_s" ] ||
        fail "no room for root partition between Windows ($root_end_s) and ESP ($esp_start_s)"
      log "using existing free space for root partition"
    else
      release_sectors=$((root_size_sectors + 131072))
      [ "$win_size_s" -gt "$release_sectors" ] ||
        fail "Windows partition $win_dev is too small to shrink by $root_size_gb GB"
      new_win_size_s=$((win_size_s - release_sectors))
      new_win_end_s=$((win_start_s + new_win_size_s - 1))
      new_win_size_bytes=$((new_win_size_s * 512))
      root_start_s=$(( (new_win_end_s + 1 + 2047) / 2048 * 2048 ))
      root_end_s=$((root_start_s + root_size_sectors - 1))
      [ "$root_end_s" -lt "$esp_start_s" ] ||
        fail "no room for root partition between Windows ($root_end_s) and ESP ($esp_start_s)"
      log "shrinking Windows filesystem offline to $new_win_size_bytes bytes"
      ntfsresize -n -s "$new_win_size_bytes" "$win_dev" >/dev/null ||
        fail "ntfsresize dry run failed"
      ntfsresize -f -s "$new_win_size_bytes" "$win_dev" ||
        fail "ntfsresize failed"
      parted -s "/dev/$win_pkname" unit s resizepart "$win_partn" "$new_win_end_s" ||
        fail "could not shrink Windows partition"
      partprobe "/dev/$win_pkname" || true
      sleep 2
    fi
    next_partn=$(lsblk -nr -o PARTN "/dev/$win_pkname" | sort -n | tail -n 1)
    next_partn=$((next_partn + 1))
    sgdisk -n "$next_partn:$root_start_s:$root_end_s" -t "$next_partn:8300" \
      -c "$next_partn:anix-luks" "/dev/$win_pkname" ||
      fail "could not create root partition"
    partprobe "/dev/$win_pkname" || true
    sleep 2
    case "$win_pkname" in
      nvme*|mmcblk*|loop*) root_dev="/dev/${win_pkname}p$next_partn" ;;
      *) root_dev="/dev/${win_pkname}$next_partn" ;;
    esac
    for _ in $(seq 1 10); do
      [ -b "$root_dev" ] && break
      sleep 1
    done
    [ -b "$root_dev" ] || fail "new root partition $root_dev did not appear"
    root_uuid=$(blkid -s PARTUUID -o value "$root_dev" || true)
    [ -n "$root_uuid" ] || fail "could not read PARTUUID for new root partition $root_dev"
    record_root_uuid "$root_uuid" || fail "could not record root_partition_uuid in $conf"
    log "created root partition $root_dev (PARTUUID $root_uuid)"
  fi
else
  root_dev=$(readlink -f "/dev/disk/by-partuuid/$root_uuid") || fail "root partition not found"
fi
[ "$esp_dev" != "$root_dev" ] || fail "ESP and root resolve to the same partition"
root_fs=$(blkid -s TYPE -o value "$root_dev" || true)
[ -z "$root_fs" ] || fail "refusing to format root partition $root_dev with existing filesystem $root_fs"
if findmnt -rn -S "$root_dev" >/dev/null 2>&1; then
  fail "root partition $root_dev is mounted"
fi

log "formatting ESP $esp_dev"
mkfs.vfat -F32 -n ANIXESP "$esp_dev" >/dev/null

partn=$(lsblk -no PARTN "$root_dev" | head -n 1)
pkname=$(lsblk -no PKNAME "$root_dev" | head -n 1)
if [ -n "$partn" ] && [ -n "$pkname" ]; then
  sgdisk -c "${partn}:anix-luks" "/dev/$pkname" >/dev/null ||
    fail "could not set root partition label"
fi

recovery=$(head -c 32 /dev/urandom | base64 | tr -d '\n=' | tr '+/' '-_')
mkdir -p /run/anix
printf '%s' "$recovery" > /tmp/luks.key
chmod 600 /tmp/luks.key
cleanup_staging_recovery
printf '%s\n' "$recovery" > /run/anix/recovery.txt
chmod 600 /run/anix/recovery.txt
log "LUKS recovery passphrase generated; readable at /run/anix/recovery.txt"

log "creating LUKS container on $root_dev"
cryptsetup luksFormat --type luks2 --batch-mode --key-file /tmp/luks.key "$root_dev" >/dev/null
systemd-cryptenroll --tpm2-device=auto --tpm2-pcrs=7 --unlock-key-file=/tmp/luks.key "$root_dev" ||
  fail "TPM2 enrollment failed"
cryptsetup open --key-file /tmp/luks.key --allow-discards "$root_dev" cryptroot ||
  fail "could not open LUKS container"

mkfs.btrfs -f -L anix /dev/mapper/cryptroot >/dev/null
mkdir -p /mnt
mount /dev/mapper/cryptroot /mnt
for sub in @ @home @nix @var @swap; do
  btrfs subvolume create "/mnt/$sub" >/dev/null
done
umount /mnt

mount -o subvol=@,compress=zstd:3,noatime /dev/mapper/cryptroot /mnt
mkdir -p /mnt/home /mnt/nix /mnt/var /mnt/swap /mnt/boot
mount -o subvol=@home,compress=zstd:3,noatime /dev/mapper/cryptroot /mnt/home
mount -o subvol=@nix,compress=zstd:3,noatime /dev/mapper/cryptroot /mnt/nix
mount -o subvol=@var,compress=zstd:3,noatime /dev/mapper/cryptroot /mnt/var
mount -o subvol=@swap,compress=no,noatime /dev/mapper/cryptroot /mnt/swap
mount "$esp_dev" /mnt/boot
btrfs filesystem mkswapfile --size 16G /mnt/swap/swapfile
mkdir -p /mnt/var/lib/anix-build
chmod 0755 /mnt/var/lib/anix-build

log "installing NixOS $host"
nixos-install --flake "path:/run/anix/repo#$host" --root /mnt --no-root-passwd --no-channel-copy \
  --option build-dir /mnt/var/lib/anix-build ||
  fail "nixos-install failed"

if [ -f "$stage/host_keys.tar" ]; then
  mkdir -p /mnt/etc/ssh
  tar -xf "$stage/host_keys.tar" -C /mnt/etc/ssh
  chmod 600 /mnt/etc/ssh/ssh_host_*_key 2>/dev/null || true
  chmod 644 /mnt/etc/ssh/ssh_host_*_key.pub 2>/dev/null || true
  chown root:root /mnt/etc/ssh/ssh_host_* 2>/dev/null || true
fi

sops_config=/run/anix/repo/local/.sops.yaml
[ -f "$sops_config" ] || sops_config=/run/anix/repo/.sops.yaml
sops_key=/run/anix/sops-age-key
sops_saved=0
if [ -f "$sops_config" ] && [ -f /run/anix/repo/local/secrets/secrets.yaml ] &&
  [ -f /mnt/etc/ssh/ssh_host_ed25519_key ] &&
  (umask 077; ssh-to-age -private-key -i /mnt/etc/ssh/ssh_host_ed25519_key > "$sops_key") &&
  printf '%s' "$recovery" | jq -Rs . |
    SOPS_AGE_KEY_FILE="$sops_key" sops --config "$sops_config" set --value-stdin \
      /run/anix/repo/local/secrets/secrets.yaml '["luks-recovery-passphrase"]' >/dev/null; then
  sops_saved=1
  log "LUKS recovery passphrase stored in sops as luks-recovery-passphrase"
else
  log "ERROR: could not store LUKS recovery passphrase in sops; save /run/anix/recovery.txt offline and add it to local/secrets/secrets.yaml as luks-recovery-passphrase"
fi
rm -f "$sops_key"
log "LUKS recovery passphrase is in /run/anix/recovery.txt; read it over installer SSH and store it offline"

uid=$(nixos-enter --root /mnt --command "id -u $user" 2>/dev/null | tr -d '\r' || true)
gid=$(nixos-enter --root /mnt --command "id -g $user" 2>/dev/null | tr -d '\r' || true)
if [ -z "$uid" ] || [ -z "$gid" ]; then
  fail "could not determine uid/gid for $user"
fi
mkdir -p "/mnt/home/$user/.config"
rm -rf "/mnt/home/$user/.config/anix"
cp -a /run/anix/repo "/mnt/home/$user/.config/anix"
chmod 600 "/mnt/home/$user/.config/anix/local"/initrd-* \
  "/mnt/home/$user/.config/anix/local"/initrd_* 2>/dev/null || true
chown -R "$uid:$gid" "/mnt/home/$user/.config"

rm -f /mnt/boot/loader/entries/anix-installer.conf
rm -rf /mnt/boot/EFI/anix

entries=$(efibootmgr 2>/dev/null || true)
installer_ids=$(printf '%s\n' "$entries" | awk '/^Boot[0-9A-Fa-f][0-9A-Fa-f][0-9A-Fa-f][0-9A-Fa-f]\*? / { id=substr($1,5,4); line=$0; sub(/^Boot[0-9A-Fa-f][0-9A-Fa-f][0-9A-Fa-f][0-9A-Fa-f]\*? /, "", line); if (line ~ /anix-installer/) print id }')
for id in $installer_ids; do
  efibootmgr -b "$id" -B >/dev/null 2>&1 || true
done
entries=$(efibootmgr 2>/dev/null || true)
nixos_id=$(printf '%s\n' "$entries" | awk '/^Boot[0-9A-Fa-f][0-9A-Fa-f][0-9A-Fa-f][0-9A-Fa-f]\*? / { id=substr($1,5,4); line=$0; sub(/^Boot[0-9A-Fa-f][0-9A-Fa-f][0-9A-Fa-f][0-9A-Fa-f]\*? /, "", line); if (line ~ /Linux Boot Manager|systemd-boot/ && line !~ /anix/) { print id; exit } }')
windows_id=$(printf '%s\n' "$entries" | awk '/^Boot[0-9A-Fa-f][0-9A-Fa-f][0-9A-Fa-f][0-9A-Fa-f]\*? / { id=substr($1,5,4); line=$0; sub(/^Boot[0-9A-Fa-f][0-9A-Fa-f][0-9A-Fa-f][0-9A-Fa-f]\*? /, "", line); if (line ~ /Windows Boot Manager/) { print id; exit } }')
[ -n "$nixos_id" ] || fail "NixOS UEFI boot entry not found after install"
printf '%s\n' "$entries" | awk -v id="$nixos_id" '
  $1 ~ ("^Boot" id "\\*?$") { found=1 }
  END { exit(found ? 0 : 1) }
' || fail "NixOS UEFI boot entry Boot$nixos_id is missing"
order=$(efibootmgr 2>/dev/null | awk '/^BootOrder:/ { print $2 }')
new_order=""
add_order_id() {
  [ -n "$1" ] || return 0
  for deleted in $installer_ids; do
    [ "$1" = "$deleted" ] && return 0
  done
  case ",$new_order," in
    *",$1,"*) return 0 ;;
  esac
  if [ -z "$new_order" ]; then
    new_order="$1"
  else
    new_order="$new_order,$1"
  fi
}
add_order_id "$windows_id"
for id in $(printf '%s\n' "$order" | tr ',' ' '); do
  add_order_id "$id"
done
add_order_id "$nixos_id"
efibootmgr -o "$new_order" >/dev/null 2>&1 || fail "could not set BootOrder with NixOS"
efibootmgr -n "$nixos_id" >/dev/null 2>&1 || fail "could not arm BootNext for NixOS"
printf 'anix installed\n' > /mnt/boot/anix-install-complete
printf 'anix installed\n' > "$stage/install-complete"
sync
log "install complete; save the recovery passphrase from /run/anix/recovery.txt to offline storage"
confirm=/run/anix/recovery-saved
recovery_timeout=${ANIX_RECOVERY_TIMEOUT:-300}
rm -f "$confirm"
log "when the offline copy is saved, run over SSH: touch $confirm"
waited=0
while [ ! -e "$confirm" ] && [ "$waited" -lt "$recovery_timeout" ]; do
  sleep 5
  waited=$((waited + 5))
done
if [ -e "$confirm" ]; then
  log "recovery copy confirmed; rebooting into NixOS"
elif [ "$sops_saved" -eq 1 ]; then
  log "WARN: no offline confirmation after ${recovery_timeout}s; recovery passphrase is stored in sops; rebooting into NixOS"
else
  log "WARN: no offline confirmation after ${recovery_timeout}s; saving recovery passphrase to /mnt/root/anix-luks-recovery.txt"
  if save_local_recovery; then
    log "WARN: recovery passphrase saved to /mnt/root/anix-luks-recovery.txt; rebooting into NixOS"
  else
    log "ERROR: could not save recovery passphrase locally; holding installer without rebooting"
    mkdir -p /run/anix
    : > /run/anix/recovery-hold
    while :; do
      if [ -e "$confirm" ]; then
        log "recovery copy confirmed; rebooting into NixOS"
        break
      fi
      if save_local_recovery; then
        log "WARN: recovery passphrase saved to /mnt/root/anix-luks-recovery.txt; rebooting into NixOS"
        break
      fi
      sleep 30
    done
  fi
fi
rm -f /run/anix/recovery-hold
umount -R /mnt || true
cleanup_staging_secrets
cleanup_staging_recovery
rm -f /tmp/luks.key /run/anix-tailscale-key /run/anix/recovery.txt
rm -rf /run/anix/repo
sync
systemctl reboot
