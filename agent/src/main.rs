//! hostpulse agent: reads CPU, memory, swap, disk space and CPU temperature
//! values and sends one UDP datagram to the watcher at each interval.
//!
//! The agent keeps no connection state. If the watcher is not there, the
//! datagrams are lost and the agent continues.

mod disks;

use std::net::{SocketAddr, ToSocketAddrs, UdpSocket};
use std::process::ExitCode;
use std::thread;
use std::time::{Duration, Instant};

use clap::Parser;
use disks::DiskCollector;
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
        let report = collector.collect();
        if args.verbose {
            println!("{report:?}");
        }

        let datagram = proto::encode(&report, &mut buf)?;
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
        let disks = DiskCollector::new();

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

        Ok(Self {
            sys,
            components,
            temp_indices,
            disks,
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
}
