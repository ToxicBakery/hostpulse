//! Dashboard plugin asset discovery and static file serving.
//!
//! Serves `.js` and `.css` files directly inside `--plugin-dir`.

use std::fs;
use std::path::PathBuf;

use serde::Serialize;

/// The maximum byte length of one dashboard plugin file.
const MAX_ASSET_BYTES: u64 = 256 * 1024;

#[derive(Debug, Clone, Default)]
pub struct PluginAssets {
    dir: Option<PathBuf>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PluginList {
    pub scripts: Vec<String>,
    pub styles: Vec<String>,
}

impl PluginAssets {
    pub fn new(dir: Option<PathBuf>) -> Self {
        if let Some(path) = &dir {
            if path.is_dir() {
                eprintln!("hostpulse-watcher: plugin dir \"{}\"", path.display());
            } else {
                eprintln!("hostpulse-watcher: plugin dir \"{}\" does not exist yet", path.display());
            }
        }
        Self { dir }
    }

    /// Lists valid `.js` and `.css` files in the plugin directory.
    pub fn list(&self) -> PluginList {
        let mut scripts = Vec::new();
        let mut styles = Vec::new();
        let Some(dir) = &self.dir else {
            return PluginList { scripts, styles };
        };
        let Ok(entries) = fs::read_dir(dir) else {
            return PluginList { scripts, styles };
        };
        for entry in entries.flatten() {
            let path = entry.path();
            let Some(name) = path.file_name().and_then(|s| s.to_str()) else { continue };
            if !is_valid_asset_name(name) {
                continue;
            }
            let Ok(meta) = fs::metadata(&path) else { continue };
            if !meta.is_file() || meta.len() > MAX_ASSET_BYTES {
                continue;
            }
            let url = format!("/plugins/{name}");
            if name.ends_with(".js") {
                scripts.push(url);
            } else if name.ends_with(".css") {
                styles.push(url);
            }
        }
        scripts.sort();
        styles.sort();
        PluginList { scripts, styles }
    }

    /// Reads one plugin asset by file name and returns its MIME type and bytes.
    pub fn load(&self, name: &str) -> Option<(&'static str, Vec<u8>)> {
        if !is_valid_asset_name(name) {
            return None;
        }
        let dir = self.dir.as_ref()?;
        let path = dir.join(name);
        let meta = fs::metadata(&path).ok()?;
        if !meta.is_file() || meta.len() > MAX_ASSET_BYTES {
            return None;
        }
        let bytes = fs::read(&path).ok()?;
        let content_type = if name.ends_with(".js") {
            "text/javascript; charset=utf-8"
        } else {
            "text/css; charset=utf-8"
        };
        Some((content_type, bytes))
    }
}

/// Returns true for a safe single-segment `.js` or `.css` file name.
pub fn is_valid_asset_name(name: &str) -> bool {
    if name.is_empty() || name.len() > 128 || name.starts_with('.') || name.contains("..") {
        return false;
    }
    let Some((stem, ext)) = name.rsplit_once('.') else {
        return false;
    };
    if stem.is_empty() || !matches!(ext, "js" | "css") {
        return false;
    }
    stem.as_bytes()[0].is_ascii_alphanumeric()
        && stem.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn temp_dir(label: &str) -> PathBuf {
        let nonce = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
        let dir = std::env::temp_dir().join(format!("hostpulse-watcher-plugins-{label}-{nonce}"));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn validates_asset_names() {
        for ok in ["box-locks.js", "box_locks.css", "v1.plugin.js", "A0.js"] {
            assert!(is_valid_asset_name(ok), "{ok}");
        }
        for bad in [
            "",
            ".hidden.js",
            "../evil.js",
            "sub/evil.js",
            "a..b.js",
            "box-locks.html",
            "box-locks",
            "-bad.js",
            "bad space.js",
        ] {
            assert!(!is_valid_asset_name(bad), "{bad}");
        }
    }

    #[test]
    fn lists_and_loads_plugin_assets() {
        let dir = temp_dir("serve");
        fs::write(dir.join("box-locks.js"), "export const tag = 'box-locks';").unwrap();
        fs::write(dir.join("box-locks.css"), ".bl { color: red; }").unwrap();
        fs::write(dir.join(".ignore.js"), "ignored").unwrap();
        fs::write(dir.join("notes.txt"), "ignored").unwrap();

        let assets = PluginAssets::new(Some(dir.clone()));
        assert_eq!(
            assets.list(),
            PluginList {
                scripts: vec!["/plugins/box-locks.js".into()],
                styles: vec!["/plugins/box-locks.css".into()],
            }
        );

        let (ct, body) = assets.load("box-locks.js").unwrap();
        assert_eq!(ct, "text/javascript; charset=utf-8");
        assert_eq!(body, b"export const tag = 'box-locks';");

        let (ct, body) = assets.load("box-locks.css").unwrap();
        assert_eq!(ct, "text/css; charset=utf-8");
        assert_eq!(body, b".bl { color: red; }");

        assert!(assets.load("../box-locks.js").is_none());
        assert!(assets.load("notes.txt").is_none());
        assert!(assets.load("missing.js").is_none());

        let _ = fs::remove_dir_all(&dir);
    }
}
