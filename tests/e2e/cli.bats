#!/usr/bin/env bats
bats_require_minimum_version 1.5.0

setup() {
  load lib
  e2e_setup
}

# A Rex stub with one host, for the list and check forms. The shared stub only
# answers `server status`, so these tests write their own.
rex_hosts_stub() {
  mkdir -p "$BATS_TEST_TMPDIR/bin"
  cat >"$BATS_TEST_TMPDIR/bin/rex" <<'SH'
#!/usr/bin/env bash
case " $* " in
  *" hosts check "*)
    cat <<'JSON'
{"hosts":[{"name":"amac","endpoint":"https://amac.tailnet.ts.net","status":"reachable"}]}
JSON
    ;;
  *" hosts "*)
    cat <<'JSON'
{"hosts":[{"name":"amac","endpoint":"https://amac.tailnet.ts.net"}]}
JSON
    ;;
  *) exit 0 ;;
esac
SH
  chmod +x "$BATS_TEST_TMPDIR/bin/rex"
}

# A fake hcli that records its argv and HCLI_API_KEY, then writes a file setup
# rejects before it reaches the network.
hcli_probe_stub() {
  local bin=$1 log=$2
  mkdir -p "$bin"
  cat >"$bin/hcli" <<'SH'
#!/bin/sh
set -eu
[ "$1" = "--disable-updates" ]
[ "$2" = "download" ]
[ "$3" = "--output-dir" ]
[ -n "${ANIX_E2E_HCLI_LOG:-}" ] || exit 2
printf '%s' "$*" >"$ANIX_E2E_HCLI_LOG.argv"
if [ "${HCLI_API_KEY+x}" = x ]; then
  printf '%s' "$HCLI_API_KEY" >"$ANIX_E2E_HCLI_LOG.key"
else
  printf '__unset__' >"$ANIX_E2E_HCLI_LOG.key"
fi
printf 'not an installer\n' >"$4/unsupported.txt"
SH
  chmod +x "$bin/hcli"
}

@test "anix version prints the crate version" {
  run "$ANIX_CLI" version
  [ "$status" -eq 0 ]
  [ "$output" = "anix 0.1.0" ]
}

@test "commands outside the JSON contract reject --json" {
  e2e_run_json "$ANIX_CLI" projects --json
  # Rejecting a flag is a usage error, the same status clap uses for one.
  [ "$status" -eq 2 ] || { echo "$output"; return 1; }
  jq -e '.ok == false' <<<"$output" >/dev/null
  jq -e '.error | contains("--json is only supported")' <<<"$output" >/dev/null
}

@test "clap usage errors honor --json" {
  e2e_run_json "$ANIX_CLI" --json doctor --bad
  [ "$status" -eq 2 ] || { echo "$output"; return 1; }
  jq -e '.ok == false' <<<"$output" >/dev/null
  jq -e '.error | type == "string"' <<<"$output" >/dev/null

  e2e_run_json "$ANIX_CLI" --json bogus
  [ "$status" -eq 2 ] || { echo "$output"; return 1; }
  jq -e '.ok == false' <<<"$output" >/dev/null

  # Help and version are not errors: clap prints them and exits 0.
  run "$ANIX_CLI" --json --help
  [ "$status" -eq 0 ]
  assert_contains "$output" "Usage:"
}

@test "doctor reports the checkout and the local config" {
  e2e_run_json "$ANIX_CLI" doctor --json
  [ "$status" -eq 0 ] || { echo "$output"; echo "$stderr" >&2; return 1; }
  jq -e '.ok == true and .exit_code == 0' <<<"$output" >/dev/null
  jq -e '.facts.host == "anix"' <<<"$output" >/dev/null
  jq -e '.facts.config | contains("local/anix.toml")' <<<"$output" >/dev/null
}

@test "a fresh dry run seeds both host flags" {
  export XDG_STATE_HOME=$BATS_TEST_TMPDIR/state
  rm -rf local
  e2e_run_split "$ANIX_CLI" install --dry-run --yes
  [ "$status" -eq 0 ] || { echo "$stderr"; return 1; }
  [ -z "$output" ] || { echo "stdout was not empty: $output"; return 1; }
  assert_contains "$stderr" "tailscale = true, rex = true"
  [[ ! -e "$XDG_STATE_HOME/anix" ]] || { echo "dry run created a state directory"; return 1; }
}

@test "install rejects the removed --migrate flag as a usage error" {
  e2e_run_split "$ANIX_CLI" install --migrate --dry-run
  [ "$status" -eq 2 ] || { echo "$output"; echo "$stderr" >&2; return 1; }
  assert_contains "$stderr" "--migrate"
}

@test "an existing checkout without host.toml stays off" {
  run "$ANIX_CLI" install --dry-run --yes
  [ "$status" -eq 0 ] || { echo "$output"; return 1; }
  assert_contains "$output" "tailscale = false, rex = false"
}

@test "install --dry-run plans a recovery key when the host recipient cannot be read" {
  if [[ ! -e /etc/NIXOS ]]; then
    skip "the recovery-key plan is on the NixOS install path"
  fi
  rm -f local/.sops.yaml
  export ANIX_HOST_KEY_PUB=$BATS_TEST_TMPDIR/missing-host.pub
  run "$ANIX_CLI" install --dry-run --yes
  [ "$status" -eq 0 ] || { echo "$output"; return 1; }
  assert_contains "$output" "would generate an offline recovery key"
  [[ $output != *"recovery recipient: present"* ]] || {
    echo "$output"
    return 1
  }
}

@test "--no-tailscale clears both flags on a fresh dry run" {
  rm -rf local
  run "$ANIX_CLI" install --dry-run --yes --no-tailscale
  [ "$status" -eq 0 ] || { echo "$output"; return 1; }
  assert_contains "$output" "tailscale = false, rex = false"
}

@test "rex status reports the disabled host flags" {
  run "$ANIX_CLI" rex status
  [ "$status" -eq 0 ] || { echo "$output"; return 1; }
  assert_contains "$output" "Rex: disabled in local/host.toml"
}

@test "rex status reports a healthy builtin node" {
  printf 'tailscale = true\nrex = true\n' >local/host.toml
  export ANIX_REX_BIN=$ANIX_E2E_STUBS/rex
  run "$ANIX_CLI" rex status
  [ "$status" -eq 0 ] || { echo "$output"; return 1; }
  assert_contains "$output" "Rex"
  assert_contains "$output" "healthy"
  assert_contains "$output" "rex-anix.tailnet.ts.net"
}

@test "rex status --json without a checkout still prints JSON" {
  e2e_run_json bash -c 'cd "$1" && "$2" rex status --json' _ "$BATS_TEST_TMPDIR" "$ANIX_CLI"
  [ "$status" -eq 3 ] || { echo "$output"; return 1; }
  jq -e '.configured == false and .exit_code == 3' <<<"$output" >/dev/null
  jq -e '.error == "no anix checkout"' <<<"$output" >/dev/null
}

@test "tailscale status --json without a checkout still prints JSON" {
  e2e_run_json bash -c 'cd "$1" && "$2" tailscale status --json' _ "$BATS_TEST_TMPDIR" "$ANIX_CLI"
  [ "$status" -eq 3 ] || { echo "$output"; return 1; }
  jq -e '.configured == false and .exit_code == 3' <<<"$output" >/dev/null
  jq -e '.error == "no anix checkout"' <<<"$output" >/dev/null
}

@test "rex status --json reports a missing binary as JSON" {
  printf 'tailscale = true\nrex = true\n' >local/host.toml
  ANIX_REX_BIN=/no/such/rex e2e_run_json "$ANIX_CLI" rex status --json
  [ "$status" -eq 3 ] || { echo "$output"; return 1; }
  jq -e '.configured == false and .exit_code == 3' <<<"$output" >/dev/null
  jq -e '.error | type == "string"' <<<"$output" >/dev/null
}

