//! Wire format for the UDP reports that agents send to the watcher.
//!
//! A datagram is `MAGIC` (4 bytes), then `VERSION` (1 byte), then a
//! postcard-encoded [`Report`]. The watcher drops datagrams with a different
//! magic or version. Postcard is not self-describing, so change `VERSION`
//! each time the layout of [`Report`] changes.

use serde::{Deserialize, Serialize};

/// The first four bytes of each datagram.
pub const MAGIC: [u8; 4] = *b"HPLS";
/// The wire format version.
pub const VERSION: u8 = 3;
/// The default UDP port of the watcher.
pub const DEFAULT_UDP_PORT: u16 = 47_531;
/// The largest datagram that the watcher accepts.
pub const MAX_DATAGRAM: usize = 16 * 1024;
/// The maximum number of plugin payloads in one report.
pub const MAX_PLUGINS: usize = 16;
/// The maximum byte length of a plugin tag.
pub const MAX_PLUGIN_TAG_LEN: usize = 64;
/// The maximum byte length of one plugin JSON payload.
pub const MAX_PLUGIN_PAYLOAD_LEN: usize = 4096;

const HEADER_LEN: usize = MAGIC.len() + 1;

/// One temperature sensor value.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Temp {
    pub label: String,
    /// Degrees Celsius.
    pub celsius: f32,
}

/// Space data for one mounted local filesystem.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Disk {
    /// The mount path, for example "/" or "/home".
    pub mount: String,
    /// The total capacity in bytes.
    pub total: u64,
    /// The used space in bytes.
    pub used: u64,
}

/// Extra data from one client plugin, identified by a tag.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PluginData {
    /// The plugin tag that selects a watcher renderer, for example "box-locks".
    pub tag: String,
    /// The compact UTF-8 JSON payload from the plugin.
    pub payload: String,
}

/// Returns true when `tag` is a valid plugin tag.
///
/// A valid tag has 1 to `MAX_PLUGIN_TAG_LEN` ASCII bytes. The first byte must
/// be a letter or a digit. The other bytes must be letters, digits, `-`, or `_`.
pub fn is_valid_tag(tag: &str) -> bool {
    let bytes = tag.as_bytes();
    if bytes.is_empty() || bytes.len() > MAX_PLUGIN_TAG_LEN {
        return false;
    }
    if !bytes[0].is_ascii_alphanumeric() {
        return false;
    }
    bytes.iter().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
}

/// One snapshot of a host. An agent sends one report at each interval.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Report {
    /// The host name, or the name given with `--name`.
    pub host: String,
    /// The operating system and its version, for example "macOS 15.2".
    pub os: String,
    /// Increments by one for each report. Lets the watcher find lost datagrams.
    pub seq: u32,
    /// The send interval of the agent, in milliseconds.
    pub interval_ms: u32,
    /// Seconds since the host started.
    pub uptime_s: u64,
    /// The usage of all CPUs together, 0 to 100.
    pub cpu_total: f32,
    /// The usage of each logical CPU (hardware thread), 0 to 100.
    pub cpu_threads: Vec<f32>,
    /// The number of physical cores, 0 if not known.
    pub cpu_cores: u16,
    /// The 1, 5 and 15 minute load averages.
    pub load: [f32; 3],
    pub mem_total: u64,
    pub mem_used: u64,
    pub swap_total: u64,
    pub swap_used: u64,
    /// The highest CPU temperature in Celsius, if the host has a CPU sensor.
    pub cpu_temp: Option<f32>,
    /// The CPU temperature sensors.
    pub temps: Vec<Temp>,
    /// The mounted local filesystems.
    pub disks: Vec<Disk>,
    /// The tagged JSON payloads from client plugins.
    pub plugins: Vec<PluginData>,
}

#[derive(Debug, PartialEq, Eq)]
pub enum DecodeError {
    TooShort,
    BadMagic,
    BadVersion(u8),
    Body(postcard::Error),
}

impl std::fmt::Display for DecodeError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            DecodeError::TooShort => f.write_str("datagram too short"),
            DecodeError::BadMagic => f.write_str("bad magic"),
            DecodeError::BadVersion(v) => write!(f, "unsupported version {v}"),
            DecodeError::Body(e) => write!(f, "bad body: {e}"),
        }
    }
}

