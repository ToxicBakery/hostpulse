#!/usr/bin/env bash
# Install or remove hostpulse-agent or hostpulse-watcher as a systemd service on Linux.
#
# Examples:
#   sudo deploy/install-linux.sh --watcher dash.example.net --name web1
#   sudo deploy/install-linux.sh --role watcher --history 5m
#   sudo deploy/install-linux.sh --uninstall
#   sudo deploy/install-linux.sh --role watcher --uninstall

set -euo pipefail

SCRIPT_DIR=$(cd "$(dirname "$0")" && pwd)
REPO_ROOT=$(cd "$SCRIPT_DIR/.." && pwd)

ROLE="agent"
SERVICE=""
UNINSTALL=0
WATCHER=""
NAME=""
INTERVAL_MS=""
ALL_TEMPS=0
DISKS=""
GROUP=""
PLUGIN_DIR=""
PLUGIN_DATA_DIR=""
PLUGIN_INTERVAL_MS=""
PLUGIN_TIMEOUT_MS=""
UDP=""
HTTP=""
HISTORY=""
FORGET_AFTER=""
BINARY=""
DRY_RUN=0
ROOT=""

usage() {
    cat <<'EOF'
Usage: deploy/install-linux.sh [OPTIONS]

Install or remove hostpulse-agent or hostpulse-watcher on Linux with systemd.

Common options:
  --role agent|watcher   Select the service role (default: agent).
  --binary PATH          Use this binary instead of target/release/hostpulse-<role>.
  --uninstall            Stop, disable, and remove the service and its files.
  --dry-run              Print each action. Make no changes.
  --root DIR             Use DIR as the root path. Skip systemd commands.
  -h, --help             Show this help text.

Agent options (--role agent):
  --watcher HOST[:PORT]  Set the watcher address (required for agent install).
  --name NAME            Set the host name on the dashboard.
  --interval-ms N        Set the send interval in milliseconds (minimum 250).
  --all-temps            Send all temperature sensors.
  --disk MOUNT[:LABEL]   Track this disk mount point (repeat for more disks).
  --group GROUP          Add this supplementary group to the agent service.
  --plugin-dir DIR       Set the directory of executable plugins.
  --plugin-data-dir DIR  Set the directory of drop-in JSON data files.
  --plugin-interval-ms N Set the executable plugin interval in ms (minimum 250).
  --plugin-timeout-ms N  Set the executable plugin timeout in ms (minimum 100).

Watcher options (--role watcher):
  --udp ADDR             Set the UDP address for reports.
  --http ADDR            Set the HTTP address for the dashboard.
  --history DUR          Set the time to keep history in memory.
  --forget-after DUR     Set the time to remove an offline host.
  --plugin-dir DIR       Set the directory of dashboard plugin files.

Examples:
  sudo deploy/install-linux.sh --watcher dash.example.net --name web1
  sudo deploy/install-linux.sh --role watcher --history 5m
  sudo deploy/install-linux.sh --uninstall
  sudo deploy/install-linux.sh --role watcher --uninstall
EOF
}

die_usage() {
    printf 'install-linux.sh: error: %s\n' "$*" >&2
    printf "Run 'install-linux.sh --help' for the options.\n" >&2
    exit 2
}

die() {
    printf 'install-linux.sh: error: %s\n' "$*" >&2
    exit 1
}

say() {
    printf '+ %s\n' "$*"
}

run() {
    say "$@"
    if (( DRY_RUN )); then
        return 0
    fi
    "$@"
}

run_svc() {
    if (( DRY_RUN )); then
        say "$@"
        return 0
    fi
    if [[ -n "$ROOT" ]]; then
        say "$*  (skipped: --root)"
        return 0
    fi
    say "$@"
    "$@"
}

run_svc_ok() {
    if (( DRY_RUN )); then
        say "$@"
        return 0
    fi
    if [[ -n "$ROOT" ]]; then
        say "$*  (skipped: --root)"
        return 0
    fi
    say "$@"
    if ! "$@"; then
        printf '  (ignored: the service is not loaded)\n'
    fi
}

