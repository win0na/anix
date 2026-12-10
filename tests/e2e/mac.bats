#!/usr/bin/env bats
# shellcheck disable=SC2030,SC2031  # bats runs each @test in its own subshell
bats_require_minimum_version 1.5.0

setup() {
  load lib
  e2e_setup
  state=$ANIX_E2E_MAC_SYSTEM/anix-e2e
  export ANIX_E2E_PROFILE_ROOT=$fx/mac-root
}

teardown() {
  cd /
}

# fx comes from e2e_setup in lib.bash.
# shellcheck disable=SC2154
mac() {
  "$ANIX_CLI" mac --no-first-switch "$@"
}

@test "filevault off is skipped and the prep still runs" {
  export ANIX_E2E_FILEVAULT=off
  run mac --yes
  [ "$status" -eq 0 ] || { echo "$output"; return 1; }
  assert_contains "$output" "FileVault is already off"
  [[ ! -e $state/fdesetup.log ]]
  assert_file "$state/pmset.log"
  assert_file "$state/launchctl.log"
}

@test "--yes disables FileVault by default" {
  export ANIX_E2E_FILEVAULT=on
  run mac --yes
  [ "$status" -eq 0 ] || { echo "$output"; return 1; }
  assert_file "$state/diskutil.log"
  grep -q -- '-user 00000000-0000-0000-0000-000000000000' "$state/diskutil.log"
  assert_contains "$output" "FileVault decryption finished"
  [ "$(cat "$state/filevault")" = off ]
}

@test "--keep-filevault leaves FileVault on" {
  export ANIX_E2E_FILEVAULT=on
  run mac --yes --keep-filevault
  [ "$status" -eq 0 ] || { echo "$output"; return 1; }
  assert_contains "$output" "FileVault stays on"
  [[ ! -e $state/diskutil.log ]]
}

@test "a rerun while decrypting skips consent" {
  export ANIX_E2E_FILEVAULT=decrypting
  run mac --yes
  [ "$status" -eq 0 ] || { echo "$output"; return 1; }
  assert_contains "$output" "decryption is already running"
  [[ ! -e $state/fdesetup.log ]]
  [ "$(cat "$state/filevault")" = off ]
}

@test "an empty mac-login-password dies with the sops setter" {
  e2e_set_secret '["mac-login-password"]' ''
  run mac --yes
  [ "$status" -ne 0 ]
  assert_contains "$output" "mac-login-password is empty"
  assert_contains "$output" "sops set --value-stdin local/secrets/secrets.yaml"
}

@test "an empty secret prompts without --yes and stores the password" {
  e2e_set_secret '["mac-login-password"]' ''
  run bash -c 'printf "%s\n" macpass | "$1" mac --no-first-switch' _ "$ANIX_CLI"
  [ "$status" -eq 0 ] || { echo "$output"; return 1; }
  assert_contains "$output" "Storing mac-login-password in sops"
  [ "$(SOPS_AGE_KEY_FILE="$HOME/.config/sops/age/keys.txt" \
    sops decrypt --extract '["mac-login-password"]' "$fx/repo/local/secrets/secrets.yaml")" = macpass ]
}

@test "console uid 0 reboots only after verified auto-login" {
  export ANIX_E2E_CONSOLE_UID=0
  export ANIX_E2E_CONSOLE_UID_AFTER_REBOOT=$ANIX_E2E_MAC_UID
  run mac --yes
  [ "$status" -eq 0 ] || { echo "$output"; return 1; }
  assert_contains "$output" "auto-login verified"
  assert_file "$state/key-before-reboot"
  assert_file "$state/rebooted"
}

@test "a failed auto-login check does not reboot" {
  export ANIX_E2E_CONSOLE_UID=0
  export ANIX_E2E_SECURE_TOKEN=disabled
  run mac --yes
  [ "$status" -ne 0 ]
  assert_contains "$output" "auto-login verification failed"
  assert_contains "$output" "Do not reboot"
  [[ ! -e $state/shutdown.log ]]
}

@test "another console user is a stop" {
  export ANIX_E2E_CONSOLE_UID=4242
  run mac --yes
  [ "$status" -ne 0 ]
  assert_contains "$output" "is logged in at the console"
  [[ ! -e $state/shutdown.log ]]
}

