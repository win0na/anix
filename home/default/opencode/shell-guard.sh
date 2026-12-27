# Run runaway-shell protection and stale shell-output cleanup for OpenCode.
# The Nix wrapper supplies bash and the required runtime tools on PATH.

set -u

mode="${1:-all}"
state_dir="${XDG_STATE_HOME:-$HOME/.local/state}/anix"
log_file="$state_dir/opencode-shell-guard.log"
lock_file="$state_dir/opencode-shell-guard.lock"
data_home="${XDG_DATA_HOME:-$HOME/.local/share}"
while [ "${data_home%/}" != "$data_home" ]; do
  data_home="${data_home%/}"
done
shell_dir="${data_home%/}/opencode/shell"
tmp_dir="${TMPDIR:-/tmp}"
while [ "${tmp_dir%/}" != "$tmp_dir" ]; do
  tmp_dir="${tmp_dir%/}"
done
now="$(date +%s)"
min_orphan_elapsed="${OPENCODE_SHELL_GUARD_MIN_ELAPSED:-600}"
declare -A in_use=()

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

# OpenCode-spawned shells inherit these markers. Read a bounded prefix of
# environ; fail closed (not owned) when it is unreadable.
has_opencode_env_marker() {
  local pid="$1" entry
  [ -r "/proc/$pid/environ" ] || return 1
  while IFS= read -r -d '' entry; do
    case "$entry" in
    OPENCODE=1) return 0 ;;
    OPENCODE_SESSION_ID=?*) return 0 ;;
    esac
  done < <(head -c 262144 "/proc/$pid/environ" 2>/dev/null || true)
  return 1
}

# Extract cgroup paths from /proc/<pid>/cgroup (v1 and v2 layouts). Read a
# bounded prefix; fail closed (no paths) when unreadable.
process_cgroup_paths() {
  local pid="$1" line rest
  [ -r "/proc/$pid/cgroup" ] || return 1
  while IFS= read -r line; do
    case "$line" in
    *:*:*)
      rest="${line#*:}"
      rest="${rest#*:}"
      if [ -n "$rest" ]; then
        printf '%s\n' "$rest"
      fi
      ;;
    esac
  done < <(head -c 65536 "/proc/$pid/cgroup" 2>/dev/null || true)
  return 0
}