@test "tailscale status --json reports an unparsable binary as JSON" {
  printf 'tailscale = true\nrex = false\n' >local/host.toml
  mkdir -p "$BATS_TEST_TMPDIR/bin"
  printf '#!/bin/sh\necho not-json\n' >"$BATS_TEST_TMPDIR/bin/tailscale"
  chmod +x "$BATS_TEST_TMPDIR/bin/tailscale"
  PATH="$BATS_TEST_TMPDIR/bin:$PATH" e2e_run_json "$ANIX_CLI" tailscale status --json
  [ "$status" -eq 1 ] || { echo "$output"; return 1; }
  jq -e '.configured == false and .exit_code == 1' <<<"$output" >/dev/null
  jq -e '.error | type == "string"' <<<"$output" >/dev/null
}

@test "tailscale status reports the disabled host flags" {
  run "$ANIX_CLI" tailscale status
  [ "$status" -eq 0 ] || { echo "$output"; return 1; }
  assert_contains "$output" "host Tailscale: disabled in local/host.toml"
}

@test "a fresh install --yes completes without a Tailscale key" {
  rm -rf local
  seed_wslconfig
  run "$ANIX_CLI" install --yes
  [ "$status" -eq 0 ] || { echo "$output"; return 1; }
  assert_contains "$output" "the install continues without sops"
  [ -f local/host.toml ]
  grep -q '^tailscale = true$' local/host.toml
  grep -q '^rex = true$' local/host.toml
  assert_file "$ANIX_E2E_SYSTEM/switch.ok"
  [[ ! -e local/secrets/secrets.yaml ]]
}

@test "a zero-byte secrets file is treated as missing" {
  rm -rf local
  seed_wslconfig
  mkdir -p local/secrets
  : >local/secrets/secrets.yaml
  run "$ANIX_CLI" install --yes
  [ "$status" -eq 0 ] || { echo "$output"; return 1; }
  [[ ! -e local/secrets/secrets.yaml ]]
  grep -q '^tailscale = true$' local/host.toml
  grep -q '^rex = true$' local/host.toml
}

@test "a fresh install --yes stores a staged Tailscale key" {
  rm -rf local
  seed_wslconfig
  keyfile=$BATS_TEST_TMPDIR/tailscale.key
  printf 'tskey-e2e-test-key\n' >"$keyfile"
  ANIX_TAILSCALE_KEY_FILE=$keyfile run "$ANIX_CLI" install --yes
  [ "$status" -eq 0 ] || { echo "$output"; return 1; }
  [ -f local/secrets/secrets.yaml ]
  grep -q '^tailscale = true$' local/host.toml
  value=$(SOPS_AGE_KEY_FILE="$HOME/.config/sops/age/keys.txt" \
    sops decrypt --extract '["tailscale-authkey"]' local/secrets/secrets.yaml)
  [ "$value" = "tskey-e2e-test-key" ]
}

@test "a fresh install --yes --no-tailscale completes" {
  rm -rf local
  run "$ANIX_CLI" install --yes --no-tailscale
  [ "$status" -eq 0 ] || { echo "$output"; return 1; }
  [ -f local/host.toml ]
  grep -q '^tailscale = false$' local/host.toml
  grep -q '^rex = false$' local/host.toml
  assert_file "$ANIX_E2E_SYSTEM/switch.ok"
}

@test "tailscale key creates the secrets file and adds the host recipient" {
  seed_wslconfig
  rm -f local/secrets/secrets.yaml
  printf 'tailscale = true\nrex = true\n' >local/host.toml
  export ANIX_E2E_REQUIRE_HOST_RECIPIENT=1
  run bash -c 'printf "%s\n" tskey-test-1234567890 | "$1" tailscale key' _ "$ANIX_CLI"
  [ "$status" -eq 0 ] || { echo "$output"; return 1; }
  [ -s local/secrets/secrets.yaml ]
  grep -q 'anix: &anix' local/.sops.yaml
  grep -q '\*anix' local/.sops.yaml
  assert_file "$ANIX_E2E_SYSTEM/switch.ok"
  log="$ANIX_E2E_WIN_ROOT/Users/e2e/AppData/Local/Temp/anix/anix-install.log"
  assert_file "$log"
  grep -q 'Tailscale auth-key-file=.*prefix=tskey-' "$log"
  ! grep -q 'missing=1' "$log"
}

@test "tailscale key checks the WSL checkpoint before storing the key" {
  rm -f "$ANIX_E2E_WIN_ROOT/Users/e2e/.wslconfig"
  printf 'tailscale = true\nrex = true\n' >local/host.toml
  before=$(sha256sum local/secrets/secrets.yaml)
  run bash -c 'printf "%s\n" tskey-test-1234567890 | "$1" tailscale key' _ "$ANIX_CLI"
  [ "$status" -eq 3 ] || { echo "$output"; return 1; }
  assert_contains "$output" "wsl --shutdown"
  [ "$(sha256sum local/secrets/secrets.yaml)" = "$before" ]
  [[ ! -e "$ANIX_E2E_SYSTEM/switch.ok" ]]
}

@test "rex disable writes the flag off without a switch" {
  printf 'tailscale = true\nrex = true\n' >local/host.toml
  run "$ANIX_CLI" rex disable
  [ "$status" -eq 0 ] || { echo "$output"; return 1; }
  grep -q '^rex = false$' local/host.toml
  [[ ! -e "$ANIX_E2E_SYSTEM/switch.ok" ]]
}

@test "tailscale enable renames Windows before the switch and sends the key" {
  seed_wslconfig
  export ANIX_E2E_REQUIRE_WINDOWS_BEFORE_SWITCH=1
  run "$ANIX_CLI" tailscale enable --yes
  [ "$status" -eq 0 ] || { echo "$output"; return 1; }
  assert_contains "$output" "host Tailscale is up as anix"
  assert_file "$ANIX_E2E_WIN_ROOT/windows-action.ok"
  log="$ANIX_E2E_WIN_ROOT/Users/e2e/AppData/Local/Temp/anix/anix-install.log"
  assert_file "$log"
  grep -q 'Tailscale auth-key-file=' "$log"
  grep -q 'prefix=tskey-' "$log"
  ! grep -q 'missing=1' "$log"
}

@test "tailscale enable accepts a node that is running despite a failed up" {
  seed_wslconfig
  printf 'tailscale = true\nrex = false\n' >local/host.toml
  export ANIX_E2E_TAILSCALE=needs-login
  export ANIX_E2E_TAILSCALE_UP_FAIL=1 ANIX_E2E_TAILSCALE_UP_STATE=running
  export ANIX_E2E_TAILSCALE_STATE=$fx/tailscale.state
  run "$ANIX_CLI" tailscale enable --yes
  [ "$status" -eq 0 ] || { echo "$output"; return 1; }
  assert_contains "$output" "host Tailscale is up as anix"
}

@test "tailscale enable reports a failed up when the node stays logged out" {
  seed_wslconfig
  printf 'tailscale = true\nrex = false\n' >local/host.toml
  export ANIX_E2E_TAILSCALE=needs-login ANIX_E2E_TAILSCALE_UP_FAIL=1
  run "$ANIX_CLI" tailscale enable --yes
  [ "$status" -eq 3 ] || { echo "$output"; return 1; }
  assert_contains "$output" "tailscale up failed"
}

@test "tailscale enable checks a missing stored key before the switch" {
  seed_wslconfig
  e2e_set_secret '["tailscale-authkey"]' ""
  run "$ANIX_CLI" tailscale enable --yes
  [ "$status" -ne 0 ] || { echo "$output"; return 1; }
  assert_contains "$output" "tailscale-authkey is missing"
  [[ ! -e "$ANIX_E2E_SYSTEM/switch.ok" ]]
  [[ ! -e local/host.toml ]] || grep -q '^tailscale = false$' local/host.toml
}