@test "pmset disablesleep failure warns and continues" {
  export ANIX_E2E_PMSET_NO_DISABLESLEEP=1
  run mac --yes
  [ "$status" -eq 0 ] || { echo "$output"; return 1; }
  assert_contains "$output" "pmset rejected disablesleep"
  grep -q 'sleep 0' "$state/pmset.log"
  grep -q 'womp 0 autorestart 0' "$state/pmset.log"
  ! grep -Eq 'womp 1|autorestart 1' "$state/pmset.log"
}

@test "a refused SSH password points at the sops secret" {
  export ANIX_E2E_SSH_AUTH_FAIL=1
  run mac --yes
  [ "$status" -ne 0 ]
  assert_contains "$output" "mac-login-password was refused"
  assert_contains "$output" "sops set --value-stdin local/secrets/secrets.yaml"
  assert_contains "$output" 'SOPS_AGE_KEY_FILE="$HOME/.config/sops/age/keys.txt"'
  [[ $output != *"Remote Login"* ]]
}

@test "screen sharing is on before the Command Line Tools check" {
  export ANIX_E2E_NO_CLT=1 ANIX_E2E_SOFTWAREUPDATE_FAIL=1
  run mac --yes
  [ "$status" -ne 0 ]
  assert_contains "$output" "Command Line Tools are missing"
  assert_contains "$output" "Connect through Screen Sharing"
  assert_file "$state/launchctl.log"
  assert_file "$state/pmset.log"
  [[ ${output%%Command Line Tools are missing*} == *"Screen Sharing is reachable"* ]]
}

@test "--yes installs missing Command Line Tools headlessly" {
  export ANIX_E2E_NO_CLT=1
  run mac --yes
  [ "$status" -eq 0 ] || { echo "$output"; return 1; }
  assert_contains "$output" "the Command Line Tools are installed"
  assert_file "$state/clt-installed"
}

@test "a re-run preserves the Mac host flags and enrolment state" {
  # Different values in the source checkout prove the Mac's own snapshot is
  # restored after the copy. The copy's exclusion of these files is covered by
  # the existing-checkout-without-host.toml test below.
  printf 'tailscale = true\nrex = false\n' >local/host.toml
  printf '{"version":1,"hostname":"source-rex"}\n' >local/rex-enrol.json
  mkdir -p "$ANIX_E2E_MAC_HOME/.config/anix/local" \
    "$ANIX_E2E_PROFILE_ROOT/etc/profiles/per-user/$E2E_USER/bin"
  printf 'tailscale = false\nrex = true\n' >"$ANIX_E2E_MAC_HOME/.config/anix/local/host.toml"
  printf '{"version":1,"hostname":"rex-amac","attempts":2}\n' \
    >"$ANIX_E2E_MAC_HOME/.config/anix/local/rex-enrol.json"
  cat >"$ANIX_E2E_PROFILE_ROOT/etc/profiles/per-user/$E2E_USER/bin/anix" <<'EOF'
#!/bin/sh
printf '%s\n' "$*" >>"$ANIX_E2E_MAC_HOME/anix-calls.log"
exit 0
EOF
  chmod +x "$ANIX_E2E_PROFILE_ROOT/etc/profiles/per-user/$E2E_USER/bin/anix"
  mkdir -p "$ANIX_E2E_MAC_SYSTEM/etc/ssh"
  rm -f "$ANIX_E2E_MAC_SYSTEM/etc/ssh/ssh_host_ed25519_key" \
    "$ANIX_E2E_MAC_SYSTEM/etc/ssh/ssh_host_ed25519_key.pub"
  ssh-keygen -q -t ed25519 -N '' -f "$ANIX_E2E_MAC_SYSTEM/etc/ssh/ssh_host_ed25519_key"
  run "$ANIX_CLI" mac --yes
  [ "$status" -eq 0 ] || { echo "$output"; return 1; }
  assert_contains "$output" "Mac host flags preserved"
  assert_contains "$output" "Mac Rex enrolment state preserved"
  [ "$(cat "$ANIX_E2E_MAC_HOME/.config/anix/local/host.toml")" = $'tailscale = false\nrex = true' ]
  [ "$(cat "$ANIX_E2E_MAC_HOME/.config/anix/local/rex-enrol.json")" = '{"version":1,"hostname":"rex-amac","attempts":2}' ]
  grep -q '^rex repair --login$' "$ANIX_E2E_MAC_HOME/anix-calls.log"
}

