//! Client plugin data collection.
//!
//! Collects tagged JSON payloads from two sources:
//! - Executable programs in `--plugin-dir`, run on a background thread at a set interval.
//! - Drop-in `.json` files in `--plugin-data-dir`, read on each tick when their
//!   modification time or size changes.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs;
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant, SystemTime};

use proto::{MAX_PLUGIN_PAYLOAD_LEN, MAX_PLUGINS, PluginData, is_valid_tag};

/// The maximum raw bytes read from a plugin stdout stream.
const MAX_PLUGIN_STDOUT: usize = 32 * 1024;
/// The maximum raw bytes read from a plugin stderr stream for error logs.
const MAX_PLUGIN_STDERR: usize = 512;
/// The maximum raw size of a drop-in JSON file.
const MAX_DATA_FILE_BYTES: u64 = 32 * 1024;
/// Minimum time between repeated warnings for the same plugin key.
const WARN_COOLDOWN: Duration = Duration::from_secs(60);

#[derive(Debug, Clone)]
pub struct PluginConfig {
    pub plugin_dir: Option<PathBuf>,
    pub data_dir: Option<PathBuf>,
    pub interval: Duration,
    pub timeout: Duration,
    pub host: String,
}

#[derive(Debug, Clone)]
struct CachedFile {
    modified: Option<SystemTime>,
    len: u64,
    payload: Option<String>,
}

pub struct PluginCollector {
    data_dir: Option<PathBuf>,
    file_cache: HashMap<PathBuf, CachedFile>,
    exec_results: Option<Arc<Mutex<BTreeMap<String, String>>>>,
    stop: Option<Arc<AtomicBool>>,
    worker: Option<JoinHandle<()>>,
    warned: HashMap<String, Instant>,
}

impl PluginCollector {
    pub fn new(cfg: PluginConfig) -> Self {
        if let Some(dir) = &cfg.plugin_dir {
            if dir.is_dir() {
                eprintln!(
                    "hostpulse-agent: plugin dir \"{}\" (interval {} ms, timeout {} ms)",
                    dir.display(),
                    cfg.interval.as_millis(),
                    cfg.timeout.as_millis()
                );
            } else {
                eprintln!(
                    "hostpulse-agent: plugin dir \"{}\" does not exist yet",
                    dir.display()
                );
            }
        }
        if let Some(dir) = &cfg.data_dir {
            if dir.is_dir() {
                eprintln!("hostpulse-agent: plugin data dir \"{}\"", dir.display());
            } else {
                eprintln!(
                    "hostpulse-agent: plugin data dir \"{}\" does not exist yet",
                    dir.display()
                );
            }
        }

        let (exec_results, stop, worker) = if let Some(dir) = cfg.plugin_dir {
            let results = Arc::new(Mutex::new(BTreeMap::new()));
            let stop = Arc::new(AtomicBool::new(false));
            let res_bg = Arc::clone(&results);
            let stop_bg = Arc::clone(&stop);
            let host = cfg.host;
            let interval = cfg.interval;
            let timeout = cfg.timeout;
            let handle = thread::Builder::new()
                .name("hostpulse-plugins".into())
                .spawn(move || {
                    let mut warned = HashMap::new();
                    while !stop_bg.load(Ordering::Relaxed) {
                        let map = run_plugin_dir(&dir, &host, interval, timeout, &mut warned);
                        if let Ok(mut guard) = res_bg.lock() {
                            *guard = map;
                        }
                        sleep_with_stop(interval, &stop_bg);
                    }
                })
                .expect("spawn plugin worker thread");
            (Some(results), Some(stop), Some(handle))
        } else {
            (None, None, None)
        };

        Self {
            data_dir: cfg.data_dir,
            file_cache: HashMap::new(),
            exec_results,
            stop,
            worker,
            warned: HashMap::new(),
        }
    }

    /// Returns the latest tagged payloads from all plugins, sorted by tag.
    pub fn collect(&mut self) -> Vec<PluginData> {
        let mut merged = match &self.exec_results {
            Some(results) => results.lock().map(|g| g.clone()).unwrap_or_default(),
            None => BTreeMap::new(),
        };

        if let Some(dir) = self.data_dir.clone() {
            let files = read_data_dir(&dir, &mut self.file_cache, &mut self.warned);
            for (tag, payload) in files {
                merged.insert(tag, payload);
            }
        }

        merged
            .into_iter()
            .take(MAX_PLUGINS)
            .map(|(tag, payload)| PluginData { tag, payload })
            .collect()
    }
}