@test "tailscale status reports a needs-login node as an action" {
  printf 'tailscale = true\nrex = false\n' >local/host.toml
  export ANIX_E2E_TAILSCALE=needs-login
  run "$ANIX_CLI" tailscale status
  [ "$status" -eq 3 ] || { echo "$output"; return 1; }
  assert_contains "$output" "NeedsLogin"
  assert_contains "$output" "anix tailscale enable"
}

@test "tailscale status rejects a DNS-collided host name" {
  printf 'tailscale = true\nrex = false\n' >local/host.toml
  export ANIX_E2E_TAILSCALE=collision
  run "$ANIX_CLI" tailscale status
  [ "$status" -eq 3 ] || { echo "$output"; return 1; }
  assert_contains "$output" "expected anix"
  assert_contains "$output" "anix-1.tailnet.ts.net"
}

@test "rex endpoint asks the human to enable Rex" {
  run "$ANIX_CLI" rex endpoint
  [ "$status" -eq 3 ] || { echo "$output"; return 1; }
  assert_contains "$output" "Rex: disabled in local/host.toml"
}

@test "doctor fails on a broken local config" {
  printf 'anix = 3\n' >local/anix.toml
  e2e_run_json "$ANIX_CLI" doctor --json
  [ "$status" -eq 1 ] || { echo "$output"; return 1; }
  jq -e '.ok == false and .exit_code == 1' <<<"$output" >/dev/null
  jq -e 'any(.checks[]; .id == "config" and .status == "fail" and (.summary | test("invalid")))' \
    <<<"$output" >/dev/null
}

@test "rebuild --json fails clearly instead of prompting for a recipient" {
  # The encrypted file lacks the host recipient, and .sops.yaml names a
  # different one, so the normal path would ask whether to replace it. A JSON
  # caller must get an error envelope instead of a default or a hang.
  sed -i '/^keys:$/a\  anix: \&anix age1wrongwrongwrongwrongwrongwrongwrongwrongwrongwrongwrong' \
    local/.sops.yaml
  e2e_run_json "$ANIX_CLI" rebuild --json
  [ "$status" -eq 1 ] || { echo "$output"; echo "$stderr" >&2; return 1; }
  jq -e '.ok == false' <<<"$output" >/dev/null
  jq -e '.error | contains("--json cannot prompt")' <<<"$output" >/dev/null
  [[ ! -e "$ANIX_E2E_SYSTEM/switch.ok" ]]
}

@test "rebuild renames Windows before the Linux switch" {
  seed_wslconfig
  printf 'tailscale = true\nrex = false\n' >local/host.toml
  export ANIX_E2E_REQUIRE_WINDOWS_BEFORE_SWITCH=1
  run "$ANIX_CLI" rebuild
  [ "$status" -eq 0 ] || { echo "$output"; return 1; }
  assert_file "$ANIX_E2E_WIN_ROOT/windows-action.ok"
  attempts=$ANIX_E2E_WIN_ROOT/windows-action.attempts
  assert_file "$attempts"
  [ "$(cat "$attempts")" = "1" ]
  assert_file "$ANIX_E2E_SYSTEM/switch.ok"
  log="$ANIX_E2E_WIN_ROOT/Users/e2e/AppData/Local/Temp/anix/anix-install.log"
  assert_file "$log"
  [ "$(grep -c 'Tailscale attempt=1 post=0' "$log")" = "1" ]
}

@test "rebuild retries a failed Windows action after the switch" {
  seed_wslconfig
  printf 'tailscale = true\nrex = false\n' >local/host.toml
  export ANIX_E2E_WINDOWS_FAIL_FIRST=1
  run "$ANIX_CLI" rebuild
  [ "$status" -eq 0 ] || { echo "$output"; return 1; }
  attempts=$ANIX_E2E_WIN_ROOT/windows-action.attempts
  assert_file "$attempts"
  [ "$(cat "$attempts")" = "2" ]
  assert_file "$ANIX_E2E_WIN_ROOT/windows-action.ok"
  assert_file "$ANIX_E2E_SYSTEM/switch.ok"
  log="$ANIX_E2E_WIN_ROOT/Users/e2e/AppData/Local/Temp/anix/anix-install.log"
  grep -q 'Tailscale attempt=1 post=0' "$log"
  grep -q 'Tailscale attempt=2 post=1' "$log"
}

@test "rebuild repairs a collided host name after the switch" {
  seed_wslconfig
  printf 'tailscale = true\nrex = false\n' >local/host.toml
  export ANIX_E2E_TAILSCALE=collision
  export ANIX_E2E_TAILSCALE_STATE=$fx/tailscale.state
  run "$ANIX_CLI" rebuild
  [ "$status" -eq 0 ] || { echo "$output"; return 1; }
  assert_file "$fx/tailscale.state.set"
  grep -qxF -- 'set --hostname=anix --accept-dns=true --accept-routes=false' \
    "$fx/tailscale.state.set"
  [[ $output != *"Tailscale is up"* ]] || { echo "$output"; return 1; }

  # The same repair path under --json keeps stdout to one object, with no
  # human result line mixed in. A fresh state proves the collision is repaired.
  rm -f "$fx/tailscale-json.state" "$fx/tailscale-json.state.set"
  export ANIX_E2E_TAILSCALE_STATE=$fx/tailscale-json.state
  e2e_run_json "$ANIX_CLI" rebuild --json
  [ "$status" -eq 0 ] || { echo "$output"; echo "$stderr" >&2; return 1; }
  jq -e '.ok == true and .host == "anix" and .dry_run == false' <<<"$output" >/dev/null
  [[ $output != *"host Tailscale"* ]] || { echo "$output"; return 1; }
  # The PowerShell stub narrates on stdout like install.ps1. Under --json that
  # stream must land on stderr, so stdout stays one object.
  assert_contains "$stderr" "==> using the staged Tailscale key"
  [[ $stderr != *"Tailscale is up"* ]] || { echo "$stderr"; return 1; }
  assert_file "$fx/tailscale-json.state.set"
  grep -qxF -- 'set --hostname=anix --accept-dns=true --accept-routes=false' \
    "$fx/tailscale-json.state.set"
}

@test "rebuild polls a starting host node before the repair" {
  seed_wslconfig
  printf 'tailscale = true\nrex = false\n' >local/host.toml
  export ANIX_E2E_TAILSCALE=starting
  export ANIX_E2E_TAILSCALE_STATE=$fx/tailscale.state
  export ANIX_E2E_TAILSCALE_COUNTER=$fx/tailscale.starting
  run "$ANIX_CLI" rebuild
  [ "$status" -eq 0 ] || { echo "$output"; return 1; }
  # The first status is Starting; the repair must poll once more and see the
  # collision, otherwise it would skip the rename the old bug missed.
  assert_file "$ANIX_E2E_TAILSCALE_COUNTER"
  [ "$(cat "$ANIX_E2E_TAILSCALE_COUNTER")" = "2" ]
  assert_file "$fx/tailscale.state.set"
  grep -qxF -- 'set --hostname=anix --accept-dns=true --accept-routes=false' \
    "$fx/tailscale.state.set"
  [[ $output != *"Tailscale is up"* ]] || { echo "$output"; return 1; }
}

@test "rebuild --dry-run --update prints the update and the switch" {
  e2e_run_split "$ANIX_CLI" rebuild --dry-run --update
  [ "$status" -eq 0 ]
  [ -z "$output" ] || { echo "stdout was not empty: $output"; return 1; }
  assert_contains "$stderr" "would run nix flake update --flake"
  assert_contains "$stderr" "nixos-rebuild switch"
}