@test "an external symlinked Mac host.toml survives as a symlink" {
  mkdir -p "$ANIX_E2E_MAC_HOME/.config/anix/local" \
    "$ANIX_E2E_MAC_HOME/dotfiles"
  printf 'tailscale = false\nrex = true\n' \
    >"$ANIX_E2E_MAC_HOME/dotfiles/host.toml"
  ln -s "$ANIX_E2E_MAC_HOME/dotfiles/host.toml" \
    "$ANIX_E2E_MAC_HOME/.config/anix/local/host.toml"
  run mac --yes
  [ "$status" -eq 0 ] || { echo "$output"; return 1; }
  [ -L "$ANIX_E2E_MAC_HOME/.config/anix/local/host.toml" ]
  [ "$(readlink "$ANIX_E2E_MAC_HOME/.config/anix/local/host.toml")" = \
    "$ANIX_E2E_MAC_HOME/dotfiles/host.toml" ]
  [ "$(cat "$ANIX_E2E_MAC_HOME/.config/anix/local/host.toml")" = \
    $'tailscale = false\nrex = true' ]
}

@test "a symlink into the old checkout becomes a regular host.toml" {
  mkdir -p "$ANIX_E2E_MAC_HOME/.config/anix/local"
  printf 'tailscale = false\nrex = true\n' \
    >"$ANIX_E2E_MAC_HOME/.config/anix/local/host.local"
  ln -s host.local "$ANIX_E2E_MAC_HOME/.config/anix/local/host.toml"
  run mac --yes
  [ "$status" -eq 0 ] || { echo "$output"; return 1; }
  [ ! -L "$ANIX_E2E_MAC_HOME/.config/anix/local/host.toml" ]
  [ "$(cat "$ANIX_E2E_MAC_HOME/.config/anix/local/host.toml")" = \
    $'tailscale = false\nrex = true' ]
}

@test "rebuild amac preserves the Mac flags and adds its recipient" {
  # The source checkout deliberately differs; the Mac's own files must survive
  # the tar excludes and the pre-switch recipient update.
  printf 'tailscale = true\nrex = false\n' >local/host.toml
  printf '{"version":1,"hostname":"source-rex"}\n' >local/rex-enrol.json
  mkdir -p "$ANIX_E2E_MAC_HOME/.config/anix/local"
  printf 'tailscale = false\nrex = true\n' \
    >"$ANIX_E2E_MAC_HOME/.config/anix/local/host.toml"
  printf '{"version":1,"hostname":"rex-amac","attempts":2}\n' \
    >"$ANIX_E2E_MAC_HOME/.config/anix/local/rex-enrol.json"
  run "$ANIX_CLI" rebuild amac
  [ "$status" -eq 0 ] || { echo "$output"; return 1; }
  [ "$(cat "$ANIX_E2E_MAC_HOME/.config/anix/local/host.toml")" = \
    $'tailscale = false\nrex = true' ]
  [ "$(cat "$ANIX_E2E_MAC_HOME/.config/anix/local/rex-enrol.json")" = \
    '{"version":1,"hostname":"rex-amac","attempts":2}' ]
  recipient=$(ssh-to-age <"$ANIX_E2E_MAC_SYSTEM/etc/ssh/ssh_host_ed25519_key.pub")
  grep -q "$recipient" local/.sops.yaml
  assert_file "$ANIX_E2E_MAC_HOME/darwin-rebuild.log"
  grep -q 'switch --flake path:.*#amac' "$ANIX_E2E_MAC_HOME/darwin-rebuild.log"
}

@test "a successful rebuild amac --json prints one object" {
  e2e_run_json "$ANIX_CLI" rebuild amac --json
  [ "$status" -eq 0 ] || { echo "$output"; echo "$stderr" >&2; return 1; }
  jq -e '.ok == true and .host == "amac" and .dry_run == false' <<<"$output" >/dev/null
  assert_file "$ANIX_E2E_MAC_HOME/darwin-rebuild.log"
}

@test "a failed rebuild amac --json keeps the remote tail off stdout" {
  unset XDG_STATE_HOME
  export ANIX_E2E_DARWIN_REBUILD_FAIL=1
  e2e_run_json "$ANIX_CLI" rebuild amac --json
  [ "$status" -eq 1 ] || { echo "$output"; echo "$stderr" >&2; return 1; }
  jq -e '.ok == false and .exit_code == 1 and .host == "amac"' <<<"$output" >/dev/null
  assert_contains "$stderr" "rebuild of amac failed"
  assert_contains "$stderr" "full log on amac:"
  assert_contains "$stderr" '$HOME/.local/state/anix/rebuild.log'
  [[ $stderr != *'${XDG_STATE_HOME'* ]] || { echo "$stderr"; return 1; }
  [[ $output != *"full log:"* ]] || { echo "$output"; return 1; }
  [[ $output != *"the e2e darwin switch failed"* ]] || { echo "$output"; return 1; }
  [[ $output != *"internal json"* ]] || { echo "$output"; return 1; }
  log=$ANIX_E2E_MAC_HOME/.local/state/anix/rebuild.log
  assert_file "$log"
  grep -q 'error: the e2e darwin switch failed' "$log"
  grep -q 'internal json' "$log"
}