impl Drop for PluginCollector {
    fn drop(&mut self) {
        if let Some(stop) = &self.stop {
            stop.store(true, Ordering::Relaxed);
        }
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

fn sleep_with_stop(dur: Duration, stop: &AtomicBool) {
    let deadline = Instant::now() + dur;
    while !stop.load(Ordering::Relaxed) {
        let now = Instant::now();
        if now >= deadline {
            break;
        }
        thread::sleep((deadline - now).min(Duration::from_millis(50)));
    }
}

fn warn_once(warned: &mut HashMap<String, Instant>, key: &str, msg: &str) {
    let now = Instant::now();
    if warned.get(key).is_some_and(|last| now.duration_since(*last) < WARN_COOLDOWN) {
        return;
    }
    warned.insert(key.to_string(), now);
    eprintln!("hostpulse-agent: {msg}");
}

fn run_plugin_dir(
    dir: &Path,
    host: &str,
    interval: Duration,
    timeout: Duration,
    warned: &mut HashMap<String, Instant>,
) -> BTreeMap<String, String> {
    let mut out = BTreeMap::new();
    let entries = match sorted_entries(dir) {
        Ok(list) => list,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return out,
        Err(e) => {
            warn_once(
                warned,
                &format!("dir:{}", dir.display()),
                &format!("cannot read plugin dir \"{}\": {e}", dir.display()),
            );
            return out;
        }
    };

    for path in entries {
        let Some(name) = path.file_name().and_then(|s| s.to_str()) else { continue };
        if name.starts_with('.') {
            continue;
        }
        let Ok(meta) = fs::metadata(&path) else { continue };
        if !meta.is_file() || !is_executable(&meta) {
            continue;
        }
        let Some(tag) = exec_tag(name) else {
            warn_once(
                warned,
                &format!("tag:{name}"),
                &format!("skip plugin \"{name}\": invalid tag name"),
            );
            continue;
        };
        if out.contains_key(tag) {
            warn_once(
                warned,
                &format!("dup:{tag}"),
                &format!("skip plugin \"{name}\": duplicate tag \"{tag}\""),
            );
            continue;
        }
        if out.len() >= MAX_PLUGINS {
            warn_once(
                warned,
                "max-exec-plugins",
                &format!("more than {MAX_PLUGINS} plugins in \"{}\"", dir.display()),
            );
            break;
        }
        match run_plugin_program(&path, host, interval, timeout) {
            Ok(Some(payload)) => {
                out.insert(tag.to_string(), payload);
            }
            Ok(None) => {}
            Err(err) => {
                warn_once(warned, &format!("exec:{tag}"), &format!("plugin \"{tag}\": {err}"));
            }
        }
    }
    out
}

fn read_data_dir(
    dir: &Path,
    cache: &mut HashMap<PathBuf, CachedFile>,
    warned: &mut HashMap<String, Instant>,
) -> BTreeMap<String, String> {
    let mut out = BTreeMap::new();
    let entries = match sorted_entries(dir) {
        Ok(list) => list,
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            cache.clear();
            return out;
        }
        Err(e) => {
            warn_once(
                warned,
                &format!("datadir:{}", dir.display()),
                &format!("cannot read plugin data dir \"{}\": {e}", dir.display()),
            );
            return out;
        }
    };

    let mut seen = HashSet::new();
    for path in entries {
        let Some(name) = path.file_name().and_then(|s| s.to_str()) else { continue };
        if name.starts_with('.') {
            continue;
        }
        let Some(tag) = name.strip_suffix(".json") else { continue };
        if !is_valid_tag(tag) {
            warn_once(
                warned,
                &format!("datatag:{name}"),
                &format!("skip plugin data file \"{name}\": invalid tag name"),
            );
            continue;
        }
        let Ok(meta) = fs::metadata(&path) else { continue };
        if !meta.is_file() {
            continue;
        }

        seen.insert(path.clone());
        let modified = meta.modified().ok();
        let len = meta.len();

        let payload = match cache.get(&path) {
            Some(entry) if modified.is_some() && entry.modified == modified && entry.len == len => {
                entry.payload.clone()
            }
            _ => {
                let parsed = load_json_file(&path, len);
                let val = match parsed {
                    Ok(v) => v,
                    Err(err) => {
                        warn_once(
                            warned,
                            &format!("datafile:{tag}"),
                            &format!("plugin data \"{name}\": {err}"),
                        );
                        None
                    }
                };
                cache.insert(path.clone(), CachedFile { modified, len, payload: val.clone() });
                val
            }
        };

        if let Some(p) = payload {
            out.insert(tag.to_string(), p);
        }
    }

    cache.retain(|path, _| seen.contains(path));
    out
}

fn load_json_file(path: &Path, len: u64) -> Result<Option<String>, String> {
    if len > MAX_DATA_FILE_BYTES {
        return Err(format!("file exceeds {MAX_DATA_FILE_BYTES} bytes"));
    }
    let raw = fs::read_to_string(path).map_err(|e| format!("read error: {e}"))?;
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    compact_json(trimmed).map(Some)
}

fn run_plugin_program(
    path: &Path,
    host: &str,
    interval: Duration,
    timeout: Duration,
) -> Result<Option<String>, String> {
    let mut child = Command::new(path)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .env("HOSTPULSE_HOST", host)
        .env("HOSTPULSE_INTERVAL_MS", interval.as_millis().to_string())
        .spawn()
        .map_err(|e| format!("cannot start: {e}"))?;

    let stdout_pipe = child.stdout.take();
    let stderr_pipe = child.stderr.take();

    let out_reader = thread::spawn(move || read_capped(stdout_pipe, MAX_PLUGIN_STDOUT + 1));
    let err_reader = thread::spawn(move || read_capped(stderr_pipe, MAX_PLUGIN_STDERR));

    let deadline = Instant::now() + timeout;
    let status = loop {
        match child.try_wait() {
            Ok(Some(st)) => break Ok(st),
            Ok(None) => {
                if Instant::now() >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    break Err(format!("timeout after {} ms", timeout.as_millis()));
                }
                thread::sleep(Duration::from_millis(10));
            }
            Err(e) => {
                let _ = child.kill();
                let _ = child.wait();
                break Err(format!("wait error: {e}"));
            }
        }
    };