@test "a plain rebuild --dry-run leaves stdout empty" {
  export XDG_STATE_HOME=$BATS_TEST_TMPDIR/state
  e2e_run_split "$ANIX_CLI" rebuild --dry-run
  [ "$status" -eq 0 ]
  [ -z "$output" ] || { echo "stdout was not empty: $output"; return 1; }
  assert_contains "$stderr" "nixos-rebuild switch"
  [[ ! -e "$XDG_STATE_HOME/anix" ]] || { echo "dry run created a state directory"; return 1; }
}

@test "rebuild --host wins over ANIX_HOST" {
  export XDG_STATE_HOME=$BATS_TEST_TMPDIR/state
  e2e_run_split env ANIX_HOST=anix "$ANIX_CLI" rebuild --host amac --dry-run
  [ "$status" -eq 0 ] || { echo "$stderr" >&2; return 1; }
  assert_contains "$stderr" "would rebuild amac"
  # The Linux local plan must not run when the Mac was selected.
  [[ $stderr != *"nixos-rebuild switch"* ]] || { echo "$stderr" >&2; return 1; }
}

@test "an empty ANIX_HOST is ignored by rebuild" {
  export XDG_STATE_HOME=$BATS_TEST_TMPDIR/state
  e2e_run_split env ANIX_HOST= "$ANIX_CLI" rebuild --dry-run
  [ "$status" -eq 0 ] || { echo "$stderr" >&2; return 1; }
  assert_contains "$stderr" "nixos-rebuild switch"
}

@test "an invalid host name is rejected before a rebuild" {
  export XDG_STATE_HOME=$BATS_TEST_TMPDIR/state
  e2e_run_json env ANIX_HOST=1phone "$ANIX_CLI" rebuild --json
  [ "$status" -eq 2 ] || { echo "$output"; return 1; }
  jq -e '.ok == false and .exit_code == 2
    and (.message | contains("invalid host name"))' <<<"$output" >/dev/null

  e2e_run_json "$ANIX_CLI" rebuild --host 1phone --json
  [ "$status" -eq 2 ] || { echo "$output"; return 1; }
  jq -e '.ok == false and .exit_code == 2' <<<"$output" >/dev/null
}

@test "doctor --host reports a mismatch and rejects an invalid name" {
  e2e_run_json "$ANIX_CLI" doctor --host amac --json
  [ "$status" -eq 0 ] || { echo "$output"; return 1; }
  jq -e 'any(.checks[]; .id == "host" and .status == "warn"
    and (.summary | contains("requested amac")))' <<<"$output" >/dev/null

  e2e_run_json env ANIX_HOST=1phone "$ANIX_CLI" doctor --json
  [ "$status" -eq 2 ] || { echo "$output"; return 1; }
  jq -e '.ok == false and .exit_code == 2' <<<"$output" >/dev/null
}

@test "mac --host selects the Mac in a dry run" {
  e2e_run_split "$ANIX_CLI" mac --host amac --dry-run
  [ "$status" -eq 0 ] || { echo "$stderr" >&2; return 1; }
  assert_contains "$stderr" "Mac host amac, user $E2E_USER"

  e2e_run_split "$ANIX_CLI" mac --host 1phone --dry-run
  [ "$status" -eq 2 ] || { echo "$stderr" >&2; return 1; }
  assert_contains "$stderr" "invalid host name"
}

@test "mount-src --dry-run plans without creating the mount point" {
  export ANIX_MOUNT_POINT=$BATS_TEST_TMPDIR/mnt
  e2e_run_split "$ANIX_CLI" mount-src --dry-run
  [ "$status" -eq 0 ] || { echo "$stderr"; return 1; }
  [ -z "$output" ] || { echo "stdout was not empty: $output"; return 1; }
  assert_contains "$stderr" "would mount anix:/ at $ANIX_MOUNT_POINT"
  [[ ! -e "$ANIX_MOUNT_POINT" ]] || { echo "dry run created the mount point"; return 1; }
}

@test "mount-src without --dry-run refuses off macOS" {
  if [[ $(uname -s) == Darwin ]]; then
    skip "mount-src is allowed on macOS"
  fi
  e2e_run_split "$ANIX_CLI" mount-src
  [ "$status" -eq 2 ] || { echo "$stderr"; return 1; }
  [ -z "$output" ] || { echo "stdout was not empty: $output"; return 1; }
  assert_contains "$stderr" "anix mount-src runs on the Mac"
}

@test "a rex dry run leaves stdout empty" {
  printf 'tailscale = true\nrex = true\n' >local/host.toml
  e2e_run_split "$ANIX_CLI" rex repair --dry-run
  [ "$status" -eq 0 ] || { echo "$stderr"; return 1; }
  [ -z "$output" ] || { echo "stdout was not empty: $output"; return 1; }
  assert_contains "$stderr" "would run \`rex skill setup"
}

@test "an interop --fix dry run leaves stdout empty" {
  if ! grep -qi microsoft /proc/version 2>/dev/null; then
    skip "interop is only meaningful on WSL"
  fi
  export ANIX_E2E_ADMIN=False
  e2e_run_split "$ANIX_CLI" interop --fix --dry-run
  [ "$status" -eq 3 ] || { echo "$stderr"; return 1; }
  [ -z "$output" ] || { echo "stdout was not empty: $output"; return 1; }
  assert_contains "$stderr" "would cache one Windows elevation"
}

@test "the dev command groups the gate and CI helpers" {
  e2e_run_split "$ANIX_CLI" dev --help
  [ "$status" -eq 0 ] || { echo "$stderr"; return 1; }
  for sub in check ci logs artifacts build; do
    assert_contains "$output" "$sub"
  done
}

@test "a dev check dry run plans the gate without running it" {
  e2e_run_split "$ANIX_CLI" dev check --fast --dry-run
  [ "$status" -eq 0 ] || { echo "$stderr"; return 1; }
  [ -z "$output" ] || { echo "stdout was not empty: $output"; return 1; }
  assert_contains "$stderr" "would run bash scripts/check.sh --fast"
}

@test "dev build reports a missing xtool" {
  mkdir -p "$BATS_TEST_TMPDIR/empty"
  e2e_run_json env PATH="$BATS_TEST_TMPDIR/empty" "$ANIX_CLI" dev build --json
  [ "$status" -eq 3 ] || { echo "$output"; return 1; }
  jq -e '.ok == false and .command == "dev build" and .error.code == "unavailable"
    and (.error.message | contains("xtool"))' <<<"$output" >/dev/null
}

@test "dev ci reports a missing gh" {
  mkdir -p "$BATS_TEST_TMPDIR/empty"
  e2e_run_json env PATH="$BATS_TEST_TMPDIR/empty" "$ANIX_CLI" dev ci --json
  [ "$status" -eq 3 ] || { echo "$output"; return 1; }
  jq -e '.ok == false and .command == "dev ci" and .error.code == "unavailable"
    and (.error.message | contains("gh"))' <<<"$output" >/dev/null
}

@test "the ios command is device management, not a simulator driver" {
  e2e_run_split "$ANIX_CLI" ios --help
  [ "$status" -eq 0 ] || { echo "$stderr"; return 1; }
  for sub in pair provision bootstrap config status; do
    assert_contains "$output" "$sub"
  done
}

@test "the removed ios simulator subcommands are rejected" {
  for old in doctor devices boot build test run shot stop; do
    e2e_run_split "$ANIX_CLI" ios "$old"
    [ "$status" -eq 2 ] || { echo "anix ios $old exited $status"; return 1; }
  done
}

