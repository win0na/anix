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
  assert_contains "$output" "host Tailscale is up as anix"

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
  assert_contains "$stderr" "==> Tailscale is up as apc"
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
  assert_contains "$output" "host Tailscale is up as anix"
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

@test "an ios dry run prints the plan on stderr" {
  mkdir -p "$BATS_TEST_TMPDIR/ios-proj/Sources/App"
  touch "$BATS_TEST_TMPDIR/ios-proj/project.yml"
  cd "$BATS_TEST_TMPDIR/ios-proj/Sources/App"
  e2e_run_split "$ANIX_CLI" ios build --dry-run
  [ "$status" -eq 0 ] || { echo "$stderr"; return 1; }
  [ -z "$output" ] || { echo "stdout was not empty: $output"; return 1; }
  assert_contains "$stderr" "would run simbox dev build"
  assert_contains "$stderr" "$BATS_TEST_TMPDIR/ios-proj"
}

@test "an ios setup plans without an ios project" {
  cd "$BATS_TEST_TMPDIR"
  e2e_run_split "$ANIX_CLI" ios setup --dry-run
  [ "$status" -eq 0 ] || { echo "$stderr"; return 1; }
  assert_contains "$stderr" "would run simbox engine install --backend x86sim"
  assert_contains "$stderr" "would run simbox dev setup all"
}

@test "an ios build passes the project and the device to simbox" {
  export ANIX_E2E_SIMBOX_LOG=$BATS_TEST_TMPDIR/simbox.log
  mkdir -p "$BATS_TEST_TMPDIR/ios-proj"
  touch "$BATS_TEST_TMPDIR/ios-proj/project.yml"
  e2e_run_split "$ANIX_CLI" ios --project "$BATS_TEST_TMPDIR/ios-proj" build \
    --device ipad-pro-m5 --release --timeout 600
  [ "$status" -eq 0 ] || { echo "$stderr"; return 1; }
  assert_file "$ANIX_E2E_SIMBOX_LOG"
  grep -q "dev build $BATS_TEST_TMPDIR/ios-proj --device ipad-pro-m5 --release --timeout 600" \
    "$ANIX_E2E_SIMBOX_LOG" || { cat "$ANIX_E2E_SIMBOX_LOG"; return 1; }
}

@test "a failed ios build exits one and keeps diagnostics off stdout" {
  export ANIX_E2E_SIMBOX_LOG=$BATS_TEST_TMPDIR/simbox.log
  export ANIX_E2E_SIMBOX_FAIL=1
  mkdir -p "$BATS_TEST_TMPDIR/ios-proj"
  touch "$BATS_TEST_TMPDIR/ios-proj/project.yml"
  e2e_run_split "$ANIX_CLI" ios --project "$BATS_TEST_TMPDIR/ios-proj" build
  [ "$status" -eq 1 ] || { echo "$stderr"; return 1; }
  assert_contains "$stderr" "error: the e2e simbox failed"
  [ -z "$output" ] || { echo "stdout was not empty: $output"; return 1; }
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
  assert_contains "$stderr" "hcli login"
  assert_contains "$stderr" "HCLI_API_KEY"
  [[ ! -e $home/.local/share/anix/rea/ida-free ]] || { echo "failed setup wrote IDA Free"; return 1; }
  [[ ! -e $home/.local/share/anix/rea/ida-mcp.json ]] || { echo "failed setup wrote registration"; return 1; }
}
