//! hostpulse agent: reads CPU, memory, swap, disk space and CPU temperature
//! values and sends one UDP datagram to the watcher at each interval.
//!
//! The agent keeps no connection state. If the watcher is not there, the
//! datagrams are lost and the agent continues.

mod disks;
mod plugins;

use std::net::{SocketAddr, ToSocketAddrs, UdpSocket};
use std::path::PathBuf;
use std::process::ExitCode;
use std::thread;
use std::time::{Duration, Instant};

use clap::Parser;
use disks::{DiskCollector, DiskSpec, parse_disk_spec};
use plugins::{PluginCollector, PluginConfig};
use proto::{Report, Temp};
use sysinfo::{Components, CpuRefreshKind, MemoryRefreshKind, RefreshKind, System};

/// The agent resolves the watcher address again after this number of sends.
const RESOLVE_EVERY: u32 = 60;
/// The maximum number of temperature sensors in one report.
const MAX_TEMPS: usize = 32;

#[derive(Parser, Debug)]
#[command(version, about = "Send host metrics to a hostpulse watcher over UDP")]
struct Args {
    /// The watcher address, HOST or HOST:PORT.
    #[arg(short, long, env = "HOSTPULSE_WATCHER")]
    watcher: String,

    /// The send interval in milliseconds. The minimum is 250.
    #[arg(short, long, env = "HOSTPULSE_INTERVAL_MS", default_value_t = 1000,
          value_parser = clap::value_parser!(u32).range(250..))]
    interval_ms: u32,

    /// The name to show on the dashboard. The default is the host name.
    #[arg(short, long, env = "HOSTPULSE_NAME")]
    name: Option<String>,

    /// Send all temperature sensors, not only the CPU sensors.
    #[arg(long, env = "HOSTPULSE_ALL_TEMPS")]
    all_temps: bool,

    /// Disk mount points to report, as MOUNT or MOUNT:LABEL. Repeat or separate with commas.
    #[arg(long = "disk", env = "HOSTPULSE_DISKS", value_delimiter = ',', value_parser = parse_disk_spec)]
    disks: Vec<DiskSpec>,

    /// Directory of executable plugin programs that print JSON to stdout.
    #[arg(long, env = "HOSTPULSE_PLUGIN_DIR")]
    plugin_dir: Option<PathBuf>,

    /// Directory of drop-in `<tag>.json` plugin data files.
    #[arg(long, env = "HOSTPULSE_PLUGIN_DATA_DIR")]
    plugin_data_dir: Option<PathBuf>,

    /// Interval to run executable plugins, in milliseconds. The minimum is 250.
    #[arg(long, env = "HOSTPULSE_PLUGIN_INTERVAL_MS", default_value_t = 5000,
          value_parser = clap::value_parser!(u64).range(250..))]
    plugin_interval_ms: u64,

    /// Timeout for one executable plugin run, in milliseconds. The minimum is 100.
    #[arg(long, env = "HOSTPULSE_PLUGIN_TIMEOUT_MS", default_value_t = 2000,
          value_parser = clap::value_parser!(u64).range(100..))]
    plugin_timeout_ms: u64,

    /// Print each report to stdout.
    #[arg(long)]
    verbose: bool,
}

fn main() -> ExitCode {
    let args = Args::parse();
    match run(args) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("hostpulse-agent: {e}");
            ExitCode::FAILURE
        }
    }
}

fn run(args: Args) -> Result<(), Box<dyn std::error::Error>> {
    let target = with_default_port(&args.watcher);
    let mut addr = resolve(&target)?;
    let mut socket = bind_for(addr)?;

    let mut collector = Collector::new(&args)?;
    let interval = Duration::from_millis(u64::from(args.interval_ms));
    eprintln!(
        "hostpulse-agent: sending \"{}\" to {target} ({addr}) each {} ms",
        collector.host, args.interval_ms
    );

    // CPU usage is the difference between two reads, so wait before the first read.
    thread::sleep(sysinfo::MINIMUM_CPU_UPDATE_INTERVAL.max(Duration::from_millis(250)));

    let mut buf = Vec::with_capacity(2048);
    let mut next = Instant::now();
    loop {
        let mut report = collector.collect();
        if args.verbose {
            println!("{report:?}");
        }

        let datagram = encode_fitted(&mut report, &mut buf)?;
        let failed = match socket.send_to(datagram, addr) {
            Ok(_) => false,
            Err(e) => {
                eprintln!("hostpulse-agent: send to {addr} failed: {e}");
                true
            }
        };

        // Resolve again from time to time and after an error, so that a DNS
        // change or a network change does not stop the reports.
        if failed || report.seq % RESOLVE_EVERY == 0 {
            match resolve(&target) {
                Ok(new_addr) if new_addr != addr => {
                    eprintln!("hostpulse-agent: watcher address is now {new_addr}");
                    if new_addr.is_ipv4() != addr.is_ipv4() {
                        socket = bind_for(new_addr)?;
                    }
                    addr = new_addr;
                }
                Ok(_) => {}
                Err(e) => eprintln!("hostpulse-agent: {e}"),
            }
        }

        next += interval;
        let now = Instant::now();
        if next > now {
            thread::sleep(next - now);
        } else {
            // The agent is late (for example after a suspend). Start again from now.
            next = now;
        }
    }
}