# Match the systemd opencode service cgroup or children below it.
cgroup_path_is_opencode() {
  case "$1" in
  /opencode.service | /opencode.service/* | */opencode.service | */opencode.service/* | opencode.service | opencode.service/*)
    return 0
    ;;
  esac
  return 1
}

# Own processes sharing a live opencode/opencode-pty cgroup even after the
# environment markers and ancestor chain disappear.
has_opencode_cgroup() {
  local pid="$1" path live_pid live_comm live_exe live_path
  local -a target_paths=()
  while IFS= read -r path; do
    [ -n "$path" ] || continue
    target_paths+=("$path")
  done < <(process_cgroup_paths "$pid")
  if [ "${#target_paths[@]}" -eq 0 ]; then
    return 1
  fi
  for path in "${target_paths[@]}"; do
    if cgroup_path_is_opencode "$path"; then
      return 0
    fi
  done
  for live_pid in /proc/[0-9]*; do
    live_pid="${live_pid#/proc/}"
    live_comm="$(cat "/proc/$live_pid/comm" 2>/dev/null || true)"
    case "$live_comm" in
    opencode | opencode-pty) ;;
    *)
      live_exe="$(readlink "/proc/$live_pid/exe" 2>/dev/null || true)"
      case "$live_exe" in
      *"/opencode/bin/opencode"* | *"opencode-pty"*) ;;
      *) continue ;;
      esac
      ;;
    esac
    while IFS= read -r live_path; do
      for path in "${target_paths[@]}"; do
        if [ "$live_path" = "$path" ]; then
          return 0
        fi
      done
    done < <(process_cgroup_paths "$live_pid")
  done
  return 1
}

is_prefix_of() {
  local prefix="$1" full="$2"
  [ -n "$prefix" ] || return 1
  case "$full" in
  "$prefix"*) return 0 ;;
  esac
  return 1
}

# GNU grep accepts unique prefixes of the --directories argument, shortest
# being "rec"; "r" and "re" are ambiguous with "read".
grep_directories_recurse() {
  local value="$1"
  [ "${#value}" -ge 3 ] || return 1
  is_prefix_of "$value" "recurse"
}

# Parse GNU grep/egrep/fgrep options before --. Recursive flags in a short
# cluster or as long options (including GNU getopt long-option prefixes)
# count; option arguments are skipped so patterns such as -e -r do not match.
grep_is_recursive() {
  local -a args=("$@")
  local i=0 arg name optname value has_value rest short j
  while [ "$i" -lt "${#args[@]}" ]; do
    arg="${args[$i]}"
    case "$arg" in
    --)
      return 1
      ;;
    --*)
      name="${arg%%=*}"
      optname="${name#--}"
      has_value=0
      case "$arg" in
      *=*) has_value=1 ;;
      esac
      # Unique GNU getopt prefixes: --rec.. -> --recursive (min 3),
      # --der.. -> --dereference-recursive (min 3), --di.. ->
      # --directories (min 2); shorter prefixes are ambiguous.
      if [ "${#optname}" -ge 3 ]; then
        if is_prefix_of "$optname" "recursive" ||
          is_prefix_of "$optname" "dereference-recursive"; then
          if [ "$has_value" -eq 0 ]; then
            return 0
          fi
        fi
      fi
      if [ "${#optname}" -ge 2 ] && is_prefix_of "$optname" "directories"; then
        if [ "$has_value" -eq 1 ]; then
          value="${arg#*=}"
          if grep_directories_recurse "$value"; then
            return 0
          fi
        else
          i=$((i + 1))
          if [ "$i" -lt "${#args[@]}" ] &&
            grep_directories_recurse "${args[$i]}"; then
            return 0
          fi
        fi
      fi
      case "$name" in
      --regexp | --file | --max-count | --after-context | --before-context | --context | --devices | --include | --exclude | --exclude-dir | --exclude-from | --label | --binary-files | --group-separator)
        case "$arg" in
        *=*) ;;
        *) i=$((i + 1)) ;;
        esac
        ;;
      esac
      ;;
    -?*)
      short="${arg#-}"
      j=0
      while [ "$j" -lt "${#short}" ]; do
        case "${short:$j:1}" in
        r | R)
          return 0
          ;;
        d)
          rest="${short:$((j + 1))}"
          if [ -z "$rest" ]; then
            i=$((i + 1))
            if [ "$i" -lt "${#args[@]}" ] &&
              grep_directories_recurse "${args[$i]}"; then
              return 0
            fi
          elif grep_directories_recurse "$rest"; then
            return 0
          fi
          break
          ;;
        e | f | m | A | B | C | D)
          rest="${short:$((j + 1))}"
          if [ -z "$rest" ]; then
            i=$((i + 1))
          fi
          break
          ;;
        esac
        j=$((j + 1))
      done
      ;;
    esac
    i=$((i + 1))
  done
  return 1
}

# Test whether an absolute path normalizes to / (collapse duplicate
# slashes, ".", and clamped ".."). Relative paths never count as root.
is_root_path() {
  local path="$1" seg last
  case "$path" in
  /*) ;;
  *) return 1 ;;
  esac
  local -a stack=() parts=()
  local IFS=/
  read -r -a parts <<<"$path"
  for seg in "${parts[@]}"; do
    case "$seg" in
    "" | .) ;;
    ..)
      if [ "${#stack[@]}" -gt 0 ]; then
        last=$((${#stack[@]} - 1))
        unset "stack[$last]"
      fi
      ;;
    *)
      stack+=("$seg")
      ;;
    esac
  done
  [ "${#stack[@]}" -eq 0 ]
}

# Flag symlink-following find and searches rooted at /. Skip option
# arguments and -exec command tails to avoid matching literal data.
find_is_suspicious() {
  local -a args=("$@")
  local i=0 arg skip_exec=0
  while [ "$i" -lt "${#args[@]}" ]; do
    arg="${args[$i]}"
    if [ "$skip_exec" -eq 1 ]; then
      case "$arg" in
      ";" | +) skip_exec=0 ;;
      esac
      i=$((i + 1))
      continue
    fi
    case "$arg" in
    --)
      i=$((i + 1))
      while [ "$i" -lt "${#args[@]}" ]; do
        if is_root_path "${args[$i]}"; then
          return 0
        fi
        i=$((i + 1))
      done
      return 1
      ;;
    -L | -follow)
      return 0
      ;;
    /*)
      if is_root_path "$arg"; then
        return 0
      fi
      ;;
    -exec | -execdir | -ok | -okdir)
      skip_exec=1
      ;;
    -name | -iname | -path | -ipath | -regex | -iregex | -lname | -ilname | -wholename | -iwholename | -type | -xtype | -perm | -user | -group | -uid | -gid | -size | -mtime | -atime | -ctime | -mmin | -amin | -cmin | -newer | -anewer | -cnewer | -used | -inum | -links | -samefile | -maxdepth | -mindepth | -printf | -fprintf | -ls | -fls | -fprint | -fprint0 | -regextype | -context)
      i=$((i + 1))
      ;;
    esac
    i=$((i + 1))
  done
  return 1
}

is_suspicious_argv() {
  local exe="$1"
  shift
  local -a argv=("$@")
  local base="" exe_base=""
  [ "${#argv[@]}" -gt 0 ] || return 1
  base="$(basename -- "${argv[0]}" 2>/dev/null || true)"
  if [ -n "$exe" ]; then
    exe_base="$(basename -- "$exe" 2>/dev/null || true)"
  fi
  case "$base" in
  grep | egrep | fgrep)
    if grep_is_recursive "${argv[@]:1}"; then return 0; fi
    ;;
  find)
    if find_is_suspicious "${argv[@]:1}"; then return 0; fi
    ;;
  objdump | cr_all_dis | CameraRaw.dll)
    return 0
    ;;
  esac
  # Symlinked argv0 (for example gg -> grep) still resolves exe to grep/find.
  case "$exe_base" in
  grep | egrep | fgrep)
    if grep_is_recursive "${argv[@]:1}"; then return 0; fi
    ;;
  find)
    if find_is_suspicious "${argv[@]:1}"; then return 0; fi
    ;;
  objdump | cr_all_dis | CameraRaw.dll)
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
  local pid elapsed cpu exe comm cmd attached owned
  local -a argv
  ps -eo pid=,etimes=,pcpu= | while read -r pid elapsed cpu; do
    [ -n "$pid" ] || continue
    [ "$pid" = "$$" ] && continue
    [ -r "/proc/$pid/cmdline" ] || continue
    exe="$(readlink "/proc/$pid/exe" 2>/dev/null || true)"
    comm="$(cat "/proc/$pid/comm" 2>/dev/null || true)"
    is_excluded_process "$comm" "$exe" && continue
    argv=()
    mapfile -d '' -t argv <"/proc/$pid/cmdline" 2>/dev/null || continue
    [ "${#argv[@]}" -gt 0 ] || continue
    is_suspicious_argv "$exe" "${argv[@]}" || continue
    attached=false
    owned=false
    if has_opencode_ancestor "$pid"; then
      attached=true
      owned=true
    elif has_opencode_env_marker "$pid"; then
      owned=true
    elif has_opencode_cgroup "$pid"; then
      owned=true
    fi
    [ "$owned" = true ] || continue
    cmd="${argv[*]}"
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
    "$shell_dir"/* | "$tmp_dir"/bats-run-*) in_use["$target"]=1 ;;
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

  for dir in "$tmp_dir"/bats-run-*; do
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

if [ "${BASH_SOURCE[0]}" = "$0" ]; then
  case "$mode" in
  watch | cleanup | all) ;;
  *)
    printf 'usage: %s [watch|cleanup|all]\n' "$0" >&2
    exit 2
    ;;
  esac

  mkdir -p "$state_dir"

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
fi
