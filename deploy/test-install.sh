#!/usr/bin/env bash
# Test deploy/install-linux.sh and deploy/install-macos.sh without root.

set -euo pipefail

if [[ "$(id -u)" -eq 0 ]]; then
    printf 'test-install.sh: do not run the tests as root\n' >&2
    exit 1
fi

SCRIPT_DIR=$(cd "$(dirname "$0")" && pwd)
LINUX_SH="${SCRIPT_DIR}/install-linux.sh"
MACOS_SH="${SCRIPT_DIR}/install-macos.sh"

T=$(mktemp -d)
trap 'rm -rf "$T"' EXIT

mkdir -p "${T}/bin"
AGENT_BIN="${T}/bin/hostpulse-agent"
WATCHER_BIN="${T}/bin/hostpulse-watcher"
printf '#!/bin/sh\n' > "$AGENT_BIN"
printf '#!/bin/sh\n' > "$WATCHER_BIN"
chmod 0755 "$AGENT_BIN" "$WATCHER_BIN"

PASS=0
FAIL=0
OUT=""

ok() {
    local name=$1
    PASS=$((PASS + 1))
    printf 'ok   %s\n' "$name"
}

fail() {
    local name=$1
    local detail=$2
    FAIL=$((FAIL + 1))
    printf 'FAIL %s: %s\n' "$name" "$detail"
    if [[ -n "$OUT" ]]; then
        printf '%s\n' "$OUT" | sed -n '1,40p'
    fi
}

check() {
    local name=$1
    local want=$2
    shift 2
    local rc
    set +e
    OUT=$("$@" 2>&1)
    rc=$?
    set -e
    if [[ "$rc" -eq "$want" ]]; then
        ok "$name"
    else
        fail "$name" "expected exit ${want}, got ${rc}"
    fi
}

has() {
    local name=$1
    local text=$2
    if grep -qF -- "$text" <<< "$OUT"; then
        ok "$name"
    else
        fail "$name" "text not found: ${text}"
    fi
}

lacks() {
    local name=$1
    local text=$2
    if grep -qF -- "$text" <<< "$OUT"; then
        fail "$name" "unexpected text: ${text}"
    else
        ok "$name"
    fi
}

check_usage_error() {
    local name=$1
    shift
    check "$name" 2 "$@"
    has "${name} error text" "error:"
}

# Static checks

if command -v shellcheck >/dev/null 2>&1; then
    check "static shellcheck install-linux.sh" 0 shellcheck "$LINUX_SH"
    check "static shellcheck install-macos.sh" 0 shellcheck "$MACOS_SH"
    check "static shellcheck test-install.sh" 0 shellcheck "${SCRIPT_DIR}/test-install.sh"
else
    printf 'skip shellcheck: not installed\n'
fi

check "static bash -n install-linux.sh" 0 bash -n "$LINUX_SH"
check "static bash -n install-macos.sh" 0 bash -n "$MACOS_SH"

OUT=""
if [[ -x "$LINUX_SH" ]]; then
    ok "static install-linux.sh executable"
else
    fail "static install-linux.sh executable" "file is not executable"
fi
if [[ -x "$MACOS_SH" ]]; then
    ok "static install-macos.sh executable"
else
    fail "static install-macos.sh executable" "file is not executable"
fi

check "static install-macos.sh bash 3.2 syntax" 1 \
    grep -nE '\[@\]|\[\*\]|declare -A|mapfile|readarray|,,|\^\^|=~|sed -i|readlink -f|realpath' "$MACOS_SH"

# Linux, agent role

check "linux agent dry-run full" 0 \
    bash "$LINUX_SH" --dry-run --watcher wh --name n1 --interval-ms 500 --all-temps \
    --disk / --disk /home/alice/data:/data --group storage \
    --plugin-dir /etc/hostpulse/plugins --plugin-data-dir /run/hostpulse/data \
    --plugin-interval-ms 3000 --plugin-timeout-ms 1500 --binary "$AGENT_BIN"