fn encode_fitted<'a>(
    report: &mut Report,
    buf: &'a mut Vec<u8>,
) -> Result<&'a [u8], Box<dyn std::error::Error>> {
    loop {
        let len = proto::encode(report, buf)?.len();
        if len <= proto::MAX_DATAGRAM || report.plugins.is_empty() {
            break;
        }
        // Drop the largest plugin payload so the core metrics still fit in one datagram.
        let idx = report
            .plugins
            .iter()
            .enumerate()
            .max_by_key(|(_, p)| p.payload.len())
            .map(|(i, _)| i)
            .unwrap();
        let dropped = report.plugins.remove(idx);
        eprintln!(
            "hostpulse-agent: drop plugin \"{}\" ({} bytes) to stay under {} bytes",
            dropped.tag,
            dropped.payload.len(),
            proto::MAX_DATAGRAM
        );
    }
    Ok(buf.as_slice())
}

fn with_default_port(target: &str) -> String {
    let has_port = match target.rsplit_once(':') {
        // "[::1]:47531" or "host:47531" has a port. "::1" or "[::1]" does not.
        Some((head, port)) => {
            port.parse::<u16>().is_ok() && (!head.contains(':') || head.ends_with(']'))
        }
        None => false,
    };
    if has_port {
        target.to_string()
    } else if target.contains(':') && !target.starts_with('[') {
        format!("[{target}]:{}", proto::DEFAULT_UDP_PORT)
    } else {
        format!("{target}:{}", proto::DEFAULT_UDP_PORT)
    }
}

fn resolve(target: &str) -> Result<SocketAddr, String> {
    let addrs: Vec<SocketAddr> = target
        .to_socket_addrs()
        .map_err(|e| format!("cannot resolve {target}: {e}"))?
        .collect();
    addrs
        .iter()
        .find(|a| a.is_ipv4())
        .or_else(|| addrs.first())
        .copied()
        .ok_or_else(|| format!("no address for {target}"))
}

fn bind_for(addr: SocketAddr) -> std::io::Result<UdpSocket> {
    if addr.is_ipv4() {
        UdpSocket::bind(("0.0.0.0", 0))
    } else {
        UdpSocket::bind(("::", 0))
    }
}

struct Collector {
    sys: System,
    components: Components,
    /// The indices in `components` of the sensors to send.
    temp_indices: Vec<usize>,
    disks: DiskCollector,
    plugins: PluginCollector,
    host: String,
    os: String,
    cpu_cores: u16,
    interval_ms: u32,
    seq: u32,
}

impl Collector {
    fn new(args: &Args) -> Result<Self, Box<dyn std::error::Error>> {
        let sys = System::new_with_specifics(
            RefreshKind::nothing()
                .with_cpu(CpuRefreshKind::nothing().with_usage())
                .with_memory(MemoryRefreshKind::everything()),
        )?;

        // Scan the sensors one time only. Each tick refreshes only the
        // selected sensors, which costs much less than a full scan.
        let components = Components::new_with_refreshed_list().unwrap_or_else(|e| {
            eprintln!("hostpulse-agent: no temperature sensors: {e}");
            Components::new().expect("empty sensor list")
        });
        let mut temp_indices: Vec<usize> = components
            .iter()
            .enumerate()
            .filter(|(_, c)| args.all_temps || is_cpu_sensor(c.label()))
            .map(|(i, _)| i)
            .collect();
        temp_indices.truncate(MAX_TEMPS);
        for &i in &temp_indices {
            eprintln!("hostpulse-agent: sensor \"{}\"", components[i].label());
        }
        let disks = DiskCollector::new(args.disks.clone());

        let host = args
            .name
            .clone()
            .or_else(|| System::host_name().ok())
            .unwrap_or_else(|| "unknown".to_string());
        let os = System::long_os_version()
            .ok()
            .unwrap_or_else(|| std::env::consts::OS.to_string());
        let cpu_cores = System::physical_core_count()
            .ok()
            .and_then(|n| u16::try_from(n).ok())
            .unwrap_or(0);
        let plugins = PluginCollector::new(PluginConfig {
            plugin_dir: args.plugin_dir.clone(),
            data_dir: args.plugin_data_dir.clone(),
            interval: Duration::from_millis(args.plugin_interval_ms),
            timeout: Duration::from_millis(args.plugin_timeout_ms),
            host: host.clone(),
        });

        Ok(Self {
            sys,
            components,
            temp_indices,
            disks,
            plugins,
            host,
            os,
            cpu_cores,
            interval_ms: args.interval_ms,
            seq: 0,
        })
    }