write_file() {
    local dest=$1
    local mode=$2
    local content
    local line
    content=$(cat)
    say "write ${dest} (mode ${mode})"
    while IFS= read -r line; do
        printf '    %s\n' "$line"
    done <<< "$content"
    if (( DRY_RUN )); then
        return 0
    fi
    printf '%s\n' "$content" > "${dest}.new"
    chmod "$mode" "${dest}.new"
    mv -f "${dest}.new" "$dest"
}

# Copy to a temporary name first so an active binary stays safe.
install_bin() {
    local src=$1
    local dest=$2
    run install -m 0755 "$src" "${dest}.new"
    run mv -f "${dest}.new" "$dest"
}

check_value() {
    local opt=$1
    local val=$2
    case "$val" in
        "" | *[[:space:]]* | *'"'* | *"'"* | *'`'* | *'<'* | *'>'* | *'&'* | *'$'* | *\\*)
            die_usage "${opt}: the value must not contain whitespace, quotes, <, >, &, \$ or a backslash"
            ;;
    esac
}

check_disk() {
    local val=$1
    check_value "--disk" "$val"
    case "$val" in
        *,*)
            die_usage "--disk: the value must not contain a comma; repeat --disk for more disks"
            ;;
        /*)
            ;;
        *)
            die_usage "--disk: the mount path must start with /"
            ;;
    esac
    if [[ "$val" == *: ]]; then
        die_usage "--disk: the label after : must not be empty"
    fi
}

check_min_ms() {
    local opt=$1
    local val=$2
    local min=$3
    if [[ ! "$val" =~ ^[0-9]{1,9}$ ]] || (( 10#$val < min )); then
        die_usage "${opt}: the value must be an integer of ${min} or more"
    fi
}

parse_args() {
    local root_val
    while (( $# > 0 )); do
        case "$1" in
            --role)
                if (( $# < 2 )) || [[ "$2" == -* ]]; then
                    die_usage "option $1 needs a value"
                fi
                if [[ "$2" != "agent" && "$2" != "watcher" ]]; then
                    die_usage "--role: the value must be agent or watcher"
                fi
                ROLE=$2
                shift 2
                ;;
            --watcher)
                if (( $# < 2 )) || [[ "$2" == -* ]]; then
                    die_usage "option $1 needs a value"
                fi
                check_value "$1" "$2"
                WATCHER=$2
                shift 2
                ;;
            --name)
                if (( $# < 2 )) || [[ "$2" == -* ]]; then
                    die_usage "option $1 needs a value"
                fi
                check_value "$1" "$2"
                NAME=$2
                shift 2
                ;;
            --interval-ms)
                if (( $# < 2 )) || [[ "$2" == -* ]]; then
                    die_usage "option $1 needs a value"
                fi
                check_min_ms "$1" "$2" 250
                INTERVAL_MS=$2
                shift 2
                ;;
            --all-temps)
                ALL_TEMPS=1
                shift
                ;;
            --disk)
                if (( $# < 2 )) || [[ "$2" == -* ]]; then
                    die_usage "option $1 needs a value"
                fi
                check_disk "$2"
                if [[ -n "$DISKS" ]]; then
                    DISKS="${DISKS},$2"
                else
                    DISKS=$2
                fi
                shift 2
                ;;
            --group)
                if (( $# < 2 )) || [[ "$2" == -* ]]; then
                    die_usage "option $1 needs a value"
                fi
                check_value "$1" "$2"
                GROUP=$2
                shift 2
                ;;
            --plugin-dir)
                if (( $# < 2 )) || [[ "$2" == -* ]]; then
                    die_usage "option $1 needs a value"
                fi
                check_value "$1" "$2"
                PLUGIN_DIR=$2
                shift 2
                ;;
            --plugin-data-dir)
                if (( $# < 2 )) || [[ "$2" == -* ]]; then
                    die_usage "option $1 needs a value"
                fi
                check_value "$1" "$2"
                PLUGIN_DATA_DIR=$2
                shift 2
                ;;
            --plugin-interval-ms)
                if (( $# < 2 )) || [[ "$2" == -* ]]; then
                    die_usage "option $1 needs a value"
                fi
                check_min_ms "$1" "$2" 250
                PLUGIN_INTERVAL_MS=$2
                shift 2
                ;;
            --plugin-timeout-ms)
                if (( $# < 2 )) || [[ "$2" == -* ]]; then
                    die_usage "option $1 needs a value"
                fi
                check_min_ms "$1" "$2" 100
                PLUGIN_TIMEOUT_MS=$2
                shift 2
                ;;
            --udp)
                if (( $# < 2 )) || [[ "$2" == -* ]]; then
                    die_usage "option $1 needs a value"
                fi
                check_value "$1" "$2"
                UDP=$2
                shift 2
                ;;
            --http)
                if (( $# < 2 )) || [[ "$2" == -* ]]; then
                    die_usage "option $1 needs a value"
                fi
                check_value "$1" "$2"
                HTTP=$2
                shift 2
                ;;
            --history)
                if (( $# < 2 )) || [[ "$2" == -* ]]; then
                    die_usage "option $1 needs a value"
                fi
                check_value "$1" "$2"
                HISTORY=$2
                shift 2
                ;;
            --forget-after)
                if (( $# < 2 )) || [[ "$2" == -* ]]; then
                    die_usage "option $1 needs a value"
                fi
                check_value "$1" "$2"
                FORGET_AFTER=$2
                shift 2
                ;;
            --uninstall)
                UNINSTALL=1
                shift
                ;;
            --binary)
                if (( $# < 2 )) || [[ "$2" == -* ]] || [[ -z "$2" ]]; then
                    die_usage "option $1 needs a value"
                fi
                BINARY=$2
                shift 2
                ;;
            --dry-run)
                DRY_RUN=1
                shift
                ;;
            --root)
                if (( $# < 2 )) || [[ "$2" == -* ]]; then
                    die_usage "option $1 needs a value"
                fi
                root_val=$2
                if [[ "$root_val" != /* ]]; then
                    die_usage "--root: the path must start with / and must not be /"
                fi
                while [[ "$root_val" == */ ]]; do
                    root_val="${root_val%/}"
                done
                if [[ -z "$root_val" ]]; then
                    die_usage "--root: the path must start with / and must not be /"
                fi
                ROOT=$root_val
                shift 2
                ;;
            -h | --help)
                usage
                exit 0
                ;;
            -*)
                die_usage "unknown option: $1"
                ;;
            *)
                die_usage "unexpected argument: $1"
                ;;
        esac
    done

    SERVICE="hostpulse-${ROLE}"

    if (( UNINSTALL )); then
        if [[ -n "$WATCHER" ]]; then
            die_usage "--uninstall does not take --watcher"
        fi
        if [[ -n "$NAME" ]]; then
            die_usage "--uninstall does not take --name"
        fi
        if [[ -n "$INTERVAL_MS" ]]; then
            die_usage "--uninstall does not take --interval-ms"
        fi
        if (( ALL_TEMPS )); then
            die_usage "--uninstall does not take --all-temps"
        fi
        if [[ -n "$DISKS" ]]; then
            die_usage "--uninstall does not take --disk"
        fi
        if [[ -n "$GROUP" ]]; then
            die_usage "--uninstall does not take --group"
        fi
        if [[ -n "$PLUGIN_DIR" ]]; then
            die_usage "--uninstall does not take --plugin-dir"
        fi
        if [[ -n "$PLUGIN_DATA_DIR" ]]; then
            die_usage "--uninstall does not take --plugin-data-dir"
        fi
        if [[ -n "$PLUGIN_INTERVAL_MS" ]]; then
            die_usage "--uninstall does not take --plugin-interval-ms"
        fi
        if [[ -n "$PLUGIN_TIMEOUT_MS" ]]; then
            die_usage "--uninstall does not take --plugin-timeout-ms"
        fi
        if [[ -n "$BINARY" ]]; then
            die_usage "--uninstall does not take --binary"
        fi
        if [[ -n "$UDP" ]]; then
            die_usage "--uninstall does not take --udp"
        fi
        if [[ -n "$HTTP" ]]; then
            die_usage "--uninstall does not take --http"
        fi
        if [[ -n "$HISTORY" ]]; then
            die_usage "--uninstall does not take --history"
        fi
        if [[ -n "$FORGET_AFTER" ]]; then
            die_usage "--uninstall does not take --forget-after"
        fi
        return 0
    fi

    if [[ "$ROLE" == "watcher" ]]; then
        if [[ -n "$WATCHER" ]]; then
            die_usage "--watcher is for the agent role"
        fi
        if [[ -n "$NAME" ]]; then
            die_usage "--name is for the agent role"
        fi
        if [[ -n "$INTERVAL_MS" ]]; then
            die_usage "--interval-ms is for the agent role"
        fi
        if (( ALL_TEMPS )); then
            die_usage "--all-temps is for the agent role"
        fi
        if [[ -n "$DISKS" ]]; then
            die_usage "--disk is for the agent role"
        fi
        if [[ -n "$GROUP" ]]; then
            die_usage "--group is for the agent role"
        fi
        if [[ -n "$PLUGIN_DATA_DIR" ]]; then
            die_usage "--plugin-data-dir is for the agent role"
        fi
        if [[ -n "$PLUGIN_INTERVAL_MS" ]]; then
            die_usage "--plugin-interval-ms is for the agent role"
        fi
        if [[ -n "$PLUGIN_TIMEOUT_MS" ]]; then
            die_usage "--plugin-timeout-ms is for the agent role"
        fi
    else
        if [[ -n "$UDP" ]]; then
            die_usage "--udp is for the watcher role"
        fi
        if [[ -n "$HTTP" ]]; then
            die_usage "--http is for the watcher role"
        fi
        if [[ -n "$HISTORY" ]]; then
            die_usage "--history is for the watcher role"
        fi
        if [[ -n "$FORGET_AFTER" ]]; then
            die_usage "--forget-after is for the watcher role"
        fi
        if [[ -z "$WATCHER" ]]; then
            die_usage "--watcher is required"
        fi
    fi

    if [[ -z "$BINARY" ]]; then
        BINARY="${REPO_ROOT}/target/release/${SERVICE}"
    fi
}