@test "an ios device command needs the app off iOS" {
  e2e_run_json "$ANIX_CLI" ios pair --host aphone --json
  [ "$status" -eq 3 ] || { echo "$output"; return 1; }
  jq -e '.ok == false and .command == "ios pair" and .error.code == "unavailable"
    and (.error.message | contains("requires the anix iOS app"))
    and .data.host == "aphone"' <<<"$output" >/dev/null
}

@test "an invalid ios host name is a usage error" {
  e2e_run_json "$ANIX_CLI" ios status --host 1phone --json
  [ "$status" -eq 2 ] || { echo "$output"; return 1; }
  jq -e '.ok == false and .command == "ios status" and .error.code == "usage"' <<<"$output" >/dev/null
}

@test "ios config show reports the repository and inventory" {
  e2e_run_json "$ANIX_CLI" ios config show --repo "$(e2e_repo)" --json
  [ "$status" -eq 0 ] || { echo "$output"; return 1; }
  jq -e --arg repo "$(e2e_repo)" '.ok == true and .command == "ios config show"
    and .data.repo == $repo and .data.inventory.exists == false' <<<"$output" >/dev/null

  mkdir -p "$(e2e_repo)/hosts"
  printf 'version = 1\n' >"$(e2e_repo)/hosts/inventory.toml"
  e2e_run_json "$ANIX_CLI" ios config show --repo "$(e2e_repo)" --json
  [ "$status" -eq 0 ] || { echo "$output"; return 1; }
  jq -e '.ok == true and .data.inventory.exists == true
    and .data.hosts == [] and .data.error == null' <<<"$output" >/dev/null
}

@test "ios config validate parses the inventory and rejects a broken one" {
  mkdir -p "$(e2e_repo)/hosts"
  cat >"$(e2e_repo)/hosts/inventory.toml" <<'TOML'
version = 1

[[hosts]]
name = "aphone"
class = "ios"
system = "aarch64-linux"
roles = []
TOML

  e2e_run_json "$ANIX_CLI" ios config validate --host aphone --json
  [ "$status" -eq 0 ] || { echo "$output"; return 1; }
  jq -e '.ok == true and .data.hosts == ["aphone"]' <<<"$output" >/dev/null

  e2e_run_json "$ANIX_CLI" ios config validate --host apad --json
  [ "$status" -eq 2 ] || { echo "$output"; return 1; }
  jq -e '.ok == false and .error.code == "usage"' <<<"$output" >/dev/null

  printf '[[hosts]\n' >"$(e2e_repo)/hosts/inventory.toml"
  e2e_run_json "$ANIX_CLI" ios config validate --json
  [ "$status" -eq 2 ] || { echo "$output"; return 1; }
  jq -e '.ok == false and (.error.message | contains("TOML"))' <<<"$output" >/dev/null
}

@test "ios config validate merges the local layer and rejects the reserved name" {
  mkdir -p "$(e2e_repo)/hosts" "$(e2e_repo)/local"
  cat >"$(e2e_repo)/hosts/inventory.toml" <<'TOML'
version = 1

[[hosts]]
name = "aphone"
class = "ios"
system = "aarch64-linux"
roles = []
TOML
  cat >"$(e2e_repo)/local/inventory.toml" <<'TOML'
version = 1

[[hosts]]
name = "aphone"
class = "ios"
system = "aarch64-linux"
roles = []
tags = ["local"]

[[hosts]]
name = "apad"
class = "ios"
system = "aarch64-linux"
roles = []
TOML

  e2e_run_json "$ANIX_CLI" ios config validate --host apad --json
  [ "$status" -eq 0 ] || { echo "$output"; return 1; }
  jq -e '.ok == true and .data.hosts == ["aphone", "apad"]
    and (.data.layers | length) == 2' <<<"$output" >/dev/null

  cat >"$(e2e_repo)/hosts/inventory.toml" <<'TOML'
version = 1

[[hosts]]
name = "anix"
class = "nixos"
system = "x86_64-linux"
roles = []
TOML
  rm "$(e2e_repo)/local/inventory.toml"
  e2e_run_json "$ANIX_CLI" ios config validate --json
  [ "$status" -eq 2 ] || { echo "$output"; return 1; }
  jq -e '.ok == false and (.error.message | contains("reserved"))' <<<"$output" >/dev/null
}


@test "tables follow a narrow terminal and wrap a long project name" {
  command -v script >/dev/null || skip "script is not available"
  long=project-directory-with-a-name-long-enough-to-overflow-a-sixty-column-terminal
  mkdir -p "$HOME/$long/.git"
  run script -qec "stty cols 60; '$ANIX_CLI' projects --color=never" /dev/null
  [ "$status" -eq 1 ] || { echo "$output"; return 1; }
  printf '%s\n' "$output" | tr -d '\r' >"$BATS_TEST_TMPDIR/table.txt"
  # The name wraps across lines, so match the part before the break.
  grep -q 'project-directory-with-a-name-long-enough-to-overflow-a-' \
    "$BATS_TEST_TMPDIR/table.txt" || {
    echo "the table did not contain the project name" >&2
    cat "$BATS_TEST_TMPDIR/table.txt" >&2
    return 1
  }
  if awk 'length > 60 { found = 1 } END { exit !found }' "$BATS_TEST_TMPDIR/table.txt"; then
    echo "a line exceeded the 60-column terminal:" >&2
    cat "$BATS_TEST_TMPDIR/table.txt" >&2
    return 1
  fi
}

@test "a failed local rebuild keeps stdout to JSON and tails the human log" {
  export ANIX_E2E_NIXOS_REBUILD_FAIL=1
  export XDG_STATE_HOME=$BATS_TEST_TMPDIR/state
  mkdir -p "$XDG_STATE_HOME/anix"
  printf '{"action":"raw-only"}\n' >"$XDG_STATE_HOME/anix/rebuild.log.raw"

  e2e_run_json "$ANIX_CLI" rebuild --json
  [ "$status" -eq 1 ] || { echo "$output"; echo "$stderr" >&2; return 1; }
  jq -e '.ok == false and .exit_code == 1 and .host == "anix"' <<<"$output" >/dev/null
  assert_contains "$stderr" "rebuild failed"
  assert_contains "$stderr" "error: the e2e switch failed"
  assert_contains "$stderr" "full log:"
  [[ $stderr != *"raw-only"* ]] || { echo "$stderr"; return 1; }
  [[ $stderr != *"raw log:"* ]] || { echo "$stderr"; return 1; }
  [[ $output != *"the e2e switch failed"* ]] || { echo "$output"; return 1; }
  log=$XDG_STATE_HOME/anix/rebuild.log
  assert_file "$log"
  grep -q 'error: the e2e switch failed' "$log"

  # -v names the separate raw log without putting it on stdout.
  e2e_run_json "$ANIX_CLI" rebuild --json -v
  [ "$status" -eq 1 ] || { echo "$output"; echo "$stderr" >&2; return 1; }
  assert_contains "$stderr" "raw log:"
  [[ $output != *"raw log:"* ]] || { echo "$output"; return 1; }
}

@test "doctor keeps an ASCII table off a terminal" {
  export LC_ALL=C TERM=dumb
  e2e_run_split "$ANIX_CLI" doctor --color=never
  [ "$status" -eq 0 ] || { echo "$stderr" >&2; return 1; }
  assert_contains "$output" "anix doctor"
  if printf '%s\n' "$output" | LC_ALL=C grep -q '[^[:print:][:space:]]'; then
    echo "doctor printed non-ASCII bytes" >&2
    printf '%s\n' "$output" >&2
    return 1
  fi
}