has "linux agent dry-run watcher" "HOSTPULSE_WATCHER=wh"
has "linux agent dry-run name" "HOSTPULSE_NAME=n1"
has "linux agent dry-run interval" "HOSTPULSE_INTERVAL_MS=500"
has "linux agent dry-run all-temps" "HOSTPULSE_ALL_TEMPS=true"
has "linux agent dry-run disks" "HOSTPULSE_DISKS=/,/home/alice/data:/data"
has "linux agent dry-run group" "SupplementaryGroups=storage"
has "linux agent dry-run plugin-dir" "HOSTPULSE_PLUGIN_DIR=/etc/hostpulse/plugins"
has "linux agent dry-run plugin-data-dir" "HOSTPULSE_PLUGIN_DATA_DIR=/run/hostpulse/data"
has "linux agent dry-run plugin-interval" "HOSTPULSE_PLUGIN_INTERVAL_MS=3000"
has "linux agent dry-run plugin-timeout" "HOSTPULSE_PLUGIN_TIMEOUT_MS=1500"
has "linux agent dry-run daemon-reload" "systemctl daemon-reload"
has "linux agent dry-run enable" "systemctl enable hostpulse-agent"
has "linux agent dry-run restart" "systemctl restart hostpulse-agent"
has "linux agent dry-run summary" "Dry run: no changes."
has "linux agent dry-run status" "systemctl status hostpulse-agent"
has "linux agent dry-run journalctl" "journalctl -u hostpulse-agent"

check "linux agent dry-run minimal" 0 \
    bash "$LINUX_SH" --dry-run --watcher wh --binary "$AGENT_BIN"
lacks "linux agent dry-run minimal lacks name" "HOSTPULSE_NAME"

check "linux agent dry-run with root" 0 \
    bash "$LINUX_SH" --dry-run --root "${T}/empty" --watcher wh --binary "$AGENT_BIN"
OUT=""
if [[ ! -e "${T}/empty" ]] || [[ -z "$(ls -A "${T}/empty")" ]]; then
    ok "linux agent dry-run writes nothing"
else
    fail "linux agent dry-run writes nothing" "${T}/empty is not empty"
fi

check "linux agent root install" 0 \
    bash "$LINUX_SH" --root "${T}/r1" --watcher wh --name n1 --binary "$AGENT_BIN"
has "linux agent root skipped" "(skipped: --root)"

OUT=""
if [[ -x "${T}/r1/usr/local/bin/hostpulse-agent" ]]; then
    ok "linux agent root binary executable"
else
    fail "linux agent root binary executable" "binary is not executable"
fi

check "linux agent root unit cmp" 0 \
    cmp "${T}/r1/etc/systemd/system/hostpulse-agent.service" "${SCRIPT_DIR}/hostpulse-agent.service"

if cmp -s "${T}/r1/etc/default/hostpulse-agent" - <<'EOF'
# hostpulse-agent settings. deploy/install-linux.sh wrote this file.
# A new run of the script replaces this file.
HOSTPULSE_WATCHER=wh
HOSTPULSE_NAME=n1
EOF
then
    ok "linux agent root env exact"
else
    OUT=$(cat "${T}/r1/etc/default/hostpulse-agent")
    fail "linux agent root env exact" "env file does not match expected content"
fi

OUT=$(find "${T}/r1" -name '*.new')
if [[ -z "$OUT" ]]; then
    ok "linux agent root no .new"
else
    fail "linux agent root no .new" "temporary .new files remain"
fi

check "linux agent root second run" 0 \
    bash "$LINUX_SH" --root "${T}/r1" --watcher wh2 --name n2 --group storage --binary "$AGENT_BIN"
OUT=$(cat "${T}/r1/etc/default/hostpulse-agent")
has "linux agent second run watcher" "HOSTPULSE_WATCHER=wh2"
has "linux agent second run name" "HOSTPULSE_NAME=n2"
lacks "linux agent second run old name" "n1"
OUT=$(cat "${T}/r1/etc/systemd/system/hostpulse-agent.service.d/group.conf")
has "linux agent second run group dropin" "SupplementaryGroups=storage"

