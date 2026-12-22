# hostpulse

hostpulse shows live CPU, memory, swap, disk space and CPU temperature data
from a set of Linux and macOS hosts on one web page. It keeps no data on disk
and has no login.

![The hostpulse dashboard with five host cards](docs/dashboard.png)

The screenshot shows five demo hosts. The Box Locks section on each card comes
from a plugin (see [Plugins](#plugins)).

hostpulse has two programs:

- **`hostpulse-agent`** runs on each monitored host. At each interval (default
  1 second), it reads the metrics and sends one UDP datagram to the watcher.
  It keeps no connection state. If the watcher stops, the datagrams are lost
  and the agent continues.
- **`hostpulse-watcher`** runs on the dashboard host. It receives the
  datagrams, keeps a short history in memory (default 1 minute), and serves
  the dashboard. The dashboard gets the data over a WebSocket.

The design comes from [Beszel](https://github.com/henrygd/beszel), but the
data flow is different. In Beszel, the hub asks the agent for data. In
hostpulse, the agent pushes the data, and the watcher only listens.

## Metrics

| Metric | Source |
| --- | --- |
| CPU usage, total and for each logical CPU (hardware thread) | `sysinfo` |
| Physical core count and load averages | `sysinfo` |
| Memory used and total | `sysinfo` (Linux: total minus available) |
| Swap used and total | `sysinfo` |
| Disk space used and total for each local fixed filesystem | `sysinfo` disks |
| CPU temperature, highest CPU sensor and each CPU sensor | `sysinfo` components |

The agent selects the CPU temperature sensors by label:

- Linux (hwmon): `coretemp`, `k10temp`, `zenpower`, `cpu_thermal`, and labels
  with `Tctl`, `Tdie`, `Tccd` or `Package id`.
- Intel Mac (SMC): `PECI CPU` and `CPU Proximity`.
- Apple silicon (IOHID): `pACC MTR` and `eACC MTR` (performance and
  efficiency core clusters) and `PMU tdie`.

Use `--all-temps` to send all sensors. The agent prints the sensors that it
selected when it starts.

The agent reports local fixed filesystems and ignores boot helper partitions
(`/boot`, `/efi`), removable or temporary media (such as USB drives, SD cards,
optical discs, disk images, network mounts, virtual filesystems, and phone
storage). On Linux, the agent checks the mount path, the filesystem type, and
the block device tree in `/sys/class/block`. On macOS, the agent uses
CoreFoundation volume properties and ignores `/System/Volumes`. Use `--disk`
(`HOSTPULSE_DISKS`) to select specific mount points and optional display labels
(for example `--disk / --disk /home/alice/data:/data`).
The agent prints the selected disks when it starts.

## Build

You need Rust 1.85 or later.

```sh
cargo build --release
# target/release/hostpulse-agent
# target/release/hostpulse-watcher
```

Build the macOS agent on a Mac. To make one binary for Apple silicon and Intel:

```sh
rustup target add aarch64-apple-darwin x86_64-apple-darwin
cargo build --release -p agent --target aarch64-apple-darwin
cargo build --release -p agent --target x86_64-apple-darwin
lipo -create -output hostpulse-agent \
  target/aarch64-apple-darwin/release/hostpulse-agent \
  target/x86_64-apple-darwin/release/hostpulse-agent
```

## Run

On the dashboard host:

```sh
hostpulse-watcher            # UDP 0.0.0.0:47531, dashboard http://<host>:47530
```

On each monitored host:

```sh
hostpulse-agent --watcher <dashboard host>
```

Open `http://<dashboard host>:47530` in a browser.

## Options

Each option also has an environment variable.

### `hostpulse-agent`

| Option | Variable | Default | Description |
| --- | --- | --- | --- |
| `-w, --watcher` | `HOSTPULSE_WATCHER` | (required) | Watcher host, `HOST` or `HOST:PORT`. The default port is 47531. |
| `-i, --interval-ms` | `HOSTPULSE_INTERVAL_MS` | 1000 | Send interval. The minimum is 250. |
| `-n, --name` | `HOSTPULSE_NAME` | host name | Name on the dashboard. Each host must have a different name. |
| `--all-temps` | `HOSTPULSE_ALL_TEMPS` | off | Send all temperature sensors. |
| `--disk` | `HOSTPULSE_DISKS` | auto | Mount point to report, as `MOUNT` or `MOUNT:LABEL`. Repeat or separate with commas. |
| `--plugin-dir` | `HOSTPULSE_PLUGIN_DIR` | none | Directory of executable client plugins. |
| `--plugin-data-dir` | `HOSTPULSE_PLUGIN_DATA_DIR` | none | Directory of drop-in `<tag>.json` data files. |
| `--plugin-interval-ms` | `HOSTPULSE_PLUGIN_INTERVAL_MS` | 5000 | Interval to run executable plugins. The minimum is 250. |
| `--plugin-timeout-ms` | `HOSTPULSE_PLUGIN_TIMEOUT_MS` | 2000 | Timeout for one executable plugin run. The minimum is 100. |
| `--verbose` | | off | Print each report. |

The agent resolves the watcher name again each 60 reports and after a send
error, so a DNS change does not stop the reports.

### `hostpulse-watcher`

| Option | Variable | Default | Description |
| --- | --- | --- | --- |
| `--udp` | `HOSTPULSE_UDP` | `0.0.0.0:47531` | UDP address for the reports. |
| `--http` | `HOSTPULSE_HTTP` | `0.0.0.0:47530` | HTTP address for the dashboard. |
| `--history` | `HOSTPULSE_HISTORY` | `1m` | History to keep in memory, for example `90s`, `5m` or `1h`. |
| `--forget-after` | `HOSTPULSE_FORGET_AFTER` | `1h` | Remove a host that sent nothing for this time. |
| `--plugin-dir` | `HOSTPULSE_PLUGIN_DIR` | none | Directory of dashboard plugin `.js` and `.css` files. |

## Dashboard

- One card for each host, with the status (Live or Offline), the OS, the
  address and the uptime.
- CPU, memory, swap and CPU temperature values with meters.
- A line chart of CPU, memory and swap usage, and a line chart of the CPU
  temperature, over the history window. Move the pointer over a chart to see
  the values.
- A cell for each logical CPU. The color shows the current usage. Move the
  pointer over a cell to see the value.
- Disk space used and total for each local fixed filesystem with a meter.

A host shows as Offline when it misses about four reports. The card stays
until the `--forget-after` time.

## Plugins

External tools can send tagged JSON data from each host and render that data on
the host card in the watcher. See `examples/plugins/` for a complete example.

### Tags and Limits

- A plugin tag has 1 to 64 ASCII bytes. The first byte must be a letter or a
  digit. The other bytes must be letters, digits, `-`, or `_`.
- One report holds up to 16 plugins. Each compact JSON payload has a maximum
  size of 4096 bytes.
- If a report exceeds the 16 KiB datagram limit, the agent drops the largest
  plugin payloads so the core host metrics still fit.

### Client Plugins (`hostpulse-agent`)

The agent reads extra data for the local host from two optional directories:

1. **Executable plugins (`--plugin-dir DIR`)**: The agent runs each executable
   file in `DIR` on a background thread at `--plugin-interval-ms` with a
   `--plugin-timeout-ms` timeout. The file name stem (for example `box-locks`
   from `box-locks.sh`) sets the tag. The agent sets `HOSTPULSE_HOST` and
   `HOSTPULSE_INTERVAL_MS` in the plugin environment. The plugin prints one JSON
   value to stdout, or prints nothing to omit the tag.
2. **Drop-in JSON files (`--plugin-data-dir DIR`)**: An external tool writes
   `<tag>.json` into `DIR`. Write to a dot-prefixed temporary file and rename it
   so the agent never reads a partial file. The agent caches files by
   modification time and size. Remove the file to clear the tag.

If both directories provide the same tag, the file in `--plugin-data-dir` takes
precedence. Hidden files (names that start with `.`) are ignored.

### Watcher Plugins (`hostpulse-watcher`)

Start the watcher with `--plugin-dir DIR`. The watcher serves `.js` and `.css`
files directly inside `DIR` at `/plugins/<name>` and lists them at
`/api/plugins`. The dashboard loads all `.css` files and imports all `.js` files
as ES modules.

A watcher `.js` plugin registers a renderer for a tag in one of two ways:

```js
// ES module export:
export const tag = "box-locks";
export const title = "Box Locks"; // optional section heading
export const order = 10;          // optional sort order (default 0)

export function render(container, data, ctx) {
  const { el, badge } = ctx.ui;
  container.replaceChildren(badge(String(data.mode || "unknown"), "good"));
}

export function destroy(container, ctx) {
  // optional cleanup when the tag disappears or the host is forgotten
}
```

Or call `window.hostpulse.registerPlugin("box-locks", { title, order, render, destroy })`.

The `ctx` object gives:

- `host`, `meta`, `sample`, `samples`, `offline`, `now`, `colors`, and per-host
  `state`.
- `ctx.ui`: `el(tag, cls, text)`, `badge(text, tone)`, `meter(pct, tone)`,
  `kv(label, value)`, `showTip(x, y, rows)`, and `hideTip()`.
- `ctx.fmt`: `bytes`, `pct`, `fmtPct`, `uptime`, and `ago`.

The dashboard ignores any tag that has no registered watcher plugin.

CAUTION: Build plugin DOM nodes with `ctx.ui.el` and `textContent`. Do not pass
untrusted payload fields to `innerHTML`.

## Cost

On a 48-thread Linux host, the agent used about 3 MB of memory and 0.1 % of
one CPU at a 1 second interval. A report for 48 threads and 5 sensors is
approximately 400 bytes, so 100 hosts send approximately 40 KB/s. The agent
scans the sensors one time at start, and then reads only the selected sensors.

## Network and security

WARNING: hostpulse has no authentication and no encryption. Use it only on a
network that you trust.

- Any host that can send UDP to the watcher can add a host to the dashboard or
  send false data for a host. The watcher limits the size of each report and
  the number of hosts (512).
- Any host that can connect to the HTTP port can see the dashboard. To keep
  the dashboard local, use `--http 127.0.0.1:47530`.
- Open UDP 47531 (in) and TCP 47530 (in) on the dashboard host. The monitored
  hosts need no open ports.

## Service files

The install scripts install the agent (and on Linux, the watcher) as a system
service. Build first with `cargo build --release`, or give `--binary PATH`.

Linux (systemd), `deploy/install-linux.sh`:
```sh
sudo deploy/install-linux.sh --watcher dash.example.net --name web1
sudo deploy/install-linux.sh --role watcher --history 5m
sudo deploy/install-linux.sh --uninstall
```
The script copies the binary to `/usr/local/bin` and the unit from `deploy/` to
`/etc/systemd/system`. It writes the options to `/etc/default/hostpulse-agent`
(or `hostpulse-watcher`), then enables and restarts the service. Watcher role
options: `--udp`, `--http`, `--history`, `--forget-after`, `--plugin-dir`.
Status: `systemctl status hostpulse-agent`. Log:
`journalctl -u hostpulse-agent -f`.

Note: The agent systemd unit sets `DynamicUser=yes`, `ProtectSystem=strict`,
and `ProtectHome=read-only`. If a configured disk mount sits under a private
home directory (mode `0750`), pass `--group <group>` to `deploy/install-linux.sh`
to add `SupplementaryGroups` to the agent service. Put plugin files and data
files in a world-readable system path such as `/etc/hostpulse/plugins` or
`/run/hostpulse/data`.

macOS (launchd), `deploy/install-macos.sh` (agent only):
```sh
sudo deploy/install-macos.sh --watcher dash.example.net --name mac1
sudo deploy/install-macos.sh --uninstall
```
The script writes `/Library/LaunchDaemons/dev.hostpulse.agent.plist` and loads
it with `launchctl bootstrap`. The job runs as `nobody` and writes its log to
`/var/log/hostpulse-agent.log`. Status:
`launchctl print system/dev.hostpulse.agent`.

Common options: `--watcher HOST[:PORT]` (required), `--name`, `--interval-ms`,
`--all-temps`, `--disk MOUNT[:LABEL]`, `--plugin-dir`, `--plugin-data-dir`,
`--plugin-interval-ms`, `--plugin-timeout-ms`, `--binary PATH`, `--uninstall`,
`--dry-run`, and `--root DIR`. On Linux, the agent role also takes `--group`.
`--dry-run` prints each action and changes nothing. `--root DIR` writes files
under `DIR` for tests without `systemctl` or `launchctl`. Run a script with
`--help` for all options. A second run with new options replaces the settings
and restarts the service. The scripts reject a value that contains whitespace,
quotes, `<`, `>`, `&`, `$` or a backslash.

`deploy/test-install.sh` runs on Linux without root. It runs `shellcheck` and
dry-run cases for both scripts.

The `deploy/` folder also has static files for a manual install:
- `hostpulse-agent.service`: a systemd unit for Linux agents.
- `hostpulse-watcher.service`: a systemd unit for the watcher.
- `dev.hostpulse.agent.plist`: a launchd job for macOS agents.

Each file has the manual install steps in its header.

## Wire format

Each datagram is `HPLS` (4 bytes), a version byte (now 3), and a
[postcard](https://docs.rs/postcard) encoding of `proto::Report`. The watcher
drops a datagram with a different header or version. Postcard is not
self-describing, so change the version each time `Report` changes.

## Tests

```sh
cargo test
cargo clippy --all-targets
```

## License

hostpulse is licensed under the [Apache License, Version 2.0](LICENSE).