@test "-q keeps status results instead of hiding them" {
  # A disabled host is still a status result. Quiet trims narration, not what
  # the command was asked to report, so -q and -qq match the full run.
  e2e_run_split "$ANIX_CLI" tailscale status
  [ "$status" -eq 0 ] || { echo "$stderr" >&2; return 1; }
  plain=$output
  assert_contains "$plain" "host Tailscale: disabled in local/host.toml"

  e2e_run_split "$ANIX_CLI" tailscale status -q
  [ "$status" -eq 0 ] || { echo "$stderr" >&2; return 1; }
  [ "$output" = "$plain" ] || { echo "tailscale status -q changed the result"; return 1; }

  e2e_run_split "$ANIX_CLI" tailscale status -qq
  [ "$status" -eq 0 ] || { echo "$stderr" >&2; return 1; }
  [ "$output" = "$plain" ] || { echo "tailscale status -qq changed the result"; return 1; }
}

@test "-q keeps a healthy status table" {
  printf 'tailscale = true\nrex = false\n' >local/host.toml
  e2e_run_split "$ANIX_CLI" tailscale status
  [ "$status" -eq 0 ] || { echo "$stderr" >&2; return 1; }
  plain=$output
  assert_contains "$plain" "anix.tailnet.ts.net"

  e2e_run_split "$ANIX_CLI" tailscale status -q
  [ "$status" -eq 0 ] || { echo "$stderr" >&2; return 1; }
  [ "$output" = "$plain" ] || { echo "tailscale status -q changed the table"; return 1; }
}

@test "doctor -q still prints the report" {
  e2e_run_split "$ANIX_CLI" doctor -q
  [ "$status" -eq 0 ] || { echo "$stderr" >&2; return 1; }
  assert_contains "$output" "anix doctor"
  assert_contains "$output" "check"
}

@test "-q keeps a healthy and a disabled rex result" {
  e2e_run_split "$ANIX_CLI" rex status -q
  [ "$status" -eq 0 ] || { echo "$stderr" >&2; return 1; }
  assert_contains "$output" "Rex: disabled in local/host.toml"

  printf 'tailscale = true\nrex = true\n' >local/host.toml
  export ANIX_REX_BIN=$ANIX_E2E_STUBS/rex
  e2e_run_split "$ANIX_CLI" rex status -q
  [ "$status" -eq 0 ] || { echo "$stderr" >&2; return 1; }
  assert_contains "$output" "healthy"
  assert_contains "$output" "rex-anix.tailnet.ts.net"
}

@test "rex doctor -q still prints the check report" {
  printf 'tailscale = true\nrex = true\n' >local/host.toml
  export ANIX_REX_BIN=$ANIX_E2E_STUBS/rex
  export ANIX_E2E_TAILSCALE=running
  e2e_run_split "$ANIX_CLI" rex doctor -q
  # The stubbed service check reports no state, so doctor exits 3 even when
  # every other check is healthy; the report must still be on stdout.
  [ "$status" -eq 3 ] || { echo "$stderr" >&2; return 1; }
  assert_contains "$output" "rex binary: found"
  assert_contains "$output" "builtin tsnet: healthy"
  assert_contains "$output" "host Tailscale: running"
}

@test "rex hosts -q keeps the host list" {
  printf 'tailscale = true\nrex = true\n' >local/host.toml
  rex_hosts_stub
  export ANIX_REX_BIN=$BATS_TEST_TMPDIR/bin/rex
  e2e_run_split "$ANIX_CLI" rex hosts -q
  [ "$status" -eq 0 ] || { echo "$stderr" >&2; return 1; }
  assert_contains "$output" "amac"
  assert_contains "$output" "https://amac.tailnet.ts.net"
}

@test "rex hosts check -q keeps the check report" {
  printf 'tailscale = true\nrex = true\n' >local/host.toml
  export ANIX_E2E_TAILSCALE=running
  rex_hosts_stub
  export ANIX_REX_BIN=$BATS_TEST_TMPDIR/bin/rex
  e2e_run_split "$ANIX_CLI" rex hosts check -q
  [ "$status" -eq 0 ] || { echo "$stderr" >&2; return 1; }
  assert_contains "$output" "amac"
  assert_contains "$output" "reachable"
}

@test "rex endpoint -q keeps the endpoint URL" {
  printf 'tailscale = true\nrex = true\n' >local/host.toml
  export ANIX_REX_BIN=$ANIX_E2E_STUBS/rex
  e2e_run_split "$ANIX_CLI" rex endpoint -q
  [ "$status" -eq 0 ] || { echo "$stderr" >&2; return 1; }
  assert_contains "$output" "Rex endpoint: https://rex-anix.tailnet.ts.net"
}

@test "NO_COLOR overrides CLICOLOR_FORCE" {
  export CLICOLOR_FORCE=1
  e2e_run_split "$ANIX_CLI" doctor
  [ "$status" -eq 0 ] || { echo "$stderr" >&2; return 1; }
  [[ $output == *$'\033['* ]] || { echo "CLICOLOR_FORCE did not add color"; return 1; }

  export NO_COLOR=1
  e2e_run_split "$ANIX_CLI" doctor
  [ "$status" -eq 0 ] || { echo "$stderr" >&2; return 1; }
  [[ $output != *$'\033['* ]] || { echo "NO_COLOR did not beat CLICOLOR_FORCE"; return 1; }
}

@test "--color=always styles a pipe and --color=never does not" {
  e2e_run_split "$ANIX_CLI" doctor --color=always
  [ "$status" -eq 0 ] || { echo "$stderr" >&2; return 1; }
  [[ $output == *$'\033['* ]] || {
    echo "--color=always printed no escapes off a tty"
    return 1
  }

  e2e_run_split "$ANIX_CLI" doctor --color=never
  [ "$status" -eq 0 ] || { echo "$stderr" >&2; return 1; }
  [[ $output != *$'\033['* ]] || {
    echo "--color=never printed escapes"
    return 1
  }
}

@test "rebuild --dry-run -q keeps the plan" {
  export XDG_STATE_HOME=$BATS_TEST_TMPDIR/state
  e2e_run_split "$ANIX_CLI" rebuild --dry-run -q
  [ "$status" -eq 0 ] || { echo "$stderr" >&2; return 1; }
  [ -z "$output" ] || { echo "stdout was not empty: $output"; return 1; }
  assert_contains "$stderr" "would run"
  assert_contains "$stderr" "nixos-rebuild switch"
}

@test "install --dry-run -q keeps the plan" {
  rm -rf local
  e2e_run_split "$ANIX_CLI" install --dry-run --yes -q
  [ "$status" -eq 0 ] || { echo "$stderr" >&2; return 1; }
  [ -z "$output" ] || { echo "stdout was not empty: $output"; return 1; }
  assert_contains "$stderr" "would write"
  assert_contains "$stderr" "tailscale = true, rex = true"
}

@test "rea status --json reports every check" {
  local home=$BATS_TEST_TMPDIR/rea-status
  mkdir -p "$home" "$BATS_TEST_TMPDIR/empty-bin"
  e2e_run_json env HOME="$home" XDG_CONFIG_HOME="$home/.config" \
    XDG_DATA_HOME="$home/.local/share" PATH="$BATS_TEST_TMPDIR/empty-bin" \
    "$ANIX_CLI" rea status --json
  [ "$status" -eq 3 ] || { echo "$output"; return 1; }
  jq -e '.ok == false and .exit_code == 3' <<<"$output" >/dev/null
  jq -e '[.checks[].id] == ["rea", "hcli", "opencode", "skill", "kuna", "ghidra", "native-core", "android", "capture", "firmware", "runtime", "ida"]' \
    <<<"$output" >/dev/null
  jq -e '[.checks[] | select(.status != "action")] | length == 0' <<<"$output" >/dev/null
  jq -e '.checks[] | select(.id == "skill") | .fix | contains("anix rebuild")' \
    <<<"$output" >/dev/null
}

