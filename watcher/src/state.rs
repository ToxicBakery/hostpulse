//! In-memory history of the reports from each host.

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::net::SocketAddr;

use proto::{MAX_PLUGIN_PAYLOAD_LEN, MAX_PLUGINS, PluginData, Report, is_valid_tag};
use serde::Serialize;

/// The watcher drops a report that has more than this number of CPU threads.
pub const MAX_THREADS: usize = 1024;
/// The watcher drops a report that has more than this number of sensors.
pub const MAX_TEMPS: usize = 64;
/// The watcher drops a report that has more than this number of disks.
pub const MAX_DISKS: usize = 32;
/// The maximum length of a host name, an OS name, a sensor label or a mount path.
pub const MAX_TEXT: usize = 128;
/// The watcher drops reports from new hosts when it knows this number of hosts.
pub const MAX_HOSTS: usize = 512;

/// One stored sample, in the form that the dashboard gets.
#[derive(Debug, Clone, Serialize)]
pub struct Sample {
    /// The time that the watcher received the report, in Unix milliseconds.
    pub t: u64,
    pub seq: u32,
    pub up: u64,
    pub cpu: f32,
    pub threads: Vec<f32>,
    pub load: [f32; 3],
    pub mem_used: u64,
    pub mem_total: u64,
    pub swap_used: u64,
    pub swap_total: u64,
    pub temp: Option<f32>,
    pub temps: Vec<TempOut>,
    pub disks: Vec<DiskOut>,
}

#[derive(Debug, Clone, Serialize)]
pub struct TempOut {
    pub label: String,
    pub c: f32,
}

#[derive(Debug, Clone, Serialize)]
pub struct DiskOut {
    pub mount: String,
    pub used: u64,
    pub total: u64,
}

/// The data about a host that does not change in each sample.
#[derive(Debug, Clone, Serialize)]
pub struct HostMeta {
    pub name: String,
    pub os: String,
    pub addr: String,
    pub cores: u16,
    pub interval_ms: u32,
    pub received: u64,
    pub lost: u64,
}

#[derive(Debug)]
struct Host {
    meta: HostMeta,
    last_seq: u32,
    last_seen: u64,
    samples: VecDeque<Sample>,
    plugins: BTreeMap<String, serde_json::Value>,
}

#[derive(Debug, Serialize)]
pub struct HostSnapshot<'a> {
    #[serde(flatten)]
    pub meta: &'a HostMeta,
    pub samples: &'a VecDeque<Sample>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    pub plugins: &'a BTreeMap<String, serde_json::Value>,
}

/// The result of [`State::insert`].
#[derive(Debug, PartialEq, Eq)]
pub enum Insert {
    Accepted,
    /// The report failed a size check.
    Invalid,
    /// The report is older than the last report of the host.
    OutOfOrder,
    /// The watcher already knows `MAX_HOSTS` hosts.
    TooManyHosts,
}

pub struct State {
    history_ms: u64,
    forget_ms: u64,
    hosts: HashMap<String, Host>,
}

/// Rounds to one decimal place. This makes the JSON for the dashboard smaller.
fn r1(v: f32) -> f32 {
    if v.is_finite() { (v * 10.0).round() / 10.0 } else { 0.0 }
}

impl State {
    pub fn new(history_ms: u64, forget_ms: u64) -> Self {
        Self { history_ms, forget_ms: forget_ms.max(history_ms), hosts: HashMap::new() }
    }

    pub fn history_ms(&self) -> u64 {
        self.history_ms
    }

