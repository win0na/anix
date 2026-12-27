# Run runaway-shell protection and stale shell-output cleanup for OpenCode.
# The Nix wrapper supplies bash and the required runtime tools on PATH.

set -u

mode="${1:-all}"
state_dir="${XDG_STATE_HOME:-$HOME/.local/state}/anix"
log_file="$state_dir/opencode-shell-guard.log"
lock_file="$state_dir/opencode-shell-guard.lock"
shell_dir="$HOME/.local/share/opencode/shell"
now="$(date +%s)"
min_orphan_elapsed="${OPENCODE_SHELL_GUARD_MIN_ELAPSED:-600}"
declare -A in_use=()

mkdir -p "$state_dir"

log() {
  printf '%s %s\n' "$(date -u +%Y-%m-%dT%H:%M:%SZ)" "$*" >>"$log_file"
  printf '%s\n' "$*"
}

rotate_log() {
  local size
  if [ -f "$log_file" ]; then
    size="$(stat -c %s "$log_file" 2>/dev/null || echo 0)"
    if [ "$size" -gt 1048576 ]; then
      tail -n 200 "$log_file" >"$log_file.tmp" 2>/dev/null &&
        mv "$log_file.tmp" "$log_file"
    fi
  fi
}

is_excluded_process() {
  local comm="$1" exe="$2"
  case "$comm" in
  opencode | opencode-pty | node) return 0 ;;
  esac
  case "$exe" in
  *"/opencode/bin/opencode"* | *"opencode-pty"* | *"/bin/node"* | *"serena"* | *"headroom"* | *"rea-agents"* | *"fff-mcp"*)
    return 0
    ;;
  esac
  return 1
}

is_suspicious_command() {
  local cmd="$1"
  case "$cmd" in
  *"grep -R"* | *"grep --dereference-recursive"* | *"grep --recursive"* | *"grep -r"*)
    return 0
    ;;
  *"find /"*)
    return 0
    ;;
  *"cr_all_dis"* | *"CameraRaw.dll"* | *"objdump"*)
    return 0
    ;;
  esac
  return 1
}

has_opencode_ancestor() {
  local current="$1" parent comm exe depth=0
  while [ "$depth" -lt 64 ]; do
    parent="$(awk '/^PPid:/ {print $2}' "/proc/$current/status" 2>/dev/null || true)"
    [ -n "$parent" ] || return 1
    [ "$parent" -le 1 ] && return 1
    comm="$(cat "/proc/$parent/comm" 2>/dev/null || true)"
    case "$comm" in
    opencode | opencode-pty) return 0 ;;
    esac
    exe="$(readlink "/proc/$parent/exe" 2>/dev/null || true)"
    case "$exe" in
    *"/opencode/bin/opencode"* | *"opencode-pty"*) return 0 ;;
    esac
    [ "$parent" = "$current" ] && return 1
    current="$parent"
    depth=$((depth + 1))
  done
  return 1
}

watchdog() {
  local pid elapsed cpu exe comm cmd attached
  ps -eo pid=,etimes=,pcpu= | while read -r pid elapsed cpu; do
    [ -n "$pid" ] || continue
    [ "$pid" = "$$" ] && continue
    [ -r "/proc/$pid/cmdline" ] || continue
    exe="$(readlink "/proc/$pid/exe" 2>/dev/null || true)"
    comm="$(cat "/proc/$pid/comm" 2>/dev/null || true)"
    is_excluded_process "$comm" "$exe" && continue
    cmd="$(tr '\0' ' ' <"/proc/$pid/cmdline" 2>/dev/null || true)"
    [ -n "$cmd" ] || continue
    is_suspicious_command "$cmd" || continue
    attached=false
    if has_opencode_ancestor "$pid"; then
      attached=true
    fi
    if [ "$attached" = false ] && [ "$elapsed" -ge "$min_orphan_elapsed" ]; then
      log "watchdog terminating orphan pid=$pid elapsed=${elapsed}s cpu=${cpu}% cmd=${cmd:0:240}"
      kill -TERM "$pid" 2>/dev/null || true
      for _ in 1 2 3 4 5; do
        kill -0 "$pid" 2>/dev/null || break
        sleep 1
      done
      if kill -0 "$pid" 2>/dev/null; then
        kill -KILL "$pid" 2>/dev/null || true
        log "watchdog sent SIGKILL pid=$pid"
      fi
    elif [ "$attached" = true ] && [ "$elapsed" -ge 3600 ]; then
      log "watchdog warning: long attached shell pid=$pid elapsed=${elapsed}s cpu=${cpu}% cmd=${cmd:0:240}"
    fi
  done
}

collect_in_use() {
  local link target
  for link in /proc/[0-9]*/cwd /proc/[0-9]*/fd/*; do
    [ -L "$link" ] || continue
    target="$(readlink "$link" 2>/dev/null || true)"
    case "$target" in
    "$shell_dir"/* | /tmp/bats-run-*) in_use["$target"]=1 ;;
    esac
  done
}

path_in_use() {
  local path="$1" key
  if [ "${#in_use[@]}" -eq 0 ]; then
    return 1
  fi
  for key in "${!in_use[@]}"; do
    case "$key" in
    "$path" | "$path"/*) return 0 ;;
    esac
  done
  return 1
}

cleanup() {
  local file size mtime age remove dir usize
  collect_in_use

  if [ -d "$shell_dir" ]; then
    while IFS= read -r -d '' file; do
      size="$(stat -c %s "$file" 2>/dev/null || echo 0)"
      mtime="$(stat -c %Y "$file" 2>/dev/null || echo "$now")"
      age=$((now - mtime))
      remove=0
      if [ "$size" -gt 104857600 ] && [ "$age" -gt 1800 ]; then
        remove=1
      fi
      if [ "$size" -gt 52428800 ] && [ "$age" -gt 86400 ]; then
        remove=1
      fi
      if [ "$remove" -eq 1 ] && ! path_in_use "$file"; then
        rm -f -- "$file" &&
          log "cleanup removed shell output size=$size age=${age}s path=$file"
      fi
    done < <(find "$shell_dir" -xdev -type f -size +50M -print0 2>/dev/null)
  fi

  for dir in /tmp/bats-run-*; do
    [ -d "$dir" ] || continue
    mtime="$(stat -c %Y "$dir" 2>/dev/null || echo "$now")"
    age=$((now - mtime))
    if [ "$age" -gt 604800 ] && ! path_in_use "$dir"; then
      usize="$(du -sh "$dir" 2>/dev/null | cut -f1)"
      rm -rf -- "$dir" &&
        log "cleanup removed stale bats run size=${usize:-?} age=${age}s path=$dir"
    fi
  done
  rotate_log
}

case "$mode" in
watch | cleanup | all) ;;
*)
  printf 'usage: %s [watch|cleanup|all]\n' "$0" >&2
  exit 2
  ;;
esac

exec 9>"$lock_file"
flock -n 9 || exit 0

case "$mode" in
watch) watchdog ;;
cleanup) cleanup ;;
all)
  watchdog
  cleanup
  ;;
esac