@test "rea status reports real skill files and rejects a linked skill directory" {
  local home=$BATS_TEST_TMPDIR/rea-skill
  local skill=$home/.config/opencode/skills/reverse-engineer-anything
  mkdir -p "$BATS_TEST_TMPDIR/empty-bin" "$skill/references"
  printf '{"mcp":{"servers":{"rea":{"type":"local"}}}}\n' \
    >"$home/.config/opencode/opencode.json"
  for file in SKILL.md \
    references/connection-and-recovery.md references/native-and-artifacts.md \
    references/javascript-applications.md references/android-applications.md \
    references/runtime-observation.md references/evidence-workflows.md \
    references/environments.md references/desktop-build.md; do
    printf 'test\n' >"$skill/$file"
  done
  e2e_run_json env HOME="$home" XDG_CONFIG_HOME="$home/.config" \
    XDG_DATA_HOME="$home/.local/share" PATH="$BATS_TEST_TMPDIR/empty-bin" \
    "$ANIX_CLI" rea status --json
  [ "$status" -eq 3 ] || { echo "$output"; return 1; }
  jq -e '.checks[] | select(.id == "opencode") | .status == "ok"' <<<"$output" >/dev/null
  jq -e '.checks[] | select(.id == "skill") | .status == "ok"' <<<"$output" >/dev/null

  rm -rf "$skill"
  ln -s "$home" "$skill"
  e2e_run_json env HOME="$home" XDG_CONFIG_HOME="$home/.config" \
    XDG_DATA_HOME="$home/.local/share" PATH="$BATS_TEST_TMPDIR/empty-bin" \
    "$ANIX_CLI" rea status --json
  [ "$status" -eq 3 ] || { echo "$output"; return 1; }
  jq -e '.checks[] | select(.id == "skill") | .status == "action" and (.summary | contains("symbolic link"))' \
    <<<"$output" >/dev/null
}

@test "rea setup --dry-run plans IDA plugin setup without writing" {
  local home=$BATS_TEST_TMPDIR/rea-setup
  local installer=$BATS_TEST_TMPDIR/ida-free.tar.gz
  mkdir -p "$home"
  : >"$installer"
  e2e_run_split env HOME="$home" XDG_CONFIG_HOME="$home/.config" \
    XDG_DATA_HOME="$home/.local/share" "$ANIX_CLI" rea setup --dry-run
  [ "$status" -eq 0 ] || { echo "$stderr" >&2; return 1; }
  assert_contains "$stderr" "would download the IDA Free installer with hcli"
  assert_contains "$stderr" "ida-free:latest:"
  assert_contains "$stderr" "would install IDA Free under"
  assert_contains "$stderr" "would download and verify"
  assert_contains "$stderr" "would write $home/.local/share/anix/rea/ida-mcp.json"
  [[ ! -e $home/.local/share/anix ]] || { echo "dry run wrote data files"; return 1; }
  [[ ! -e $home/.idapro ]] || { echo "dry run wrote the plugin directory"; return 1; }

  e2e_run_split env HOME="$home" XDG_CONFIG_HOME="$home/.config" \
    XDG_DATA_HOME="$home/.local/share" "$ANIX_CLI" rea setup --dry-run \
    --ida-installer "$installer"
  [ "$status" -eq 0 ] || { echo "$stderr" >&2; return 1; }
  assert_contains "$stderr" "would install IDA Free from"
}

@test "rea setup requires an existing local installer and rejects JSON" {
  local home=$BATS_TEST_TMPDIR/rea-license
  mkdir -p "$home"
  e2e_run_split env HOME="$home" XDG_CONFIG_HOME="$home/.config" \
    XDG_DATA_HOME="$home/.local/share" "$ANIX_CLI" rea setup \
    --ida-installer "$BATS_TEST_TMPDIR/missing.zip"
  [ "$status" -eq 1 ] || { echo "$stderr" >&2; return 1; }
  assert_contains "$stderr" "IDA Free installer not found"
  [[ ! -e $home/.local/share/anix ]] || { echo "refused setup wrote data files"; return 1; }

  e2e_run_json "$ANIX_CLI" rea setup --dry-run --json
  [ "$status" -eq 2 ] || { echo "$output"; return 1; }
  jq -e '.ok == false and (.error | contains("rea status"))' <<<"$output" >/dev/null
}

@test "rea setup guides hcli login when hcli is not authenticated" {
  local home=$BATS_TEST_TMPDIR/rea-hcli-login
  local bin=$BATS_TEST_TMPDIR/rea-hcli-bin
  mkdir -p "$home" "$bin"
  cat >"$bin/hcli" <<'SH'
#!/bin/sh
printf 'You are not logged in. Use hcli login.\n'
exit 1
SH
  chmod +x "$bin/hcli"
  e2e_run_split env HOME="$home" XDG_CONFIG_HOME="$home/.config" \
    XDG_DATA_HOME="$home/.local/share" PATH="$bin:/usr/bin:/bin" \
    "$ANIX_CLI" rea setup
  [ "$status" -eq 1 ] || { echo "$stderr" >&2; return 1; }
  assert_contains "$stderr" "anix rea key"
  assert_contains "$stderr" "hcli login"
  assert_contains "$stderr" "HCLI_API_KEY"
  [[ ! -e $home/.local/share/anix/rea/ida-free ]] || { echo "failed setup wrote IDA Free"; return 1; }
  [[ ! -e $home/.local/share/anix/rea/ida-mcp.json ]] || { echo "failed setup wrote registration"; return 1; }
}

@test "rea key --dry-run plans the prompt, stored key, and host switch" {
  e2e_run_split "$ANIX_CLI" rea key --dry-run
  [ "$status" -eq 0 ] || { echo "$stderr" >&2; return 1; }
  assert_contains "$stderr" "would prompt for an HCLI API key and store it as hcli-api-key"
  assert_contains "$stderr" "nixos-rebuild switch"
  [[ ! -e "$ANIX_E2E_SYSTEM/switch.ok" ]] || { echo "dry run applied a switch"; return 1; }
}

@test "rea key prompts for and rotates hcli-api-key, then applies the switch" {
  e2e_set_secret '["hcli-api-key"]' "hrp-old-key-123456"
  local key=hrp-e2e-key-1234567890
  run bash -c 'printf "%s\n" "$1" | "$2" rea key' _ "$key" "$ANIX_CLI"
  [ "$status" -eq 0 ] || { echo "$output"; return 1; }
  value=$(SOPS_AGE_KEY_FILE="$HOME/.config/sops/age/keys.txt" \
    sops decrypt --extract '["hcli-api-key"]' local/secrets/secrets.yaml)
  [ "$value" = "$key" ]
  assert_contains "$output" "hcli-api-key: stored"
  assert_contains "$output" "stored hcli-api-key and applied the switch"
  assert_file "$ANIX_E2E_SYSTEM/switch.ok"
  [[ $output != *"$key"* ]] || { echo "$output"; return 1; }
}

@test "rea key --yes refuses to store without a prompt" {
  local before
  before=$(sha256sum local/secrets/secrets.yaml)
  run "$ANIX_CLI" rea key --yes
  [ "$status" -eq 1 ] || { echo "$output"; return 1; }
  assert_contains "$output" "without --yes"
  [ "$(sha256sum local/secrets/secrets.yaml)" = "$before" ]
  [[ ! -e "$ANIX_E2E_SYSTEM/switch.ok" ]] || { echo "refused key applied a switch"; return 1; }
}