@test "rebuild amac streams the switch before it finishes and keeps --json stdout clean" {
  export ANIX_E2E_DARWIN_REBUILD_PROGRESS=1
  export ANIX_E2E_DARWIN_REBUILD_SLEEP=2
  out=$BATS_TEST_TMPDIR/rebuild.out
  err=$BATS_TEST_TMPDIR/rebuild.err
  "$ANIX_CLI" rebuild amac --json >"$out" 2>"$err" &
  pid=$!
  seen=0
  for _ in $(seq 1 100); do
    if grep -q 'the e2e darwin switch: starting' "$err" 2>/dev/null; then
      seen=1
      break
    fi
    sleep 0.1
  done
  if [[ $seen != 1 ]]; then
    echo "no switch progress appeared" >&2
    sed -n '1,120p' "$err" >&2
    kill "$pid" 2>/dev/null || true
    wait "$pid" 2>/dev/null || true
    return 1
  fi
  if ! kill -0 "$pid" 2>/dev/null; then
    echo "the switch finished before progress could be read" >&2
    wait "$pid" 2>/dev/null || true
    return 1
  fi
  wait "$pid" || { echo "rebuild failed" >&2; cat "$err" >&2; return 1; }
  grep -q 'the e2e darwin switch: done' "$err"
  jq -s -e 'length == 1 and (.[0] | type) == "object" and .[0].ok == true' <"$out" >/dev/null || {
    echo "stdout is not exactly one JSON object:" >&2
    cat "$out" >&2
    return 1
  }
}

@test "a rebuild amac dry run from a pipe stays silent about the tty" {
  # The remote-sudo hint describes a switch; a dry run never reaches it, so it
  # must not print one even though stdin is not a terminal.
  e2e_run_split "$ANIX_CLI" rebuild amac --dry-run </dev/null
  [ "$status" -eq 0 ] || { echo "$stderr"; return 1; }
  [ -z "$output" ] || { echo "stdout is not empty: $output"; return 1; }
  assert_contains "$stderr" "would rebuild amac"
  [[ $stderr != *"stdin is not a terminal"* ]] || { echo "$stderr"; return 1; }
}

@test "ios failure diagnostics go to stderr, not stdout" {
  export ANIX_SRC_ROOT=$fx/ios-src
  export XDG_STATE_HOME=$BATS_TEST_TMPDIR/ios-state
  export ANIX_E2E_XCODEBUILD_FAIL=1
  mkdir -p "$fx/ios-src/proj-one/App.xcodeproj"
  e2e_run_split "$ANIX_CLI" ios --build-only proj-one App
  [ "$status" -eq 1 ] || { echo "$stderr"; return 1; }
  assert_contains "$stderr" "error: the e2e xcodebuild failed"
  assert_contains "$stderr" "full log:"
  [[ $output != *"error: the e2e xcodebuild failed"* ]] || { echo "$output"; return 1; }
  [[ $output != *"full log:"* ]] || { echo "$output"; return 1; }
  assert_file "$XDG_STATE_HOME/anix/ios.log"
  grep -q 'error: the e2e xcodebuild failed' "$XDG_STATE_HOME/anix/ios.log"
}

@test "ios build success stays on stdout" {
  export ANIX_SRC_ROOT=$fx/ios-src
  export XDG_STATE_HOME=$BATS_TEST_TMPDIR/ios-state
  mkdir -p "$fx/ios-src/proj-one/App.xcodeproj"
  e2e_run_split "$ANIX_CLI" ios --build-only proj-one App
  [ "$status" -eq 0 ] || { echo "$stderr"; return 1; }
  assert_contains "$output" "built "
  [[ $stderr != *"built "* ]] || { echo "$stderr"; return 1; }
}