    let stdout = out_reader.join().unwrap_or_default();
    let stderr = err_reader.join().unwrap_or_default();

    let status = status?;
    if !status.success() {
        let detail = String::from_utf8_lossy(&stderr);
        let detail = detail.trim();
        return if detail.is_empty() {
            Err(format!("exit status {status}"))
        } else {
            Err(format!("exit status {status}: {detail}"))
        };
    }

    if stdout.len() > MAX_PLUGIN_STDOUT {
        return Err(format!("stdout exceeds {MAX_PLUGIN_STDOUT} bytes"));
    }

    let text = String::from_utf8(stdout).map_err(|_| "stdout is not UTF-8".to_string())?;
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    compact_json(trimmed).map(Some)
}

fn read_capped<R: Read>(reader: Option<R>, limit: usize) -> Vec<u8> {
    let Some(r) = reader else { return Vec::new() };
    let mut buf = Vec::new();
    let _ = r.take(limit as u64).read_to_end(&mut buf);
    buf
}

fn compact_json(input: &str) -> Result<String, String> {
    let val: serde_json::Value =
        serde_json::from_str(input).map_err(|e| format!("invalid JSON: {e}"))?;
    let compact = serde_json::to_string(&val).map_err(|e| format!("JSON encode error: {e}"))?;
    if compact.len() > MAX_PLUGIN_PAYLOAD_LEN {
        return Err(format!(
            "JSON payload is {} bytes (maximum is {MAX_PLUGIN_PAYLOAD_LEN})",
            compact.len()
        ));
    }
    Ok(compact)
}

fn exec_tag(file_name: &str) -> Option<&str> {
    let stem = match file_name.rsplit_once('.') {
        Some((head, _)) => head,
        None => file_name,
    };
    is_valid_tag(stem).then_some(stem)
}

fn sorted_entries(dir: &Path) -> io::Result<Vec<PathBuf>> {
    let mut paths = Vec::new();
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        paths.push(entry.path());
    }
    paths.sort();
    Ok(paths)
}

#[cfg(unix)]
fn is_executable(meta: &fs::Metadata) -> bool {
    use std::os::unix::fs::PermissionsExt;
    meta.permissions().mode() & 0o111 != 0
}

