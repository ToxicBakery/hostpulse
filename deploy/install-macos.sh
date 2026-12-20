#!/usr/bin/env bash
# Install or remove hostpulse-agent as a launchd daemon on macOS.
#
# Examples:
#   sudo deploy/install-macos.sh --watcher dash.example.net --name mac1
#   sudo deploy/install-macos.sh --uninstall

set -euo pipefail

SCRIPT_DIR=$(cd "$(dirname "$0")" && pwd)
REPO_ROOT=$(cd "$SCRIPT_DIR/.." && pwd)

LABEL="dev.hostpulse.agent"
SERVICE="hostpulse-agent"
UNINSTALL=0
WATCHER=""
NAME=""
INTERVAL_MS=""
ALL_TEMPS=0
DISK_ARGS=""
PLUGIN_DIR=""
PLUGIN_DATA_DIR=""
PLUGIN_INTERVAL_MS=""
PLUGIN_TIMEOUT_MS=""
BINARY=""
DRY_RUN=0
ROOT=""

usage() {
    cat <<'EOF'
Usage: deploy/install-macos.sh [OPTIONS]

Install or remove hostpulse-agent as a launchd daemon on macOS.

Options:
  --watcher HOST[:PORT]  Set the watcher address (required for install).
  --name NAME            Set the host name on the dashboard.
  --interval-ms N        Set the send interval in milliseconds (minimum 250).
  --all-temps            Send all temperature sensors.
  --disk MOUNT[:LABEL]   Track this disk mount point (repeat for more disks).
  --plugin-dir DIR       Set the directory of executable plugins.
  --plugin-data-dir DIR  Set the directory of drop-in JSON data files.
  --plugin-interval-ms N Set the executable plugin interval in ms (minimum 250).
  --plugin-timeout-ms N  Set the executable plugin timeout in ms (minimum 100).
  --binary PATH          Use this binary instead of target/release/hostpulse-agent.
  --uninstall            Stop and remove the daemon and its files.
  --dry-run              Print each action. Make no changes.
  --root DIR             Use DIR as the root path. Skip launchctl and chown.
  -h, --help             Show this help text.

Examples:
  sudo deploy/install-macos.sh --watcher dash.example.net --name mac1
  sudo deploy/install-macos.sh --uninstall
EOF
}

die_usage() {
    printf 'install-macos.sh: error: %s\n' "$*" >&2
    printf "Run 'install-macos.sh --help' for the options.\n" >&2
    exit 2
}

die() {
    printf 'install-macos.sh: error: %s\n' "$*" >&2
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
    case "$val" in
        *:)
            die_usage "--disk: the label after : must not be empty"
            ;;
    esac
}