check_host() {
    if (( DRY_RUN )) || [[ -n "$ROOT" ]]; then
        return 0
    fi
    if [[ "$(uname -s)" != "Linux" ]] || ! command -v systemctl >/dev/null 2>&1; then
        die "this script is for Linux with systemd"
    fi
    if [[ "$(id -u)" -ne 0 ]]; then
        die "run this script as root, for example: sudo deploy/install-linux.sh --watcher HOST"
    fi
}

do_install() {
    local unit_src="${SCRIPT_DIR}/${SERVICE}.service"
    local bin_dir="${ROOT}/usr/local/bin"
    local unit_dir="${ROOT}/etc/systemd/system"
    local env_dir="${ROOT}/etc/default"
    local bin_dest="${bin_dir}/${SERVICE}"
    local unit_dest="${unit_dir}/${SERVICE}.service"
    local env_dest="${env_dir}/${SERVICE}"

    if [[ ! -f "$BINARY" ]]; then
        die "binary not found: ${BINARY}. Run 'cargo build --release' or give --binary PATH."
    fi
    if [[ ! -f "$unit_src" ]]; then
        die "unit file not found: ${unit_src}"
    fi

    run mkdir -p "$bin_dir" "$unit_dir" "$env_dir"
    install_bin "$BINARY" "$bin_dest"
    run install -m 0644 "$unit_src" "$unit_dest"

    {
        printf '# %s settings. deploy/install-linux.sh wrote this file.\n' "$SERVICE"
        printf '# A new run of the script replaces this file.\n'
        if [[ "$ROLE" == "agent" ]]; then
            if [[ -n "$WATCHER" ]]; then
                printf 'HOSTPULSE_WATCHER=%s\n' "$WATCHER"
            fi
            if [[ -n "$NAME" ]]; then
                printf 'HOSTPULSE_NAME=%s\n' "$NAME"
            fi
            if [[ -n "$INTERVAL_MS" ]]; then
                printf 'HOSTPULSE_INTERVAL_MS=%s\n' "$INTERVAL_MS"
            fi
            if (( ALL_TEMPS )); then
                printf 'HOSTPULSE_ALL_TEMPS=true\n'
            fi
            if [[ -n "$DISKS" ]]; then
                printf 'HOSTPULSE_DISKS=%s\n' "$DISKS"
            fi
            if [[ -n "$PLUGIN_DIR" ]]; then
                printf 'HOSTPULSE_PLUGIN_DIR=%s\n' "$PLUGIN_DIR"
            fi
            if [[ -n "$PLUGIN_DATA_DIR" ]]; then
                printf 'HOSTPULSE_PLUGIN_DATA_DIR=%s\n' "$PLUGIN_DATA_DIR"
            fi
            if [[ -n "$PLUGIN_INTERVAL_MS" ]]; then
                printf 'HOSTPULSE_PLUGIN_INTERVAL_MS=%s\n' "$PLUGIN_INTERVAL_MS"
            fi
            if [[ -n "$PLUGIN_TIMEOUT_MS" ]]; then
                printf 'HOSTPULSE_PLUGIN_TIMEOUT_MS=%s\n' "$PLUGIN_TIMEOUT_MS"
            fi
        else
            if [[ -n "$UDP" ]]; then
                printf 'HOSTPULSE_UDP=%s\n' "$UDP"
            fi
            if [[ -n "$HTTP" ]]; then
                printf 'HOSTPULSE_HTTP=%s\n' "$HTTP"
            fi
            if [[ -n "$HISTORY" ]]; then
                printf 'HOSTPULSE_HISTORY=%s\n' "$HISTORY"
            fi
            if [[ -n "$FORGET_AFTER" ]]; then
                printf 'HOSTPULSE_FORGET_AFTER=%s\n' "$FORGET_AFTER"
            fi
            if [[ -n "$PLUGIN_DIR" ]]; then
                printf 'HOSTPULSE_PLUGIN_DIR=%s\n' "$PLUGIN_DIR"
            fi
        fi
    } | write_file "$env_dest" 0644

    local dropin_dir="${unit_dir}/${SERVICE}.service.d"
    local group_dropin="${dropin_dir}/group.conf"
    if [[ "$ROLE" == "agent" && -n "$GROUP" ]]; then
        run mkdir -p "$dropin_dir"
        {
            printf '# Supplementary group set by deploy/install-linux.sh.\n'
            printf '[Service]\n'
            printf 'SupplementaryGroups=%s\n' "$GROUP"
        } | write_file "$group_dropin" 0644
    elif [[ -f "$group_dropin" ]]; then
        run rm -f "$group_dropin"
        if (( ! DRY_RUN )); then
            rmdir "$dropin_dir" 2>/dev/null || true
        fi
    fi

    run_svc systemctl daemon-reload
    run_svc systemctl enable "$SERVICE"
    run_svc systemctl restart "$SERVICE"

    if (( DRY_RUN )); then
        printf 'Dry run: no changes.\n'
    else
        printf '%s is installed.\n' "$SERVICE"
    fi
    printf 'Status: systemctl status %s\n' "$SERVICE"
    printf 'Log:    journalctl -u %s -f\n' "$SERVICE"
}

do_uninstall() {
    local unit_dest="${ROOT}/etc/systemd/system/${SERVICE}.service"
    local dropin_dir="${ROOT}/etc/systemd/system/${SERVICE}.service.d"
    local group_dropin="${dropin_dir}/group.conf"
    local env_dest="${ROOT}/etc/default/${SERVICE}"
    local bin_dest="${ROOT}/usr/local/bin/${SERVICE}"

    run_svc_ok systemctl disable --now "$SERVICE"
    run rm -f "$unit_dest" "$group_dropin" "$env_dest" "$bin_dest"
    if (( ! DRY_RUN )) && [[ -d "$dropin_dir" ]]; then
        rmdir "$dropin_dir" 2>/dev/null || true
    fi
    run_svc systemctl daemon-reload
    run_svc_ok systemctl reset-failed "$SERVICE"

    if (( DRY_RUN )); then
        printf 'Dry run: no changes.\n'
    else
        printf '%s is removed.\n' "$SERVICE"
    fi
}

main() {
    parse_args "$@"
    check_host
    if (( UNINSTALL )); then
        do_uninstall
    else
        do_install
    fi
}

main "$@"
