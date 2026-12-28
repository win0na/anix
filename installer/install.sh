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

if [ ! -f "$conf" ]; then
  log "no $conf; starting interactive mode"
  exit 0
fi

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
  nmcli radio wifi on >/dev/null 2>&1 || true
  nmcli connection delete anix-installer >/dev/null 2>&1 || true
  nmcli connection add type wifi con-name anix-installer ifname '*' \
    wifi.ssid "$wifi_ssid" wifi-sec.key-mgmt wpa-psk wifi-sec.psk "$wifi_psk" \
    connection.autoconnect yes >/dev/null
  nmcli connection up anix-installer >/dev/null || fail "could not join Wi-Fi $wifi_ssid"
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

if [ -n "$ts_key" ]; then
  printf '%s\n' "$ts_key" > /run/anix-tailscale-key
  chmod 600 /run/anix-tailscale-key
  systemctl start tailscaled.service || true
  tailscale up --auth-key=file:/run/anix-tailscale-key --hostname=anix-installer \
    --accept-dns=false --accept-routes=false --operator=root ||
    log "Tailscale join failed; continuing with local network"
fi

esp_dev=$(readlink -f "/dev/disk/by-partuuid/$esp_uuid") || fail "ESP partition not found"
esp_label=$(blkid -s LABEL -o value "$esp_dev" || true)
[ "$esp_label" = "ANIXESP" ] || fail "refusing to format ESP $esp_dev with label $esp_label"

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
  win_name=$(basename "$win_dev")
  esp_name=$(basename "$esp_dev")
  [ -r "/sys/class/block/$win_name/start" ] && [ -r "/sys/class/block/$win_name/size" ] ||
    fail "could not read Windows partition geometry for $win_dev"
  [ -r "/sys/class/block/$esp_name/start" ] ||
    fail "could not read ESP partition geometry for $esp_dev"
  win_start_s=$(cat "/sys/class/block/$win_name/start")
  win_size_s=$(cat "/sys/class/block/$win_name/size")
  esp_start_s=$(cat "/sys/class/block/$esp_name/start")
  root_size_sectors=$((root_size_gb * 2097152))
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
printf '%s\n' "$recovery" > "$stage/recovery.txt"
printf '%s\n' "$recovery" > /run/anix/recovery.txt
chmod 600 /run/anix/recovery.txt
log "LUKS recovery passphrase generated; readable at /run/anix/recovery.txt and $stage/recovery.txt"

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

mkdir -p /run/anix/repo
tar -xf "$stage/repo.tar" -C /run/anix/repo
log "installing NixOS $host"
nixos-install --flake "path:/run/anix/repo#$host" --root /mnt --no-root-passwd --no-channel-copy ||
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
if [ -f "$sops_config" ] && [ -f /run/anix/repo/local/secrets/secrets.yaml ] &&
  [ -f /mnt/etc/ssh/ssh_host_ed25519_key ] &&
  (umask 077; ssh-to-age -private-key -i /mnt/etc/ssh/ssh_host_ed25519_key > "$sops_key") &&
  printf '%s' "$recovery" | jq -Rs . |
    SOPS_AGE_KEY_FILE="$sops_key" sops --config "$sops_config" set --value-stdin \
      /run/anix/repo/local/secrets/secrets.yaml '["luks-recovery-passphrase"]' >/dev/null; then
  log "LUKS recovery passphrase stored in sops as luks-recovery-passphrase"
else
  log "ERROR: could not store LUKS recovery passphrase in sops; save /run/anix/recovery.txt offline and add it to local/secrets/secrets.yaml as luks-recovery-passphrase"
fi
rm -f "$sops_key"
log "LUKS recovery passphrase is in /run/anix/recovery.txt and $stage/recovery.txt; read it over installer SSH and store it offline"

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
rm -f "$confirm"
log "when the offline copy is saved, run over SSH: touch $confirm"
waited=0
while [ ! -e "$confirm" ] && [ "$waited" -lt 300 ]; do
  sleep 5
  waited=$((waited + 5))
done
recovery_confirmed=0
if [ -e "$confirm" ]; then
  recovery_confirmed=1
  log "recovery copy confirmed; rebooting into NixOS"
else
  log "WARN: no recovery confirmation after 300s; keeping $stage/recovery.txt on staging"
fi
umount -R /mnt || true
for file in "$stage/install.json" "$stage/repo.tar" "$stage/host_keys.tar" \
  "$stage/authorized_keys" "$stage/install.log"; do
  if [ -f "$file" ]; then
    shred -u -n 1 "$file" >/dev/null 2>&1 || rm -f "$file"
  fi
done
if [ "$recovery_confirmed" -eq 1 ] && [ -f "$stage/recovery.txt" ]; then
  shred -u -n 1 "$stage/recovery.txt" >/dev/null 2>&1 || rm -f "$stage/recovery.txt"
fi
rm -f /tmp/luks.key /run/anix-tailscale-key /run/anix/recovery.txt
rm -rf /run/anix/repo
sync
systemctl reboot
