#!@shell@
set -eu

program="@program@"

refuse() {
  printf '%s %s is disabled in the Nix-managed install; update pkgs/blood instead.\n' "$program" "$1" >&2
  exit 2
}

check_self_update() {
  while [ "$#" -gt 0 ]; do
    case "$1" in
      --db | --store-branch | --color | --format | --self-profile-trace)
        if [ "$#" -ge 2 ]; then shift 2; else return 0; fi
        ;;
      --db=* | --store-branch=* | --color=* | --format=* | --self-profile-trace=* | --json | --no-color | --frozen | --self-profile | --self-profile-json | --all-errors | -V | --version | -h | --help)
        shift
        ;;
      --)
        shift
        break
        ;;
      *)
        break
        ;;
    esac
  done
  case "${1:-}" in
    update)
      refuse update
      ;;
    toolchain)
      shift
      while [ "$#" -gt 0 ]; do
        case "$1" in
          --)
            shift
            break
            ;;
          -*)
            shift
            ;;
          *)
            break
            ;;
        esac
      done
      case "${1:-}" in
        install | default)
          refuse "toolchain $1"
          ;;
      esac
      ;;
  esac
}

check_self_update "$@"

export BLOOD_CC="${BLOOD_CC:-@clang@}"
export BLOOD_GIT="${BLOOD_GIT:-@git@}"
export BLOOD_LIBLLVM="${BLOOD_LIBLLVM:-@libllvm@}"
export BLOOD_TOOLCHAIN="${BLOOD_TOOLCHAIN:-local}"
if [ -n "@sdkroot@" ] && [ -z "${SDKROOT:-}${DEVELOPER_DIR:-}" ]; then
  export SDKROOT="@sdkroot@"
fi
export PATH="@fallbackPath@${PATH:+:$PATH}"

exec "@libexec@/$program" "$@"