check "linux agent root third run clears group" 0 \
    bash "$LINUX_SH" --root "${T}/r1" --watcher wh2 --name n2 --binary "$AGENT_BIN"
OUT=""
if [[ ! -e "${T}/r1/etc/systemd/system/hostpulse-agent.service.d/group.conf" ]]; then
    ok "linux agent third run removes group dropin"
else
    fail "linux agent third run removes group dropin" "group.conf still exists"
fi

check "linux agent root uninstall" 0 \
    bash "$LINUX_SH" --uninstall --root "${T}/r1"
OUT=""
if [[ ! -e "${T}/r1/usr/local/bin/hostpulse-agent" ]] \
    && [[ ! -e "${T}/r1/etc/systemd/system/hostpulse-agent.service" ]] \
    && [[ ! -e "${T}/r1/etc/default/hostpulse-agent" ]]; then
    ok "linux agent root uninstall files removed"
else
    fail "linux agent root uninstall files removed" "installed files still exist"
fi

check "linux agent dry-run uninstall" 0 \
    bash "$LINUX_SH" --uninstall --dry-run
has "linux agent uninstall disable" "systemctl disable --now hostpulse-agent"
has "linux agent uninstall rm" "rm -f"
has "linux agent uninstall daemon-reload" "systemctl daemon-reload"

# Linux, watcher role

check "linux watcher dry-run full" 0 \
    bash "$LINUX_SH" --role watcher --dry-run \
    --udp 0.0.0.0:47531 --http 127.0.0.1:47530 --history 5m --forget-after 2h \
    --plugin-dir /etc/hostpulse/watcher-plugins \
    --binary "$WATCHER_BIN"
has "linux watcher dry-run udp" "HOSTPULSE_UDP=0.0.0.0:47531"
has "linux watcher dry-run http" "HOSTPULSE_HTTP=127.0.0.1:47530"
has "linux watcher dry-run history" "HOSTPULSE_HISTORY=5m"
has "linux watcher dry-run forget-after" "HOSTPULSE_FORGET_AFTER=2h"
has "linux watcher dry-run plugin-dir" "HOSTPULSE_PLUGIN_DIR=/etc/hostpulse/watcher-plugins"
has "linux watcher dry-run restart" "systemctl restart hostpulse-watcher"

check "linux watcher dry-run minimal" 0 \
    bash "$LINUX_SH" --role watcher --dry-run --binary "$WATCHER_BIN"

check "linux watcher root install" 0 \
    bash "$LINUX_SH" --role watcher --root "${T}/r2" --binary "$WATCHER_BIN"
check "linux watcher root unit cmp" 0 \
    cmp "${T}/r2/etc/systemd/system/hostpulse-watcher.service" "${SCRIPT_DIR}/hostpulse-watcher.service"
OUT=""
if [[ -f "${T}/r2/etc/default/hostpulse-watcher" ]]; then
    ok "linux watcher root env exists"
else
    fail "linux watcher root env exists" "env file not found"
fi

check "linux watcher root uninstall" 0 \
    bash "$LINUX_SH" --role watcher --uninstall --root "${T}/r2"
OUT=""
if [[ ! -e "${T}/r2/usr/local/bin/hostpulse-watcher" ]] \
    && [[ ! -e "${T}/r2/etc/systemd/system/hostpulse-watcher.service" ]] \
    && [[ ! -e "${T}/r2/etc/default/hostpulse-watcher" ]]; then
    ok "linux watcher root uninstall files removed"
else
    fail "linux watcher root uninstall files removed" "watcher files still exist"
fi

# Linux, usage errors

check_usage_error "linux err no watcher" \
    bash "$LINUX_SH" --dry-run --binary "$AGENT_BIN"
check_usage_error "linux err watcher space" \
    bash "$LINUX_SH" --dry-run --binary "$AGENT_BIN" --watcher 'a b'
check_usage_error "linux err watcher dquote" \
    bash "$LINUX_SH" --dry-run --binary "$AGENT_BIN" --watcher 'a"b'
check_usage_error "linux err watcher squote" \
    bash "$LINUX_SH" --dry-run --binary "$AGENT_BIN" --watcher "a'b"