check_min_ms() {
    local opt=$1
    local val=$2
    local min=$3
    case "$val" in
        "" | *[!0-9]*)
            die_usage "${opt}: the value must be an integer of ${min} or more"
            ;;
    esac
    if (( ${#val} > 9 )) || (( 10#$val < min )); then
        die_usage "${opt}: the value must be an integer of ${min} or more"
    fi
}

parse_args() {
    local root_val
    while (( $# > 0 )); do
        case "$1" in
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
                DISK_ARGS="${DISK_ARGS}$(printf '\n    <string>--disk</string>\n    <string>%s</string>' "$2")"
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
            --binary)
                if (( $# < 2 )) || [[ "$2" == -* ]] || [[ -z "$2" ]]; then
                    die_usage "option $1 needs a value"
                fi
                BINARY=$2
                shift 2
                ;;
            --uninstall)
                UNINSTALL=1
                shift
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
        if [[ -n "$DISK_ARGS" ]]; then
            die_usage "--uninstall does not take --disk"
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
        return 0
    fi

    if [[ -z "$WATCHER" ]]; then
        die_usage "--watcher is required"
    fi

    if [[ -z "$BINARY" ]]; then
        BINARY="${REPO_ROOT}/target/release/${SERVICE}"
    fi
}

check_host() {
    if (( DRY_RUN )) || [[ -n "$ROOT" ]]; then
        return 0
    fi
    if [[ "$(uname -s)" != "Darwin" ]]; then
        die "this script is for macOS"
    fi
    if [[ "$(id -u)" -ne 0 ]]; then
        die "run this script as root, for example: sudo deploy/install-macos.sh --watcher HOST"
    fi
}

# Put the log in /var/log, not /tmp. Another user can create a symlink in
# world-writable /tmp, and macOS removes old files in /tmp.
plist_text() {
    local extra_args=""
    local nl=$'\n'
    if [[ -n "$NAME" ]]; then
        extra_args="${extra_args}${nl}    <string>--name</string>${nl}    <string>${NAME}</string>"
    fi
    if [[ -n "$INTERVAL_MS" ]]; then
        extra_args="${extra_args}${nl}    <string>--interval-ms</string>${nl}    <string>${INTERVAL_MS}</string>"
    fi
    if (( ALL_TEMPS )); then
        extra_args="${extra_args}${nl}    <string>--all-temps</string>"
    fi
    if [[ -n "$DISK_ARGS" ]]; then
        extra_args="${extra_args}${DISK_ARGS}"
    fi
    if [[ -n "$PLUGIN_DIR" ]]; then
        extra_args="${extra_args}${nl}    <string>--plugin-dir</string>${nl}    <string>${PLUGIN_DIR}</string>"
    fi
    if [[ -n "$PLUGIN_DATA_DIR" ]]; then
        extra_args="${extra_args}${nl}    <string>--plugin-data-dir</string>${nl}    <string>${PLUGIN_DATA_DIR}</string>"
    fi
    if [[ -n "$PLUGIN_INTERVAL_MS" ]]; then
        extra_args="${extra_args}${nl}    <string>--plugin-interval-ms</string>${nl}    <string>${PLUGIN_INTERVAL_MS}</string>"
    fi
    if [[ -n "$PLUGIN_TIMEOUT_MS" ]]; then
        extra_args="${extra_args}${nl}    <string>--plugin-timeout-ms</string>${nl}    <string>${PLUGIN_TIMEOUT_MS}</string>"
    fi
    cat <<EOF
<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>Label</key>
  <string>${LABEL}</string>
  <key>ProgramArguments</key>
  <array>
    <string>/usr/local/bin/hostpulse-agent</string>
    <string>--watcher</string>
    <string>${WATCHER}</string>${extra_args}
  </array>
  <key>UserName</key>
  <string>nobody</string>
  <key>RunAtLoad</key>
  <true/>
  <key>KeepAlive</key>
  <true/>
  <key>ThrottleInterval</key>
  <integer>5</integer>
  <key>Nice</key>
  <integer>10</integer>
  <key>ProcessType</key>
  <string>Background</string>
  <key>StandardOutPath</key>
  <string>/var/log/hostpulse-agent.log</string>
  <key>StandardErrorPath</key>
  <string>/var/log/hostpulse-agent.log</string>
</dict>
</plist>
EOF
}

# Wait until launchd removes the old job so bootstrap does not fail.
wait_for_unload() {
    local i=0
    if (( DRY_RUN )) || [[ -n "$ROOT" ]]; then
        return 0
    fi
    while (( i < 10 )); do
        if ! launchctl print "system/${LABEL}" >/dev/null 2>&1; then
            return 0
        fi
        sleep 1
        i=$((i + 1))
    done
}

do_install() {
    local bin_dir="${ROOT}/usr/local/bin"
    local plist_dir="${ROOT}/Library/LaunchDaemons"
    local log_dir="${ROOT}/var/log"
    local bin_dest="${bin_dir}/${SERVICE}"
    local plist_dest="${plist_dir}/${LABEL}.plist"
    local log_dest="${log_dir}/${SERVICE}.log"

    if [[ ! -f "$BINARY" ]]; then
        die "binary not found: ${BINARY}. Run 'cargo build --release' or give --binary PATH."
    fi

    run_svc_ok launchctl bootout "system/${LABEL}"
    wait_for_unload

    run mkdir -p "$bin_dir" "$plist_dir" "$log_dir"
    install_bin "$BINARY" "$bin_dest"
    plist_text | write_file "$plist_dest" 0644

    if (( ! DRY_RUN )) && [[ -z "$ROOT" ]] && command -v plutil >/dev/null 2>&1; then
        run plutil -lint "$plist_dest"
    fi

    run touch "$log_dest"
    run chmod 0644 "$log_dest"
    run_svc chown nobody "$log_dest"

    run_svc launchctl enable "system/${LABEL}"
    run_svc launchctl bootstrap system "$plist_dest"

    if (( DRY_RUN )); then
        printf 'Dry run: no changes.\n'
    else
        printf '%s is installed.\n' "$SERVICE"
    fi
    printf 'Status: launchctl print system/%s\n' "$LABEL"
    printf 'Log:    tail -f /var/log/%s.log\n' "$SERVICE"
}

do_uninstall() {
    local plist_dest="${ROOT}/Library/LaunchDaemons/${LABEL}.plist"
    local bin_dest="${ROOT}/usr/local/bin/${SERVICE}"
    local log_dest="${ROOT}/var/log/${SERVICE}.log"

    run_svc_ok launchctl bootout "system/${LABEL}"
    run rm -f "$plist_dest" "$bin_dest" "$log_dest"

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