@test "an existing Mac checkout without host.toml keeps both flags off" {
  # The exclusion matters here: an existing Mac with no host.toml must not
  # inherit the source checkout's true/true file.
  printf 'tailscale = true\nrex = true\n' >local/host.toml
  mkdir -p "$ANIX_E2E_MAC_HOME/.config/anix/local"
  run mac --yes
  [ "$status" -eq 0 ] || { echo "$output"; return 1; }
  [[ ! -e "$ANIX_E2E_MAC_HOME/.config/anix/local/host.toml" ]]
}

@test "an empty Mac host.toml survives as empty" {
  mkdir -p "$ANIX_E2E_MAC_HOME/.config/anix/local"
  : >"$ANIX_E2E_MAC_HOME/.config/anix/local/host.toml"
  run mac --yes
  [ "$status" -eq 0 ] || { echo "$output"; return 1; }
  [ -f "$ANIX_E2E_MAC_HOME/.config/anix/local/host.toml" ]
  [ ! -s "$ANIX_E2E_MAC_HOME/.config/anix/local/host.toml" ]
}

@test "a fresh Mac seeds both host flags" {
  rm -rf "$ANIX_E2E_MAC_HOME/.config/anix"
  run mac --yes
  [ "$status" -eq 0 ] || { echo "$output"; return 1; }
  assert_contains "$output" "Mac host flags seeded"
  [ -f "$ANIX_E2E_MAC_HOME/.config/anix/local/host.toml" ]
  grep -q '^tailscale = true$' "$ANIX_E2E_MAC_HOME/.config/anix/local/host.toml"
  grep -q '^rex = true$' "$ANIX_E2E_MAC_HOME/.config/anix/local/host.toml"
}

@test "an empty Mac config directory still seeds both host flags" {
  rm -rf "$ANIX_E2E_MAC_HOME/.config/anix"
  mkdir -p "$ANIX_E2E_MAC_HOME/.config/anix"
  run mac --yes
  [ "$status" -eq 0 ] || { echo "$output"; return 1; }
  assert_contains "$output" "Mac host flags seeded"
  [ -f "$ANIX_E2E_MAC_HOME/.config/anix/local/host.toml" ]
  grep -q '^tailscale = true$' "$ANIX_E2E_MAC_HOME/.config/anix/local/host.toml"
  grep -q '^rex = true$' "$ANIX_E2E_MAC_HOME/.config/anix/local/host.toml"
}

@test "--minimal seeds both host flags off and skips the service bring-up" {
  rm -rf "$ANIX_E2E_MAC_HOME/.config/anix"
  rm -f "$ANIX_E2E_MAC_HOME/anix-calls.log"
  mkdir -p "$ANIX_E2E_MAC_HOME/.config/anix"
  run mac --yes --minimal
  [ "$status" -eq 0 ] || { echo "$output"; return 1; }
  assert_contains "$output" "minimal first switch"
  [ -f "$ANIX_E2E_MAC_HOME/.config/anix/local/host.toml" ]
  grep -q '^tailscale = false$' "$ANIX_E2E_MAC_HOME/.config/anix/local/host.toml"
  grep -q '^rex = false$' "$ANIX_E2E_MAC_HOME/.config/anix/local/host.toml"
  if [ -f "$ANIX_E2E_MAC_HOME/anix-calls.log" ]; then
    ! grep -q 'tailscale enable' "$ANIX_E2E_MAC_HOME/anix-calls.log"
    ! grep -q 'rex repair' "$ANIX_E2E_MAC_HOME/anix-calls.log"
  fi
}

@test "--minimal overrides an existing host.toml" {
  mkdir -p "$ANIX_E2E_MAC_HOME/.config/anix/local"
  printf 'tailscale = true\nrex = true\n' \
    >"$ANIX_E2E_MAC_HOME/.config/anix/local/host.toml"
  run mac --yes --minimal
  [ "$status" -eq 0 ] || { echo "$output"; return 1; }
  grep -q '^tailscale = false$' "$ANIX_E2E_MAC_HOME/.config/anix/local/host.toml"
  grep -q '^rex = false$' "$ANIX_E2E_MAC_HOME/.config/anix/local/host.toml"
}