check_usage_error "linux err watcher lt" \
    bash "$LINUX_SH" --dry-run --binary "$AGENT_BIN" --watcher 'a<b'
check_usage_error "linux err watcher gt" \
    bash "$LINUX_SH" --dry-run --binary "$AGENT_BIN" --watcher 'a>b'
check_usage_error "linux err watcher amp" \
    bash "$LINUX_SH" --dry-run --binary "$AGENT_BIN" --watcher 'a&b'
check_usage_error "linux err watcher dollar" \
    bash "$LINUX_SH" --dry-run --binary "$AGENT_BIN" --watcher "a\$b"
check_usage_error "linux err watcher backslash" \
    bash "$LINUX_SH" --dry-run --binary "$AGENT_BIN" --watcher 'a\b'
check_usage_error "linux err watcher newline" \
    bash "$LINUX_SH" --dry-run --binary "$AGENT_BIN" --watcher $'a\nb'
check_usage_error "linux err watcher tab" \
    bash "$LINUX_SH" --dry-run --binary "$AGENT_BIN" --watcher $'a\tb'
check_usage_error "linux err name space" \
    bash "$LINUX_SH" --dry-run --binary "$AGENT_BIN" --watcher wh --name 'x y'
check_usage_error "linux err interval 249" \
    bash "$LINUX_SH" --dry-run --binary "$AGENT_BIN" --watcher wh --interval-ms 249
check_usage_error "linux err interval abc" \
    bash "$LINUX_SH" --dry-run --binary "$AGENT_BIN" --watcher wh --interval-ms abc
check_usage_error "linux err interval float" \
    bash "$LINUX_SH" --dry-run --binary "$AGENT_BIN" --watcher wh --interval-ms 1.5
check_usage_error "linux err interval empty" \
    bash "$LINUX_SH" --dry-run --binary "$AGENT_BIN" --watcher wh --interval-ms ''
check_usage_error "linux err interval 10 digits" \
    bash "$LINUX_SH" --dry-run --binary "$AGENT_BIN" --watcher wh --interval-ms 1234567890
check_usage_error "linux err bogus option" \
    bash "$LINUX_SH" --bogus
check_usage_error "linux err watcher no value" \
    bash "$LINUX_SH" --watcher
check_usage_error "linux err name dash value" \
    bash "$LINUX_SH" --watcher wh --name --all-temps
check_usage_error "linux err role foo" \
    bash "$LINUX_SH" --role foo
check_usage_error "linux err watcher role with watcher opt" \
    bash "$LINUX_SH" --role watcher --watcher wh
check_usage_error "linux err watcher role with plugin-data-dir" \
    bash "$LINUX_SH" --role watcher --plugin-data-dir /run/hostpulse
check_usage_error "linux err watcher role with disk" \
    bash "$LINUX_SH" --role watcher --disk /
check_usage_error "linux err watcher role with group" \
    bash "$LINUX_SH" --role watcher --group storage
check_usage_error "linux err disk relative" \
    bash "$LINUX_SH" --dry-run --binary "$AGENT_BIN" --watcher wh --disk data
check_usage_error "linux err disk empty label" \
    bash "$LINUX_SH" --dry-run --binary "$AGENT_BIN" --watcher wh --disk /data:
check_usage_error "linux err disk comma" \
    bash "$LINUX_SH" --dry-run --binary "$AGENT_BIN" --watcher wh --disk /,/data
check_usage_error "linux err plugin-interval-ms 249" \
    bash "$LINUX_SH" --dry-run --binary "$AGENT_BIN" --watcher wh --plugin-interval-ms 249
check_usage_error "linux err plugin-timeout-ms 99" \
    bash "$LINUX_SH" --dry-run --binary "$AGENT_BIN" --watcher wh --plugin-timeout-ms 99
check_usage_error "linux err uninstall with plugin-dir" \
    bash "$LINUX_SH" --uninstall --plugin-dir /etc/hostpulse/plugins
check_usage_error "linux err agent role with udp opt" \
    bash "$LINUX_SH" --watcher wh --udp 0.0.0.0:1