    /// Adds a report that came from `addr` at time `now` (Unix milliseconds).
    pub fn insert(&mut self, report: Report, addr: SocketAddr, now: u64) -> Insert {
        if !valid(&report) {
            return Insert::Invalid;
        }
        let Some(plugins) = parse_plugins(&report.plugins) else {
            return Insert::Invalid;
        };
        if !self.hosts.contains_key(&report.host) && self.hosts.len() >= MAX_HOSTS {
            return Insert::TooManyHosts;
        }

        let host = self.hosts.entry(report.host.clone()).or_insert_with(|| Host {
            meta: HostMeta {
                name: report.host.clone(),
                os: String::new(),
                addr: String::new(),
                cores: 0,
                interval_ms: 0,
                received: 0,
                lost: 0,
            },
            last_seq: 0,
            last_seen: 0,
            samples: VecDeque::new(),
            plugins: BTreeMap::new(),
        });

        if host.meta.received > 0 {
            let expected = host.last_seq.wrapping_add(1);
            let behind = host.last_seq.wrapping_sub(report.seq);
            if report.seq != expected && behind < 16 {
                // A duplicate or a reordered datagram.
                return Insert::OutOfOrder;
            }
            let gap = report.seq.wrapping_sub(expected);
            if report.seq != expected && gap < 10_000 {
                host.meta.lost += u64::from(gap);
            }
            // A larger jump is an agent restart. Count no loss for it.
        }

        host.meta.os = report.os;
        host.meta.addr = addr.to_string();
        host.meta.cores = report.cpu_cores;
        host.meta.interval_ms = report.interval_ms;
        host.meta.received += 1;
        host.last_seq = report.seq;
        host.last_seen = now;
        host.plugins = plugins;

        host.samples.push_back(Sample {
            t: now,
            seq: report.seq,
            up: report.uptime_s,
            cpu: r1(report.cpu_total),
            threads: report.cpu_threads.into_iter().map(r1).collect(),
            load: report.load.map(|v| (v * 100.0).round() / 100.0),
            mem_used: report.mem_used,
            mem_total: report.mem_total,
            swap_used: report.swap_used,
            swap_total: report.swap_total,
            temp: report.cpu_temp.map(r1),
            temps: report.temps.into_iter().map(|t| TempOut { label: t.label, c: r1(t.celsius) }).collect(),
            disks: report.disks.into_iter().map(|d| DiskOut { mount: d.mount, used: d.used, total: d.total }).collect(),
        });
        let cutoff = now.saturating_sub(self.history_ms);
        while host.samples.front().is_some_and(|s| s.t < cutoff) {
            host.samples.pop_front();
        }
        Insert::Accepted
    }

    /// Returns the host data, newest sample, and plugin payloads for the dashboard stream.
    pub fn latest(&self, name: &str) -> Option<(&HostMeta, &Sample, &BTreeMap<String, serde_json::Value>)> {
        let host = self.hosts.get(name)?;
        Some((&host.meta, host.samples.back()?, &host.plugins))
    }

    /// Removes old samples. Removes the hosts that sent nothing for the
    /// forget time and returns their names.
    pub fn prune(&mut self, now: u64) -> Vec<String> {
        let cutoff = now.saturating_sub(self.history_ms);
        let forget = now.saturating_sub(self.forget_ms);
        let mut gone = Vec::new();
        self.hosts.retain(|name, host| {
            if host.last_seen < forget {
                gone.push(name.clone());
                return false;
            }
            // Keep the newest sample, so that the dashboard can show when an
            // offline host sent its last report.
            while host.samples.len() > 1 && host.samples.front().is_some_and(|s| s.t < cutoff) {
                host.samples.pop_front();
            }
            true
        });
        gone
    }

    pub fn snapshot(&self) -> Vec<HostSnapshot<'_>> {
        let mut hosts: Vec<_> = self
            .hosts
            .values()
            .map(|h| HostSnapshot { meta: &h.meta, samples: &h.samples, plugins: &h.plugins })
            .collect();
        hosts.sort_by(|a, b| a.meta.name.cmp(&b.meta.name));
        hosts
    }
}