    fn collect(&mut self) -> Report {
        self.sys.refresh_cpu_usage();
        self.sys.refresh_memory();

        let mut temps = Vec::with_capacity(self.temp_indices.len());
        for &i in &self.temp_indices {
            let c = &mut self.components[i];
            c.refresh();
            if let Some(t) = c.temperature().filter(|t| t.is_finite() && *t > -40.0 && *t < 150.0) {
                temps.push(Temp { label: c.label().to_string(), celsius: t });
            }
        }
        let cpu_temp = temps
            .iter()
            .filter(|t| is_cpu_sensor(&t.label))
            .map(|t| t.celsius)
            .reduce(f32::max);

        let load = System::load_average()
            .map(|l| [l.one as f32, l.five as f32, l.fifteen as f32])
            .unwrap_or_default();

        self.seq = self.seq.wrapping_add(1);
        Report {
            host: self.host.clone(),
            os: self.os.clone(),
            seq: self.seq,
            interval_ms: self.interval_ms,
            uptime_s: System::uptime().unwrap_or(0),
            cpu_total: self.sys.global_cpu_usage(),
            cpu_threads: self.sys.cpus().iter().map(|c| c.usage()).collect(),
            cpu_cores: self.cpu_cores,
            load,
            mem_total: self.sys.total_memory(),
            mem_used: self.sys.used_memory(),
            swap_total: self.sys.total_swap(),
            swap_used: self.sys.used_swap(),
            cpu_temp,
            temps,
            disks: self.disks.collect(),
            plugins: self.plugins.collect(),
        }
    }
}

/// Returns true for a sensor label that measures the CPU.
///
/// Linux labels come from hwmon, for example "k10temp Tctl" or
/// "coretemp Package id 0". Intel Mac labels come from SMC, for example
/// "PECI CPU". Apple silicon labels come from IOHID, for example
/// "pACC MTR Temp Sensor2" (performance cores) or "PMU tdie1".
fn is_cpu_sensor(label: &str) -> bool {
    const MARKERS: &[&str] = &[
        "coretemp", "k10temp", "zenpower", "cpu", "tctl", "tdie", "tccd", "package id",
        "acc mtr", "peci", "soc_thermal",
    ];
    let label = label.to_ascii_lowercase();
    MARKERS.iter().any(|m| label.contains(m))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cpu_sensor_labels() {
        for label in [
            "k10temp Tctl",
            "k10temp Tccd1",
            "coretemp Package id 0",
            "coretemp Core 3",
            "cpu_thermal temp1",
            "zenpower Tdie",
            "PECI CPU",
            "CPU Proximity",
            "pACC MTR Temp Sensor2",
            "eACC MTR Temp Sensor0",
            "PMU tdie1",
        ] {
            assert!(is_cpu_sensor(label), "{label}");
        }
        for label in [
            "nvme Composite WD_BLACK",
            "amdgpu edge",
            "GPU MTR Temp Sensor1",
            "Battery",
            "NAND CH0 temp",
            "acpitz temp1",
        ] {
            assert!(!is_cpu_sensor(label), "{label}");
        }
    }

    #[test]
    fn default_port() {
        let p = proto::DEFAULT_UDP_PORT;
        assert_eq!(with_default_port("watcher"), format!("watcher:{p}"));
        assert_eq!(with_default_port("watcher:9000"), "watcher:9000");
        assert_eq!(with_default_port("10.0.0.5"), format!("10.0.0.5:{p}"));
        assert_eq!(with_default_port("10.0.0.5:9000"), "10.0.0.5:9000");
        assert_eq!(with_default_port("::1"), format!("[::1]:{p}"));
        assert_eq!(with_default_port("[::1]"), format!("[::1]:{p}"));
        assert_eq!(with_default_port("[::1]:9000"), "[::1]:9000");
    }

    #[test]
    fn encode_fitted_drops_largest_plugins_when_over_limit() {
        let mut report = Report {
            host: "box-01".into(),
            os: "Linux".into(),
            seq: 1,
            interval_ms: 1000,
            uptime_s: 10,
            cpu_total: 10.0,
            cpu_threads: vec![10.0],
            cpu_cores: 1,
            load: [0.1, 0.1, 0.1],
            mem_total: 1000,
            mem_used: 500,
            swap_total: 0,
            swap_used: 0,
            cpu_temp: None,
            temps: vec![],
            disks: vec![],
            plugins: (0..6)
                .map(|i| proto::PluginData {
                    tag: format!("p{i}"),
                    payload: format!("\"{}\"", "x".repeat(3500 + i * 50)),
                })
                .collect(),
        };
        let mut buf = Vec::new();
        let bytes = encode_fitted(&mut report, &mut buf).unwrap();
        assert!(bytes.len() <= proto::MAX_DATAGRAM);
        assert!(!report.plugins.is_empty());
        assert!(report.plugins.len() < 6);
        assert_eq!(proto::decode(bytes).unwrap(), report);
    }
}