check_usage_error "linux err watcher history space" \
    bash "$LINUX_SH" --role watcher --history '5 m'
check_usage_error "linux err uninstall with name" \
    bash "$LINUX_SH" --uninstall --name n1
check_usage_error "linux err root relative" \
    bash "$LINUX_SH" --root rel/path --watcher wh --binary "$AGENT_BIN"
check_usage_error "linux err root slash" \
    bash "$LINUX_SH" --root / --watcher wh --binary "$AGENT_BIN"

check "linux agent interval 250 boundary" 0 \
    bash "$LINUX_SH" --dry-run --watcher wh --interval-ms 250 --binary "$AGENT_BIN"

# Linux, environment errors

check "linux err binary not found" 1 \
    bash "$LINUX_SH" --dry-run --watcher wh --binary "${T}/nothing"
has "linux err binary not found text" "binary not found"

check "linux err non-root real run" 1 \
    bash "$LINUX_SH" --watcher wh --binary "$AGENT_BIN"
if [[ "$(uname -s)" == "Linux" ]] && command -v systemctl >/dev/null 2>&1; then
    has "linux err non-root text" "as root"
else
    has "linux err systemd text" "Linux with systemd"
fi

# macOS script (run on Linux)

check "macos dry-run full" 0 \
    bash "$MACOS_SH" --dry-run --watcher wh:47531 --name m1 --interval-ms 500 --all-temps \
    --disk / --disk /Volumes/Work:Work \
    --plugin-dir /usr/local/etc/hostpulse/plugins \
    --plugin-data-dir /usr/local/var/hostpulse/data \
    --plugin-interval-ms 3000 --plugin-timeout-ms 1500 --binary "$AGENT_BIN"
has "macos dry-run label" "<string>dev.hostpulse.agent</string>"
has "macos dry-run watcher flag" "<string>--watcher</string>"
has "macos dry-run watcher val" "<string>wh:47531</string>"
has "macos dry-run name flag" "<string>--name</string>"
has "macos dry-run name val" "<string>m1</string>"
has "macos dry-run interval flag" "<string>--interval-ms</string>"
has "macos dry-run interval val" "<string>500</string>"
has "macos dry-run all-temps" "<string>--all-temps</string>"
has "macos dry-run disk flag" "<string>--disk</string>"
has "macos dry-run disk root" "<string>/</string>"
has "macos dry-run disk work" "<string>/Volumes/Work:Work</string>"
has "macos dry-run plugin-dir flag" "<string>--plugin-dir</string>"
has "macos dry-run plugin-dir val" "<string>/usr/local/etc/hostpulse/plugins</string>"
has "macos dry-run plugin-data-dir flag" "<string>--plugin-data-dir</string>"
has "macos dry-run plugin-data-dir val" "<string>/usr/local/var/hostpulse/data</string>"
has "macos dry-run plugin-interval flag" "<string>--plugin-interval-ms</string>"
has "macos dry-run plugin-interval val" "<string>3000</string>"
has "macos dry-run plugin-timeout flag" "<string>--plugin-timeout-ms</string>"
has "macos dry-run plugin-timeout val" "<string>1500</string>"
has "macos dry-run user" "<string>nobody</string>"
has "macos dry-run log path" "/var/log/hostpulse-agent.log"
has "macos dry-run bootout" "launchctl bootout system/dev.hostpulse.agent"
has "macos dry-run bootstrap" "launchctl bootstrap system /Library/LaunchDaemons/dev.hostpulse.agent.plist"
has "macos dry-run chown" "chown nobody"
has "macos dry-run print" "launchctl print system/dev.hostpulse.agent"

check "macos dry-run minimal" 0 \
    bash "$MACOS_SH" --dry-run --watcher wh --binary "$AGENT_BIN"
lacks "macos dry-run minimal lacks name" "<string>--name</string>"
lacks "macos dry-run minimal lacks all-temps" "<string>--all-temps</string>"

check "macos root install" 0 \
    bash "$MACOS_SH" --root "${T}/m1" --watcher wh --name m1 --binary "$AGENT_BIN"