#[cfg(not(unix))]
fn is_executable(_meta: &fs::Metadata) -> bool {
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::UNIX_EPOCH;

    fn temp_dir(label: &str) -> PathBuf {
        let nonce = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
        let dir = std::env::temp_dir().join(format!("hostpulse-plugin-test-{label}-{nonce}"));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[cfg(unix)]
    fn write_script(dir: &Path, name: &str, body: &str) -> PathBuf {
        use std::os::unix::fs::PermissionsExt;
        let path = dir.join(name);
        fs::write(&path, body).unwrap();
        let mut perms = fs::metadata(&path).unwrap().permissions();
        perms.set_mode(0o755);
        fs::set_permissions(&path, perms).unwrap();
        path
    }

    #[test]
    fn reads_and_caches_data_files_and_clears_on_delete() {
        let dir = temp_dir("data");
        fs::write(dir.join("box-locks.json"), " { \"mode\" : \"shared\" , \"slots\" : 4 } \n")
            .unwrap();
        fs::write(dir.join(".hidden.json"), r#"{"ignored":true}"#).unwrap();
        fs::write(dir.join("notes.txt"), r#"{"ignored":true}"#).unwrap();
        fs::write(dir.join("empty.json"), "   \n").unwrap();
        fs::write(dir.join("bad.json"), "{not json").unwrap();
        fs::write(dir.join("bad.name.json"), r#"{"a":1}"#).unwrap();

        let mut cache = HashMap::new();
        let mut warned = HashMap::new();
        let first = read_data_dir(&dir, &mut cache, &mut warned);
        assert_eq!(first.len(), 1);
        assert_eq!(first.get("box-locks").unwrap(), r#"{"mode":"shared","slots":4}"#);

        // Second read uses cache.
        let second = read_data_dir(&dir, &mut cache, &mut warned);
        assert_eq!(second, first);

        // Remove the file and verify the tag disappears.
        fs::remove_file(dir.join("box-locks.json")).unwrap();
        let third = read_data_dir(&dir, &mut cache, &mut warned);
        assert!(third.is_empty());

        let _ = fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[test]
    fn runs_executable_plugins_and_handles_errors_and_timeouts() {
        let dir = temp_dir("exec");
        write_script(
            &dir,
            "box-locks.sh",
            "#!/bin/sh\nprintf '{\"host\":\"%s\",\"ok\":true}\\n' \"$HOSTPULSE_HOST\"\n",
        );
        write_script(&dir, "empty.sh", "#!/bin/sh\n");
        write_script(&dir, "fail.sh", "#!/bin/sh\necho boom >&2\nexit 1\n");
        write_script(&dir, "slow.sh", "#!/bin/sh\nsleep 2\necho '{\"late\":true}'\n");
        // Non-executable file is ignored.
        fs::write(dir.join("ignored.sh"), "#!/bin/sh\necho '{\"no\":1}'\n").unwrap();

        let mut warned = HashMap::new();
        let map = run_plugin_dir(
            &dir,
            "workstation",
            Duration::from_secs(5),
            Duration::from_millis(150),
            &mut warned,
        );
        assert_eq!(map.len(), 1);
        assert_eq!(map.get("box-locks").unwrap(), r#"{"host":"workstation","ok":true}"#);

        let _ = fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[test]
    fn data_dir_overrides_exec_plugin_with_same_tag() {
        let exec_dir = temp_dir("merge-exec");
        let data_dir = temp_dir("merge-data");
        write_script(&exec_dir, "alpha.sh", "#!/bin/sh\necho '{\"from\":\"exec\"}'\n");
        write_script(&exec_dir, "beta.sh", "#!/bin/sh\necho '{\"from\":\"exec\"}'\n");
        fs::write(data_dir.join("alpha.json"), r#"{"from":"file"}"#).unwrap();

        let mut collector = PluginCollector::new(PluginConfig {
            plugin_dir: Some(exec_dir.clone()),
            data_dir: Some(data_dir.clone()),
            interval: Duration::from_secs(60),
            timeout: Duration::from_secs(2),
            host: "workstation".into(),
        });

        let mut list = Vec::new();
        for _ in 0..40 {
            list = collector.collect();
            if list.len() == 2 {
                break;
            }
            thread::sleep(Duration::from_millis(25));
        }

        assert_eq!(
            list,
            vec![
                PluginData { tag: "alpha".into(), payload: r#"{"from":"file"}"#.into() },
                PluginData { tag: "beta".into(), payload: r#"{"from":"exec"}"#.into() },
            ]
        );

        drop(collector);
        let _ = fs::remove_dir_all(&exec_dir);
        let _ = fs::remove_dir_all(&data_dir);
    }

    #[test]
    fn rejects_oversized_payload() {
        let big = format!(r#"{{"x":"{}"}}"#, "a".repeat(MAX_PLUGIN_PAYLOAD_LEN));
        assert!(compact_json(&big).is_err());
    }
}