@test "a fresh Mac brings up host Tailscale and Rex after the first switch" {
  rm -rf "$ANIX_E2E_MAC_HOME/.config/anix"
  mkdir -p "$ANIX_E2E_PROFILE_ROOT/etc/profiles/per-user/$E2E_USER/bin"
  cat >"$ANIX_E2E_PROFILE_ROOT/etc/profiles/per-user/$E2E_USER/bin/anix" <<'EOF'
#!/bin/sh
printf 'no-switch=%s %s\n' "${ANIX_TAILSCALE_NO_SWITCH:-}" "$*" >>"$ANIX_E2E_MAC_HOME/anix-calls.log"
exit 0
EOF
  chmod +x "$ANIX_E2E_PROFILE_ROOT/etc/profiles/per-user/$E2E_USER/bin/anix"
  run "$ANIX_CLI" mac --yes
  [ "$status" -eq 0 ] || { echo "$output"; return 1; }
  grep -q '^tailscale = true$' "$ANIX_E2E_MAC_HOME/.config/anix/local/host.toml"
  grep -q '^rex = true$' "$ANIX_E2E_MAC_HOME/.config/anix/local/host.toml"
  grep -q '^no-switch=1 tailscale enable$' "$ANIX_E2E_MAC_HOME/anix-calls.log"
  grep -q '^no-switch= rex repair --login$' "$ANIX_E2E_MAC_HOME/anix-calls.log"
}

@test "a stuck Rex agent stops before the checkout swap" {
  export ANIX_E2E_LAUNCHCTL_STUCK=1
  mkdir -p "$ANIX_E2E_MAC_HOME/.config/anix/local"
  printf 'tailscale = false\nrex = true\n' \
    >"$ANIX_E2E_MAC_HOME/.config/anix/local/host.toml"
  printf '{"version":1,"hostname":"rex-amac","attempts":2}\n' \
    >"$ANIX_E2E_MAC_HOME/.config/anix/local/rex-enrol.json"
  run mac --yes
  [ "$status" -ne 0 ] || { echo "$output"; return 1; }
  assert_contains "$output" "could not stop the Rex LaunchAgents"
  [ "$(cat "$ANIX_E2E_MAC_HOME/.config/anix/local/host.toml")" = \
    $'tailscale = false\nrex = true' ]
  [ "$(cat "$ANIX_E2E_MAC_HOME/.config/anix/local/rex-enrol.json")" = \
    '{"version":1,"hostname":"rex-amac","attempts":2}' ]
  [[ ! -e "$ANIX_E2E_MAC_HOME/.config/anix.new" ]]
  [[ -z $(compgen -G "$ANIX_E2E_MAC_HOME/.config/anix.bak.*" || true) ]]
}

@test "a dry run prints the plan without keys or secrets" {
  rm -f "$HOME/.config/sops/age/keys.txt" "$HOME/.ssh/mac-builder" \
    "$HOME/.ssh/mac-builder.pub" local/secrets/secrets.yaml local/.sops.yaml
  run "$ANIX_CLI" mac --dry-run
  [ "$status" -eq 0 ] || { echo "$output"; return 1; }
  assert_contains "$output" "Mac host amac, user $E2E_USER"
  assert_contains "$output" "enable Screen Sharing"
  [[ ! -e "$ANIX_E2E_MAC_HOME/.config/anix" ]]
}

@test "a failed local flag parse reloads the Rex agents" {
  mkdir -p "$ANIX_E2E_MAC_HOME/.config/anix/local" \
    "$ANIX_E2E_MAC_HOME/Library/LaunchAgents"
  printf 'not a flag = true\n' >"$ANIX_E2E_MAC_HOME/.config/anix/local/host.toml"
  touch "$ANIX_E2E_MAC_HOME/Library/LaunchAgents/anix-rex-login.plist" \
    "$ANIX_E2E_MAC_HOME/Library/LaunchAgents/anix-rex-retry.plist"
  run mac --yes
  [ "$status" -ne 0 ] || { echo "$output"; return 1; }
  log="$ANIX_E2E_MAC_SYSTEM/anix-e2e/launchctl.log"
  grep 'bootstrap gui/' "$log" | grep -q 'anix-rex-login'
  grep 'bootstrap gui/' "$log" | grep -q 'anix-rex-retry'
}

@test "diskutil leaving FileVault on stops before the long wait" {
  export ANIX_E2E_FILEVAULT=on ANIX_E2E_DISKUTIL_LEAVE_ON=1
  run mac --yes
  [ "$status" -ne 0 ]
  assert_contains "$output" "diskutil could not start FileVault decryption"
  assert_contains "$output" "Screen Sharing"
  assert_file "$state/diskutil.log"
  [[ $output != *"Waiting for FileVault decryption"* ]]
  [[ $output != *"decryption still running"* ]]
}