MACOS_PLIST="${T}/m1/Library/LaunchDaemons/dev.hostpulse.agent.plist"
OUT=""
if [[ -f "$MACOS_PLIST" ]] \
    && [[ -x "${T}/m1/usr/local/bin/hostpulse-agent" ]] \
    && [[ -f "${T}/m1/var/log/hostpulse-agent.log" ]]; then
    ok "macos root files exist"
else
    fail "macos root files exist" "expected plist, binary, and log"
fi

if command -v xmllint >/dev/null 2>&1; then
    check "macos root plist xmllint" 0 xmllint --noout "$MACOS_PLIST"
else
    printf 'skip xmllint: not installed\n'
fi

OUT=$(cat "$MACOS_PLIST")
has "macos root plist name m1" "<string>m1</string>"
has "macos root plist normal priority" "<string>Interactive</string>"

OUT=$(find "${T}/m1" -name '*.new')
if [[ -z "$OUT" ]]; then
    ok "macos root no .new"
else
    fail "macos root no .new" "temporary .new files remain"
fi

check "macos root second run" 0 \
    bash "$MACOS_SH" --root "${T}/m1" --watcher wh --name m2 --binary "$AGENT_BIN"
OUT=$(cat "$MACOS_PLIST")
has "macos second run name m2" "m2"
lacks "macos second run old name m1" "m1"

check "macos root uninstall" 0 \
    bash "$MACOS_SH" --uninstall --root "${T}/m1"
OUT=""
if [[ ! -e "$MACOS_PLIST" ]] \
    && [[ ! -e "${T}/m1/usr/local/bin/hostpulse-agent" ]] \
    && [[ ! -e "${T}/m1/var/log/hostpulse-agent.log" ]]; then
    ok "macos root uninstall files removed"
else
    fail "macos root uninstall files removed" "installed files still exist"
fi

check "macos dry-run uninstall" 0 \
    bash "$MACOS_SH" --uninstall --dry-run
has "macos uninstall bootout" "launchctl bootout system/dev.hostpulse.agent"

# macOS, usage errors

check_usage_error "macos err no watcher" \
    bash "$MACOS_SH" --dry-run --binary "$AGENT_BIN"
check_usage_error "macos err watcher lt" \
    bash "$MACOS_SH" --dry-run --binary "$AGENT_BIN" --watcher 'a<b'
check_usage_error "macos err watcher amp" \
    bash "$MACOS_SH" --dry-run --binary "$AGENT_BIN" --watcher 'a&b'
check_usage_error "macos err name space" \
    bash "$MACOS_SH" --dry-run --binary "$AGENT_BIN" --watcher wh --name 'x y'
check_usage_error "macos err interval 100" \
    bash "$MACOS_SH" --dry-run --binary "$AGENT_BIN" --watcher wh --interval-ms 100
check_usage_error "macos err role option" \
    bash "$MACOS_SH" --role watcher
check_usage_error "macos err uninstall with watcher" \
    bash "$MACOS_SH" --uninstall --watcher wh
check_usage_error "macos err plugin-timeout-ms 50" \
    bash "$MACOS_SH" --dry-run --binary "$AGENT_BIN" --watcher wh --plugin-timeout-ms 50
check_usage_error "macos err uninstall with plugin-dir" \
    bash "$MACOS_SH" --uninstall --plugin-dir /tmp/p
check_usage_error "macos err disk relative" \
    bash "$MACOS_SH" --dry-run --binary "$AGENT_BIN" --watcher wh --disk Work
check_usage_error "macos err uninstall with disk" \
    bash "$MACOS_SH" --uninstall --disk /

# macOS, environment errors

check "macos err binary not found" 1 \
    bash "$MACOS_SH" --dry-run --watcher wh --binary "${T}/nothing"

check "macos err real run on linux" 1 \
    bash "$MACOS_SH" --watcher wh --binary "$AGENT_BIN"
has "macos err real run text" "macOS"

printf '%d passed, %d failed\n' "$PASS" "$FAIL"
if (( FAIL > 0 )); then
    exit 1
fi