@test "rea key rejects an invalid key without rewriting the secrets file" {
  local before
  before=$(sha256sum local/secrets/secrets.yaml)
  for bad in "tskey-1234567890" "hrp-has space-123456" ""; do
    run bash -c 'printf "%s\n" "$1" | "$2" rea key' _ "$bad" "$ANIX_CLI"
    [ "$status" -eq 1 ] || { echo "accepted invalid key: $bad"; return 1; }
    assert_contains "$output" "HCLI API key"
    [ "$(sha256sum local/secrets/secrets.yaml)" = "$before" ]
    if [[ -n $bad ]]; then
      [[ $output != *"$bad"* ]] || { echo "error echoed the key"; return 1; }
    fi
  done
  [[ ! -e "$ANIX_E2E_SYSTEM/switch.ok" ]] || { echo "invalid key applied a switch"; return 1; }
}

@test "rea key refuses a missing or zero-byte secrets file" {
  local key=hrp-e2e-key-1234567890
  rm -f local/secrets/secrets.yaml
  run bash -c 'printf "%s\n" "$1" | "$2" rea key' _ "$key" "$ANIX_CLI"
  [ "$status" -eq 1 ] || { echo "$output"; return 1; }
  assert_contains "$output" "anix install"
  [[ ! -e local/secrets/secrets.yaml ]] || { echo "created a partial secrets file"; return 1; }
  [[ ! -e "$ANIX_E2E_SYSTEM/switch.ok" ]] || { echo "missing secrets applied a switch"; return 1; }

  mkdir -p local/secrets
  : >local/secrets/secrets.yaml
  run bash -c 'printf "%s\n" "$1" | "$2" rea key' _ "$key" "$ANIX_CLI"
  [ "$status" -eq 1 ] || { echo "$output"; return 1; }
  assert_contains "$output" "anix install"
  [ ! -s local/secrets/secrets.yaml ]
  [[ ! -e "$ANIX_E2E_SYSTEM/switch.ok" ]] || { echo "empty secrets applied a switch"; return 1; }
}

@test "apify key --dry-run plans the prompt, stored key, and host switch" {
  e2e_run_split "$ANIX_CLI" apify key --dry-run
  [ "$status" -eq 0 ] || { echo "$stderr" >&2; return 1; }
  assert_contains "$stderr" "would prompt for an Apify API token and store it as apify-api-key"
  assert_contains "$stderr" "nixos-rebuild switch"
  [[ ! -e "$ANIX_E2E_SYSTEM/switch.ok" ]] || { echo "dry run applied a switch"; return 1; }
}

@test "apify key prompts for and rotates apify-api-key, then applies the switch" {
  e2e_set_secret '["apify-api-key"]' "apify_api_old_token_123456"
  local token=apify_api_e2e_token_1234567890
  run bash -c 'printf "%s\n" "$1" | "$2" apify key' _ "$token" "$ANIX_CLI"
  [ "$status" -eq 0 ] || { echo "$output"; return 1; }
  value=$(SOPS_AGE_KEY_FILE="$HOME/.config/sops/age/keys.txt" \
    sops decrypt --extract '["apify-api-key"]' local/secrets/secrets.yaml)
  [ "$value" = "$token" ]
  assert_contains "$output" "apify-api-key: stored"
  assert_contains "$output" "stored apify-api-key and applied the switch"
  assert_file "$ANIX_E2E_SYSTEM/switch.ok"
  [[ $output != *"$token"* ]] || { echo "$output"; return 1; }
}

@test "apify key --yes refuses to store without a prompt" {
  local before
  before=$(sha256sum local/secrets/secrets.yaml)
  run "$ANIX_CLI" apify key --yes
  [ "$status" -eq 1 ] || { echo "$output"; return 1; }
  assert_contains "$output" "without --yes"
  [ "$(sha256sum local/secrets/secrets.yaml)" = "$before" ]
  [[ ! -e "$ANIX_E2E_SYSTEM/switch.ok" ]] || { echo "refused key applied a switch"; return 1; }
}

@test "apify key rejects an invalid token without rewriting the secrets file" {
  local before
  before=$(sha256sum local/secrets/secrets.yaml)
  for bad in "hrp-1234567890" "apify_api_has space-123456" ""; do
    run bash -c 'printf "%s\n" "$1" | "$2" apify key' _ "$bad" "$ANIX_CLI"
    [ "$status" -eq 1 ] || { echo "accepted invalid token: $bad"; return 1; }
    assert_contains "$output" "Apify API token"
    [ "$(sha256sum local/secrets/secrets.yaml)" = "$before" ]
    if [[ -n $bad ]]; then
      [[ $output != *"$bad"* ]] || { echo "error echoed the token"; return 1; }
    fi
  done
  [[ ! -e "$ANIX_E2E_SYSTEM/switch.ok" ]] || { echo "invalid token applied a switch"; return 1; }
}

@test "apify key refuses a missing or zero-byte secrets file" {
  local token=apify_api_e2e_token_1234567890
  rm -f local/secrets/secrets.yaml
  run bash -c 'printf "%s\n" "$1" | "$2" apify key' _ "$token" "$ANIX_CLI"
  [ "$status" -eq 1 ] || { echo "$output"; return 1; }
  assert_contains "$output" "anix install"
  [[ ! -e local/secrets/secrets.yaml ]] || { echo "created a partial secrets file"; return 1; }
  [[ ! -e "$ANIX_E2E_SYSTEM/switch.ok" ]] || { echo "missing secrets applied a switch"; return 1; }

  mkdir -p local/secrets
  : >local/secrets/secrets.yaml
  run bash -c 'printf "%s\n" "$1" | "$2" apify key' _ "$token" "$ANIX_CLI"
  [ "$status" -eq 1 ] || { echo "$output"; return 1; }
  assert_contains "$output" "anix install"
  [ ! -s local/secrets/secrets.yaml ]
  [[ ! -e "$ANIX_E2E_SYSTEM/switch.ok" ]] || { echo "empty secrets applied a switch"; return 1; }
}

@test "rea setup passes an explicit HCLI_API_KEY to hcli instead of the sops key" {
  local bin=$BATS_TEST_TMPDIR/rea-hcli-env-bin
  local log=$BATS_TEST_TMPDIR/rea-hcli-env-log
  local sops_key=hrp-sops-key-123456
  local env_key=hrp-explicit-env-key-123456
  e2e_set_secret '["hcli-api-key"]' "$sops_key"
  hcli_probe_stub "$bin" "$log"
  e2e_run_split env HOME="$HOME" XDG_DATA_HOME="$BATS_TEST_TMPDIR/rea-env-data" \
    PATH="$bin:$PATH" ANIX_E2E_HCLI_LOG="$log" HCLI_API_KEY="$env_key" \
    "$ANIX_CLI" rea setup
  [ "$status" -eq 1 ] || { echo "$stderr" >&2; return 1; }
  assert_contains "$stderr" "unsupported IDA Free installer type"
  assert_file "$log.argv"
  [ "$(cat "$log.key")" = "$env_key" ]
  ! grep -Fq -- "$env_key" "$log.argv"
  ! grep -Fq -- "$sops_key" "$log.argv"
}

@test "rea setup passes the stored sops key to hcli without argv" {
  local bin=$BATS_TEST_TMPDIR/rea-hcli-sops-bin
  local log=$BATS_TEST_TMPDIR/rea-hcli-sops-log
  local key=hrp-sops-only-key-123456
  e2e_set_secret '["hcli-api-key"]' "$key"
  hcli_probe_stub "$bin" "$log"
  e2e_run_split env -u HCLI_API_KEY HOME="$HOME" \
    XDG_DATA_HOME="$BATS_TEST_TMPDIR/rea-sops-data" \
    PATH="$bin:$PATH" ANIX_E2E_HCLI_LOG="$log" \
    "$ANIX_CLI" rea setup
  [ "$status" -eq 1 ] || { echo "$stderr" >&2; return 1; }
  assert_contains "$stderr" "unsupported IDA Free installer type"
  assert_file "$log.argv"
  [ "$(cat "$log.key")" = "$key" ]
  ! grep -Fq -- "$key" "$log.argv"
}