fn valid(r: &Report) -> bool {
    !r.host.is_empty()
        && r.host.len() <= MAX_TEXT
        && r.os.len() <= MAX_TEXT
        && r.cpu_threads.len() <= MAX_THREADS
        && r.temps.len() <= MAX_TEMPS
        && r.temps.iter().all(|t| t.label.len() <= MAX_TEXT)
        && r.disks.len() <= MAX_DISKS
        && r.disks.iter().all(|d| !d.mount.is_empty() && d.mount.len() <= MAX_TEXT && d.used <= d.total)
        && r.plugins.len() <= MAX_PLUGINS
}

fn parse_plugins(items: &[PluginData]) -> Option<BTreeMap<String, serde_json::Value>> {
    let mut map = BTreeMap::new();
    for item in items {
        if !is_valid_tag(&item.tag) || item.payload.len() > MAX_PLUGIN_PAYLOAD_LEN {
            return None;
        }
        if map.contains_key(&item.tag) {
            return None;
        }
        let val: serde_json::Value = serde_json::from_str(&item.payload).ok()?;
        map.insert(item.tag.clone(), val);
    }
    Some(map)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn report(host: &str, seq: u32) -> Report {
        Report {
            host: host.into(),
            os: "Linux".into(),
            seq,
            interval_ms: 1000,
            uptime_s: 10,
            cpu_total: 12.345,
            cpu_threads: vec![1.26, 99.94],
            cpu_cores: 1,
            load: [0.123, 0.0, 0.0],
            mem_total: 100,
            mem_used: 50,
            swap_total: 0,
            swap_used: 0,
            cpu_temp: Some(55.55),
            temps: vec![],
            disks: vec![proto::Disk { mount: "/".into(), total: 1000, used: 400 }],
            plugins: vec![],
        }
    }

    fn addr() -> SocketAddr {
        "10.0.0.2:5000".parse().unwrap()
    }

    #[test]
    fn keeps_only_the_history_window() {
        let mut s = State::new(60_000, 600_000);
        for i in 0..100u32 {
            assert_eq!(s.insert(report("a", i + 1), addr(), u64::from(i) * 1000), Insert::Accepted);
        }
        let snap = s.snapshot();
        assert_eq!(snap.len(), 1);
        // Samples from t = 39 s to t = 99 s.
        assert_eq!(snap[0].samples.len(), 61);
        assert_eq!(snap[0].samples.front().unwrap().t, 39_000);
    }

    #[test]
    fn rounds_values() {
        let mut s = State::new(60_000, 600_000);
        s.insert(report("a", 1), addr(), 0);
        let (_, sample, _) = s.latest("a").unwrap();
        assert_eq!(sample.cpu, 12.3);
        assert_eq!(sample.threads, vec![1.3, 99.9]);
        assert_eq!(sample.temp, Some(55.6));
        assert_eq!(sample.load[0], 0.12);
    }

    #[test]
    fn counts_lost_datagrams_and_drops_old_ones() {
        let mut s = State::new(60_000, 600_000);
        s.insert(report("a", 1), addr(), 0);
        assert_eq!(s.insert(report("a", 5), addr(), 1000), Insert::Accepted);
        assert_eq!(s.insert(report("a", 4), addr(), 1001), Insert::OutOfOrder);
        assert_eq!(s.insert(report("a", 5), addr(), 1002), Insert::OutOfOrder);
        let (meta, _, _) = s.latest("a").unwrap();
        assert_eq!(meta.lost, 3);
        assert_eq!(meta.received, 2);
        // An agent restart starts the sequence again at 1.
        assert_eq!(s.insert(report("a", 1_000_000), addr(), 2000), Insert::Accepted);
        assert_eq!(s.insert(report("a", 1), addr(), 3000), Insert::Accepted);
        assert_eq!(s.latest("a").unwrap().0.lost, 3);
    }

    #[test]
    fn forgets_silent_hosts_and_keeps_last_sample() {
        let mut s = State::new(60_000, 120_000);
        s.insert(report("a", 1), addr(), 0);
        s.insert(report("b", 1), addr(), 100_000);
        assert!(s.prune(100_000).is_empty());
        // "a" is offline: the samples are old, but the newest stays.
        assert_eq!(s.latest("a").unwrap().1.t, 0);
        assert_eq!(s.prune(130_000), vec!["a".to_string()]);
        assert!(s.latest("a").is_none());
        assert!(s.latest("b").is_some());
    }

    #[test]
    fn rejects_invalid_reports_and_too_many_hosts() {
        let mut s = State::new(60_000, 600_000);
        let mut r = report("a", 1);
        r.cpu_threads = vec![0.0; MAX_THREADS + 1];
        assert_eq!(s.insert(r, addr(), 0), Insert::Invalid);
        let mut bad_disk = report("a", 1);
        bad_disk.disks = vec![proto::Disk { mount: "/".into(), total: 100, used: 200 }];
        assert_eq!(s.insert(bad_disk, addr(), 0), Insert::Invalid);
        let mut too_many_disks = report("a", 1);
        too_many_disks.disks = vec![proto::Disk { mount: "/".into(), total: 100, used: 10 }; MAX_DISKS + 1];
        assert_eq!(s.insert(too_many_disks, addr(), 0), Insert::Invalid);
        assert_eq!(s.insert(report("", 1), addr(), 0), Insert::Invalid);
        for i in 0..MAX_HOSTS {
            assert_eq!(s.insert(report(&format!("h{i}"), 1), addr(), 0), Insert::Accepted);
        }
        assert_eq!(s.insert(report("extra", 1), addr(), 0), Insert::TooManyHosts);
        assert_eq!(s.insert(report("h0", 2), addr(), 1), Insert::Accepted);
    }

    #[test]
    fn stores_and_validates_plugin_payloads() {
        let mut s = State::new(60_000, 600_000);

        let mut ok = report("a", 1);
        ok.plugins = vec![PluginData {
            tag: "box-locks".into(),
            payload: r#"{"mode":"shared","slots":4}"#.into(),
        }];
        assert_eq!(s.insert(ok, addr(), 0), Insert::Accepted);
        let (_, _, plugins) = s.latest("a").unwrap();
        assert_eq!(plugins["box-locks"]["mode"], "shared");

        // A later report with no plugins clears the stored plugin map.
        assert_eq!(s.insert(report("a", 2), addr(), 1000), Insert::Accepted);
        assert!(s.latest("a").unwrap().2.is_empty());

        // Invalid tag, invalid JSON, duplicate tag, and oversized payload fail.
        let mut bad_tag = report("a", 3);
        bad_tag.plugins = vec![PluginData { tag: "../x".into(), payload: "{}".into() }];
        assert_eq!(s.insert(bad_tag, addr(), 2000), Insert::Invalid);

        let mut bad_json = report("a", 3);
        bad_json.plugins = vec![PluginData { tag: "box-locks".into(), payload: "{bad".into() }];
        assert_eq!(s.insert(bad_json, addr(), 2000), Insert::Invalid);

        let mut dup = report("a", 3);
        dup.plugins = vec![
            PluginData { tag: "box-locks".into(), payload: "1".into() },
            PluginData { tag: "box-locks".into(), payload: "2".into() },
        ];
        assert_eq!(s.insert(dup, addr(), 2000), Insert::Invalid);

        let mut too_big = report("a", 3);
        too_big.plugins = vec![PluginData {
            tag: "box-locks".into(),
            payload: format!("\"{}\"", "x".repeat(MAX_PLUGIN_PAYLOAD_LEN)),
        }];
        assert_eq!(s.insert(too_big, addr(), 2000), Insert::Invalid);

        let mut too_many = report("a", 3);
        too_many.plugins = (0..=MAX_PLUGINS)
            .map(|i| PluginData { tag: format!("p{i}"), payload: "1".into() })
            .collect();
        assert_eq!(s.insert(too_many, addr(), 2000), Insert::Invalid);
    }
}
