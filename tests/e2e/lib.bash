# Helpers for the install E2E. Loaded by each test file with `load lib`.

ANIX_E2E_TESTS=$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)
export ANIX_E2E_TESTS
export ANIX_E2E_STUBS=$ANIX_E2E_TESTS/stubs
export ANIX_E2E_CLT_POLLS=0
export PATH="$ANIX_E2E_STUBS:${ANIX_E2E_BIN:-}:$PATH"

e2e_setup() {
  fx=$BATS_TEST_TMPDIR/fx
  rm -rf "$fx"
  mkdir -p "$fx"
  mkdir -p "$fx/repo"
  # `local/` is the developer's live config and secrets; the fixture writes its
  # own below. Excluding it also keeps that material out of the copy the flake
  # sends to the world-readable store.
  tar -C "${ANIX_E2E_SOURCE:?}" --exclude=.git --exclude=result --exclude='pkgs/*/target' \
    --exclude=./local --exclude=./secrets/secrets.yaml -cf - . |
    tar -xf - -C "$fx/repo"
  cd "$fx/repo" || return 1
  git init -q -b personal
  git config user.name e2e
  git config user.email e2e@example.invalid


  mkdir -p "$fx/home/.config/sops/age" "$fx/home/.ssh"
  chmod 700 "$fx/home/.config/sops/age" "$fx/home/.ssh"
  age-keygen -o "$fx/home/.config/sops/age/keys.txt" 2>/dev/null
  chmod 600 "$fx/home/.config/sops/age/keys.txt"
  ssh-keygen -q -t ed25519 -N '' -C anix-builder -f "$fx/home/.ssh/mac-builder"
  chmod 600 "$fx/home/.ssh/mac-builder"
  ssh-keygen -q -t ed25519 -N '' -C anix-device -f "$fx/home/.ssh/device"
  chmod 600 "$fx/home/.ssh/device"
  # The fixture has no /etc/ssh host key; derive the host sops recipient from
  # a real ed25519 public key in the fixture instead of depending on the host.
  export ANIX_HOST_KEY_PUB=$fx/home/.ssh/device.pub
  cp "$fx/home/.ssh/device.pub" "$fx/home/.ssh/authorized_keys"
  chmod 600 "$fx/home/.ssh/authorized_keys"
  age-keygen -o "$fx/recovery.txt" 2>/dev/null

  local pub recovery builder
  pub=$(age-keygen -y "$fx/home/.config/sops/age/keys.txt")
  recovery=$(age-keygen -y "$fx/recovery.txt")
  builder=$(cat "$fx/home/.ssh/mac-builder.pub")

  mkdir -p local/secrets
  cat >local/.sops.yaml <<SOPS
keys:
  personal: &personal $pub
  recovery: &recovery $recovery

creation_rules:
  - path_regex: ^(local/)?secrets/[^/]+\.yaml$
    age:
      - *personal
      - *recovery
SOPS

  local plain
  plain=$fx/plain.yaml
  {
    printf 'mac-builder-key: |\n'
    sed 's/^/  /' "$fx/home/.ssh/mac-builder"
    printf 'cachix-token: ""\n'
    printf 'mac-login-password: "macpass"\n'
    printf 'tailscale-authkey: "tskey-test"\n'
    printf 'hcli-api-key: ""\n'
    printf 'apify-api-key: ""\n'
  } >"$plain"
  sops --encrypt --age "$pub,$recovery" "$plain" >local/secrets/secrets.yaml
  rm -f "$plain"
  chmod 600 local/secrets/secrets.yaml
  printf '%s\n' "$builder" > local/mac-builder.pub
  cat > local/anix.toml <<TOML
anix = "$E2E_USER"
amac = "$E2E_USER"
macHost = "amac"
projectsDir = "code/src"
TOML

  mkdir -p "$fx/home/code/src/proj-one" "$fx/home/notes" "$fx/home/.vscode/cli"
  printf '{}\n' >"$fx/home/.vscode/cli/token.json"

  git add -A
  git commit -qm "test: fixture"

  local dir=$fx/wsl/distros/Ubuntu
  mkdir -p "$dir/home/$E2E_USER" "$dir/users" "$dir/root" "$fx/win/Users/e2e/AppData/Local/Temp" \
    "$fx/mac" "$fx/mac-system/etc/ssh"
  touch "$dir/users/$E2E_USER"
  ssh-keygen -q -t ed25519 -N '' -f "$fx/mac-system/etc/ssh/ssh_host_ed25519_key"

  export HOME=$fx/home
  # Herdr exports its binary and socket into every pane. Inherited here, a test
  # that runs `anix herdr` would link the fixture plugin into the real server.
  unset HERDR_BIN_PATH HERDR_SOCKET_PATH HERDR_PANE_ID HERDR_TAB_ID \
    HERDR_WORKSPACE_ID HERDR_ENV
  export ANIX_E2E_SYSTEM=$fx/system
  export ANIX_E2E_WSL_ROOT=$fx/wsl
  export ANIX_E2E_WIN_ROOT=$fx/win
  export ANIX_E2E_WIN_HOME='C:\Users\e2e'
  export ANIX_E2E_WIN_TEMP='C:\Users\e2e\AppData\Local\Temp'
  export ANIX_E2E_MAC_HOME=$fx/mac
  export ANIX_E2E_MAC_SYSTEM=$fx/mac-system
  export ANIX_E2E_SECRETS_DIR=$ANIX_E2E_MAC_SYSTEM/run/secrets
  mkdir -p "$ANIX_E2E_SECRETS_DIR"
  for secret in mac-login-password mac-builder-key tailscale-authkey; do
    printf "x\n" >"$ANIX_E2E_SECRETS_DIR/$secret"
  done
  export WSL_DISTRO_NAME=Ubuntu
  # The first switch unpacks the checkout into a stage. Point it at the
  # fixture so a test run never deletes the developer's real /tmp/anix. The
  # distro script creates the leaf with `install -d`; only the parent is made
  # here.
  export ANIX_E2E_STAGE="$fx/stage/anix"
  [[ -d $fx/stage ]] || mkdir -p "$fx/stage"
}

