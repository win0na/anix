#!/usr/bin/env bash
# Build the sealed bare-metal installer bundle for this host.
set -euo pipefail

repo=$(cd "$(dirname "$0")/.." && pwd)
host=${ANIX_HOST:-}
user=${ANIX_USER:-}
ssid=${ANIX_WIFI_SSID:-}
wifi_secret=${ANIX_WIFI_SECRET:-}
root_gb=300
out=

usage() {
  echo "usage: $0 --out DIR --host HOST --user USER --ssid SSID --wifi-secret KEY [--repo DIR] [--root-gb N]" >&2
  echo "   or set ANIX_HOST, ANIX_USER, ANIX_WIFI_SSID, and ANIX_WIFI_SECRET" >&2
  exit 2
}

while [ $# -gt 0 ]; do
  case "$1" in
    --repo) repo=$2; shift 2 ;;
    --out) out=$2; shift 2 ;;
    --host) host=$2; shift 2 ;;
    --user) user=$2; shift 2 ;;
    --ssid) ssid=$2; shift 2 ;;
    --wifi-secret) wifi_secret=$2; shift 2 ;;
    --root-gb) root_gb=$2; shift 2 ;;
    -h|--help) usage ;;
    *) echo "unknown argument: $1" >&2; usage ;;
  esac
done
[ -n "$out" ] || usage
[ -n "$host" ] && [ -n "$user" ] && [ -n "$ssid" ] && [ -n "$wifi_secret" ] || usage
test -d "$repo"
repo=$(cd "$repo" && pwd)

local_dir="$repo/local"
secrets="$local_dir/secrets/secrets.yaml"
[ -f "$secrets" ] || { echo "missing $secrets" >&2; exit 1; }

umask 077
mkdir -p "$local_dir"
if [ ! -f "$local_dir/authorized_keys" ]; then
  cp "$HOME/.ssh/authorized_keys" "$local_dir/authorized_keys"
fi
if [ ! -f "$local_dir/initrd_ssh_host_ed25519_key" ]; then
  ssh-keygen -q -t ed25519 -N '' -f "$local_dir/initrd_ssh_host_ed25519_key" -C anix-initrd
fi
wifi_env=$(sops -d --extract '["'"$wifi_secret"'"]' "$secrets")
wifi_psk=$(printf '%s\n' "$wifi_env" | sed -n 's/^WIFI_PSK=//p' | head -n 1)
[ -n "$wifi_psk" ] || { echo "$wifi_secret does not contain WIFI_PSK" >&2; exit 1; }
tailscale_key=$(sops -d --extract '["tailscale-authkey"]' "$secrets")

printf 'ctrl_interface=/run/wpa_supplicant\nnetwork={\n  ssid="%s"\n  psk="%s"\n  key_mgmt=WPA-PSK\n}\n' "$ssid" "$wifi_psk" > "$local_dir/initrd-wpa.conf"
printf '%s\n' "$tailscale_key" > "$local_dir/initrd-tailscale-authkey"
chmod 600 "$local_dir"/initrd-* "$local_dir/authorized_keys"

echo "building installer staging in $repo"
staging=$(nix build --no-link --print-out-paths "path:$repo#packages.x86_64-linux.anix-installer")

mkdir -p "$out/esp" "$out/payload/anix"
if [ -e "$out/esp" ]; then chmod -R u+w "$out/esp"; fi
rm -rf "$out/esp/EFI" "$out/esp/loader"
cp -r --no-preserve=mode "$staging/EFI" "$staging/loader" "$out/esp/"
chmod -R u+w "$out/esp"
cp --no-preserve=mode "$staging/anix/nix-store.squashfs" "$out/payload/anix/nix-store.squashfs"

tar -C "$repo" \
  --exclude=.git --exclude=.slim --exclude=target --exclude=result --exclude=node_modules \
  -cf "$out/payload/anix/repo.tar" .
sudo sh -c 'cd /etc/ssh && exec tar -cf - ssh_host_*' | tee "$out/payload/anix/host_keys.tar" >/dev/null
cp "$local_dir/authorized_keys" "$out/payload/anix/authorized_keys"
chmod 600 "$out/payload/anix/authorized_keys"

jq -n \
  --arg host "$host" \
  --arg user "$user" \
  --arg ssid "$ssid" \
  --arg psk "$wifi_psk" \
  --arg ts "$tailscale_key" \
  --argjson root_gb "$root_gb" \
  '{
    host: $host,
    user: $user,
    root_size_gb: $root_gb,
    wifi: { ssid: $ssid, psk: $psk },
    tailscale: { installer_authkey: $ts },
    esp_partition_uuid: "",
    staging_partition_uuid: "",
    root_partition_uuid: "",
    windows_partition_uuid: ""
  }' > "$out/payload/anix/install.json"
chmod 600 "$out/payload/anix/install.json" "$out/payload/anix/repo.tar" "$out/payload/anix/host_keys.tar"

du -sh "$out" "$out/payload/anix"/*
