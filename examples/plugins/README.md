# Example Plugins

This folder holds an example plugin pair for tag `box-locks`:

- `agent/box-locks.sh`: an executable client plugin that prints JSON to stdout.
- `data/box-locks.json`: a drop-in JSON data file for tools that write state directly to disk.
- `watcher/box-locks.js`: a dashboard plugin that renders the `box-locks` data inside each host card.

## Try the Example

1. Build the binaries:
   ```sh
   cargo build --release
   ```
2. Start the watcher with the watcher plugin directory:
   ```sh
   target/release/hostpulse-watcher --plugin-dir examples/plugins/watcher
   ```
3. Start the agent with either the executable plugin directory or the data directory:
   ```sh
   chmod +x examples/plugins/agent/box-locks.sh
   target/release/hostpulse-agent --watcher 127.0.0.1 --plugin-dir examples/plugins/agent
   ```
   Or use the drop-in JSON file:
   ```sh
   target/release/hostpulse-agent --watcher 127.0.0.1 --plugin-data-dir examples/plugins/data
   ```
4. Open `http://127.0.0.1:47530` in a browser.

## Integrate an External Repository

An external project (such as `box-locks`) can install two files without changes to `hostpulse`:

1. On each monitored host, install an executable in the agent `--plugin-dir` (or write `<tag>.json` atomically into the agent `--plugin-data-dir`).
2. On the dashboard host, install `<tag>.js` (and an optional `<tag>.css`) in the watcher `--plugin-dir`.

The watcher ignores any tag that has no registered dashboard plugin.