impl std::error::Error for DecodeError {}

/// Encodes a report into `buf` and returns the datagram bytes.
pub fn encode<'a>(report: &Report, buf: &'a mut Vec<u8>) -> Result<&'a [u8], postcard::Error> {
    buf.clear();
    buf.extend_from_slice(&MAGIC);
    buf.push(VERSION);
    let taken = std::mem::take(buf);
    *buf = postcard::to_extend(report, taken)?;
    Ok(buf.as_slice())
}

/// Decodes one datagram.
pub fn decode(datagram: &[u8]) -> Result<Report, DecodeError> {
    if datagram.len() < HEADER_LEN {
        return Err(DecodeError::TooShort);
    }
    if datagram[..MAGIC.len()] != MAGIC {
        return Err(DecodeError::BadMagic);
    }
    let version = datagram[MAGIC.len()];
    if version != VERSION {
        return Err(DecodeError::BadVersion(version));
    }
    postcard::from_bytes(&datagram[HEADER_LEN..]).map_err(DecodeError::Body)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> Report {
        Report {
            host: "box-01".into(),
            os: "Linux 6.8".into(),
            seq: 42,
            interval_ms: 1000,
            uptime_s: 3600,
            cpu_total: 12.5,
            cpu_threads: (0..128).map(|i| i as f32 / 2.0).collect(),
            cpu_cores: 64,
            load: [1.0, 0.5, 0.25],
            mem_total: 64 << 30,
            mem_used: 20 << 30,
            swap_total: 8 << 30,
            swap_used: 1 << 20,
            cpu_temp: Some(61.5),
            temps: vec![Temp { label: "k10temp Tctl".into(), celsius: 61.5 }],
            disks: vec![
                Disk { mount: "/".into(), total: 500 << 30, used: 200 << 30 },
                Disk { mount: "/home".into(), total: 2000 << 30, used: 900 << 30 },
            ],
            plugins: vec![PluginData {
                tag: "box-locks".into(),
                payload: r#"{"mode":"shared","slots":4}"#.into(),
            }],
        }
    }

    #[test]
    fn round_trip() {
        let report = sample();
        let mut buf = Vec::new();
        let bytes = encode(&report, &mut buf).unwrap().to_vec();
        assert_eq!(decode(&bytes).unwrap(), report);
    }

    #[test]
    fn buffer_is_reused() {
        let mut buf = Vec::new();
        let first = encode(&sample(), &mut buf).unwrap().to_vec();
        let second = encode(&sample(), &mut buf).unwrap().to_vec();
        assert_eq!(first, second);
    }

    #[test]
    fn datagram_with_128_threads_fits_one_packet() {
        let mut buf = Vec::new();
        let len = encode(&sample(), &mut buf).unwrap().len();
        assert!(len < 1200, "datagram is {len} bytes");
    }

    #[test]
    fn rejects_bad_input() {
        assert_eq!(decode(b"HPL"), Err(DecodeError::TooShort));
        assert_eq!(decode(b"XXXX\x03abc"), Err(DecodeError::BadMagic));
        assert_eq!(decode(b"HPLS\x02abc"), Err(DecodeError::BadVersion(2)));
        assert_eq!(decode(b"HPLS\x09abc"), Err(DecodeError::BadVersion(9)));
        assert!(matches!(decode(b"HPLS\x03\xff"), Err(DecodeError::Body(_))));
        let mut buf = Vec::new();
        let bytes = encode(&sample(), &mut buf).unwrap().to_vec();
        assert!(decode(&bytes[..bytes.len() - 3]).is_err());
    }

    #[test]
    fn validates_plugin_tags() {
        for ok in ["a", "box-locks", "box_locks", "GPU0", "my-plugin_2"] {
            assert!(is_valid_tag(ok), "{ok}");
        }
        let too_long = "a".repeat(MAX_PLUGIN_TAG_LEN + 1);
        for bad in ["", "-bad", "_bad", "bad.tag", "bad/tag", "bad tag", "../x", &too_long] {
            assert!(!is_valid_tag(bad), "{bad}");
        }
    }
}