e2e_repo() { printf '%s\n' "$fx/repo"; }

# A fingerprint of the parts of the developer's checkout a real install would
# mutate: `local/` (config, keys, secrets) and `.git/config` (core.hooksPath).
# ANIX_FLAKE names the fixture copy, so a test run must leave these alone.
e2e_source_mutations() {
  local dir=${ANIX_E2E_SOURCE:?}
  {
    if [[ -d $dir/local ]]; then
      (cd "$dir/local" && find . -type f -print0 | sort -z | xargs -0 -r sha256sum)
    fi
    if [[ -f $dir/.git/config ]]; then
      sha256sum "$dir/.git/config"
    fi
  } | sha256sum | cut -d' ' -f1
}

e2e_distro_home() {
  printf '%s\n' "$ANIX_E2E_WSL_ROOT/distros/$1/home/$E2E_USER"
}

# A prepared Windows .wslconfig so install paths that gate on WSL networking
# can proceed. Tests that exercise the gate remove this file first.
seed_wslconfig() {
  mkdir -p "$ANIX_E2E_WIN_ROOT/Users/e2e"
  printf '[wsl2]\nnetworkingMode=nat\ndnsTunneling=true\n' \
    >"$ANIX_E2E_WIN_ROOT/Users/e2e/.wslconfig"
}

assert_file() { [[ -e $1 ]] || { echo "missing file: $1" >&2; return 1; }; }

assert_nonempty() { [[ -s $1 ]] || { echo "empty file: $1" >&2; return 1; }; }

assert_mode() {
  local mode
  mode=$(stat -c '%a' "$1")
  [[ $mode == "$2" ]] || { echo "mode $mode != $2 for $1" >&2; return 1; }
}

assert_contains() {
  [[ $1 == *"$2"* ]] || { echo "missing text: $2" >&2; return 1; }
}

# Run with stdout and stderr kept apart: `$output` is stdout, `$stderr` is
# stderr. Requires bats 1.5 or newer (declared by the files that use it).
e2e_run_split() {
  run --separate-stderr "$@"
}

# The stdout of a JSON command must be exactly one object, with no merged
# narration or second document.
# shellcheck disable=SC2154  # bats' run sets output and stderr
e2e_assert_json_object() {
  printf '%s' "$output" |
    jq -s -e 'length == 1 and (.[0] | type) == "object"' >/dev/null || {
      echo "stdout is not exactly one JSON object:" >&2
      printf '%s\n' "$output" >&2
      return 1
    }
}

# Run the command with the streams apart and assert stdout is one JSON
# object. The test still checks `$status` and may read `$output` and `$stderr`.
e2e_run_json() {
  e2e_run_split "$@"
  e2e_assert_json_object
}

E2E_USER=${E2E_USER:-$(id -un)}
export E2E_USER
# The CLI derives its default user from USER or LOGNAME. Keep them in step with
# the fixture so a config written for E2E_USER validates on any host.
export USER=$E2E_USER LOGNAME=$E2E_USER
# The stub id/stat answers; UID avoids calling the id stub before it is read.
export ANIX_E2E_MAC_UID=${ANIX_E2E_MAC_UID:-${UID:-1000}}

# Set a scalar in the encrypted secrets file. The value is a JSON string; the
# tests use it for empty and non-empty passwords.
e2e_set_secret() {
  local path=$1 value=$2
  printf '"%s"' "$value" |
    SOPS_AGE_KEY_FILE="$HOME/.config/sops/age/keys.txt" \
      sops set --value-stdin "$(e2e_repo)/local/secrets/secrets.yaml" "$path"
}
: "${ANIX_E2E_SOURCE:=$(cd "$ANIX_E2E_TESTS/../.." && pwd)}"
export ANIX_E2E_SOURCE
