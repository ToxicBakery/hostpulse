//! Local fixed disk space collection.
//!
//! Reads mounted filesystems from `sysinfo` and removes thumb drives,
//! external USB drives, optical media, disk images, network mounts, virtual
//! filesystems, and phone storage mounts.

use std::collections::{HashMap, HashSet};
#[cfg(any(target_os = "linux", test))]
use std::path::Path;
use std::time::{Duration, Instant};

use proto::Disk;
use sysinfo::{DiskRefreshKind, Disks};

/// The maximum number of disks in one report.
const MAX_DISKS: usize = 16;
/// The maximum byte length of a mount path or label that the watcher accepts.
const MAX_MOUNT_LEN: usize = 128;
/// How often the agent refreshes the disk list and disk space.
const REFRESH_INTERVAL: Duration = Duration::from_secs(5);

/// One user-configured disk mount point and its display label.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiskSpec {
    pub mount: String,
    pub label: String,
}

/// Parses a `--disk` value in the form `MOUNT` or `MOUNT:LABEL`.
pub fn parse_disk_spec(raw: &str) -> Result<DiskSpec, String> {
    let (mount_raw, label_raw) = match raw.split_once(':') {
        Some((m, l)) => (m, l),
        None => (raw, ""),
    };
    let mount = normalize_mount(mount_raw);
    if mount.is_empty() || !mount.starts_with('/') {
        return Err(format!("disk mount must start with '/': \"{raw}\""));
    }
    let label = if raw.contains(':') { label_raw.to_string() } else { mount.clone() };
    if label.is_empty() {
        return Err(format!("disk label must not be empty: \"{raw}\""));
    }
    if label.len() > MAX_MOUNT_LEN {
        return Err(format!("disk label exceeds {MAX_MOUNT_LEN} bytes: \"{label}\""));
    }
    Ok(DiskSpec { mount, label })
}

fn normalize_mount(m: &str) -> String {
    if m.is_empty() {
        return String::new();
    }
    let trimmed = m.trim_end_matches('/');
    if trimmed.is_empty() { "/".to_string() } else { trimmed.to_string() }
}

pub struct DiskCollector {
    disks: Disks,
    configured: Vec<DiskSpec>,
    warned: HashSet<String>,
    cached: Vec<Disk>,
    last_refresh: Option<Instant>,
}

impl DiskCollector {
    pub fn new(mut configured: Vec<DiskSpec>) -> Self {
        configured.truncate(MAX_DISKS);
        let disks = Disks::new().unwrap_or_else(|e| {
            eprintln!("hostpulse-agent: no disk list: {e}");
            Disks::new().expect("empty disk list")
        });
        let mut collector = Self {
            disks,
            configured,
            warned: HashSet::new(),
            cached: Vec::new(),
            last_refresh: None,
        };
        collector.refresh();
        for d in &collector.cached {
            eprintln!("hostpulse-agent: disk \"{}\"", d.mount);
        }
        collector
    }

    pub fn collect(&mut self) -> Vec<Disk> {
        let stale = self.last_refresh.is_none_or(|t| t.elapsed() >= REFRESH_INTERVAL);
        if stale {
            self.refresh();
        }
        self.cached.clone()
    }

    fn refresh(&mut self) {
        self.disks.refresh_specifics(true, DiskRefreshKind::nothing().with_storage());
        if self.configured.is_empty() {
            let raw: Vec<RawDisk> = self.disks.iter().map(RawDisk::from_sysinfo).collect();
            self.cached = select_disks(raw);
        } else {
            let by_mount: HashMap<String, (u64, u64)> = self
                .disks
                .iter()
                .filter(|d| d.total_space() > 0)
                .map(|d| {
                    let mount = normalize_mount(&d.mount_point().to_string_lossy());
                    (mount, (d.total_space(), d.available_space()))
                })
                .collect();
            self.cached = select_configured_disks(&self.configured, &by_mount, &mut self.warned);
        }
        self.last_refresh = Some(Instant::now());
    }
}

fn select_configured_disks(
    configured: &[DiskSpec],
    by_mount: &HashMap<String, (u64, u64)>,
    warned: &mut HashSet<String>,
) -> Vec<Disk> {
    let mut out = Vec::with_capacity(configured.len());
    for spec in configured.iter().take(MAX_DISKS) {
        let stats = by_mount.get(&spec.mount).copied().or_else(|| {
            let canon = std::fs::canonicalize(&spec.mount).ok()?;
            let key = normalize_mount(&canon.to_string_lossy());
            by_mount.get(&key).copied()
        });
        match stats {
            Some((total, available)) => {
                warned.remove(&spec.mount);
                out.push(Disk {
                    mount: spec.label.clone(),
                    total,
                    used: total.saturating_sub(available),
                });
            }
            None => {
                if warned.insert(spec.mount.clone()) {
                    match std::fs::metadata(&spec.mount) {
                        Err(e) => eprintln!(
                            "hostpulse-agent: disk \"{}\" is not accessible: {e}",
                            spec.mount
                        ),
                        Ok(_) => eprintln!(
                            "hostpulse-agent: disk \"{}\" is not a mounted filesystem",
                            spec.mount
                        ),
                    }
                }
            }
        }
    }
    out
}

#[derive(Debug, Clone)]
struct RawDisk {
    device_key: String,
    mount: String,
    fs: String,
    total: u64,
    available: u64,
    removable: bool,
    platform_ignored: bool,
}

impl RawDisk {
    fn from_sysinfo(disk: &sysinfo::Disk) -> Self {
        let mount = disk.mount_point().to_string_lossy().into_owned();
        let fs = disk.file_system().to_string_lossy().to_ascii_lowercase();
        let device = disk.name().to_string_lossy().into_owned();
        let (device_key, platform_ignored) = platform_inspect(&device, &mount, &fs);
        Self {
            device_key,
            mount,
            fs,
            total: disk.total_space(),
            available: disk.available_space(),
            removable: disk.is_removable(),
            platform_ignored,
        }
    }
}

#[cfg(target_os = "linux")]
fn platform_inspect(device: &str, mount: &str, fs: &str) -> (String, bool) {
    let canonical = if device.starts_with("/dev/") {
        std::fs::canonicalize(device)
            .ok()
            .and_then(|p| p.to_str().map(str::to_owned))
            .unwrap_or_else(|| device.to_string())
    } else {
        device.to_string()
    };
    let ignored = linux_device_is_temporary(&canonical, mount, fs, Path::new("/sys/class/block"));
    (canonical, ignored)
}

#[cfg(not(target_os = "linux"))]
fn platform_inspect(_device: &str, mount: &str, _fs: &str) -> (String, bool) {
    // On macOS, sysinfo sets `disk.name()` to the volume label, not the device
    // node. Use the mount path as the key.
    (mount.to_string(), false)
}

fn select_disks(raw: Vec<RawDisk>) -> Vec<Disk> {
    let mut by_device: HashMap<String, RawDisk> = HashMap::new();
    for item in raw {
        if !keep_raw(&item) {
            continue;
        }
        match by_device.get(&item.device_key) {
            Some(existing) if !prefer_mount(&item.mount, &existing.mount) => {}
            _ => {
                by_device.insert(item.device_key.clone(), item);
            }
        }
    }

    let mut disks: Vec<Disk> = by_device
        .into_values()
        .map(|d| Disk { mount: d.mount, total: d.total, used: d.total.saturating_sub(d.available) })
        .collect();
    disks.sort_by(|a, b| (a.mount != "/").cmp(&(b.mount != "/")).then_with(|| a.mount.cmp(&b.mount)));
    disks.truncate(MAX_DISKS);
    disks
}

fn keep_raw(d: &RawDisk) -> bool {
    if d.total == 0 || d.platform_ignored {
        return false;
    }
    if d.removable && d.mount != "/" {
        return false;
    }
    if is_ignored_fs(&d.fs) || is_ignored_mount(&d.mount) {
        return false;
    }
    true
}

fn prefer_mount(candidate: &str, existing: &str) -> bool {
    (candidate.len(), candidate) < (existing.len(), existing)
}

/// Returns true for pseudo, memory, optical, network, container, or user-space
/// FUSE filesystems (which include MTP, PTP, GVFS, and phone mounts).
fn is_ignored_fs(fs: &str) -> bool {
    if fs.is_empty() || fs == "fuse" || fs.starts_with("fuse.") {
        return true;
    }
    matches!(
        fs,
        "tmpfs"
            | "ramfs"
            | "devtmpfs"
            | "rootfs"
            | "proc"
            | "procfs"
            | "sysfs"
            | "cgroup"
            | "cgroup2"
            | "devpts"
            | "devfs"
            | "debugfs"
            | "tracefs"
            | "securityfs"
            | "selinuxfs"
            | "pstore"
            | "efivarfs"
            | "bpf"
            | "configfs"
            | "fusectl"
            | "hugetlbfs"
            | "mqueue"
            | "nsfs"
            | "autofs"
            | "binfmt_misc"
            | "rpc_pipefs"
            | "fdescfs"
            | "nullfs"
            | "linprocfs"
            | "linsysfs"
            | "overlay"
            | "overlayfs"
            | "aufs"
            | "squashfs"
            | "erofs"
            | "cramfs"
            | "romfs"
            | "iso9660"
            | "cd9660"
            | "udf"
            | "cdfs"
            | "nfs"
            | "nfs4"
            | "cifs"
            | "smb"
            | "smbfs"
            | "smb3"
            | "afpfs"
            | "webdav"
            | "davfs"
            | "9p"
            | "ceph"
            | "glusterfs"
            | "lustre"
            | "afs"
            | "ncpfs"
            | "sshfs"
            | "virtiofs"
            | "macfuse"
            | "osxfuse"
            | "fusefs"
            | "fuse-t"
            | "mtmfs"
            | "lifs"
    )
}

fn has_path_prefix(path: &str, prefix: &str) -> bool {
    path == prefix || path.strip_prefix(prefix).is_some_and(|rest| rest.starts_with('/'))
}

/// Returns true for mount paths used for boot partitions, removable media,
/// containers, snaps, pseudo filesystems, or macOS system helper volumes.
fn is_ignored_mount(mount: &str) -> bool {
    if mount.is_empty() || mount.len() > MAX_MOUNT_LEN {
        return true;
    }
    const PREFIXES: &[&str] = &[
        "/boot",
        "/efi",
        "/media",
        "/run",
        "/snap",
        "/sys",
        "/proc",
        "/dev",
        "/var/lib/docker",
        "/var/lib/containers",
        "/var/lib/kubelet",
        "/var/snap",
        "/var/run",
        "/System/Volumes",
        "/Library/Developer",
        "/private/var",
    ];
    PREFIXES.iter().any(|p| has_path_prefix(mount, p))
}

#[cfg(any(target_os = "linux", test))]
fn is_ignored_block_name(name: &str) -> bool {
    const PREFIXES: &[&str] = &["loop", "ram", "zram", "sr", "scd", "fd", "nbd"];
    PREFIXES.iter().any(|p| {
        name.strip_prefix(p).is_some_and(|rest| rest.bytes().next().is_some_and(|b| b.is_ascii_digit()))
    })
}

#[cfg(any(target_os = "linux", test))]
fn is_external_sysfs_path(path: &Path) -> bool {
    use std::path::Component;
    for comp in path.components() {
        let Component::Normal(part) = comp else { continue };
        let Some(s) = part.to_str() else { continue };
        if s == "usb"
            || s == "ieee1394"
            || s == "firewire"
            || s.strip_prefix("usb")
                .is_some_and(|rest| !rest.is_empty() && rest.bytes().all(|b| b.is_ascii_digit()))
        {
            return true;
        }
    }
    false
}

#[cfg(any(target_os = "linux", test))]
fn linux_device_is_temporary(device: &str, mount: &str, fs: &str, sys_block_dir: &Path) -> bool {
    // ZFS datasets use pool/dataset names instead of /dev paths.
    if fs == "zfs" {
        return false;
    }
    let Some(block_name) = device.strip_prefix("/dev/") else {
        return true;
    };
    if block_name.is_empty() || block_name.contains('/') || is_ignored_block_name(block_name) {
        return true;
    }
    // Always keep the root filesystem of the host.
    if mount == "/" {
        return false;
    }
    let is_boot = has_path_prefix(mount, "/boot");
    let mut visited = std::collections::HashSet::new();
    sysfs_block_is_removable(sys_block_dir, block_name, is_boot, &mut visited)
}

#[cfg(any(target_os = "linux", test))]
fn sysfs_block_is_removable(
    sys_block_dir: &Path,
    name: &str,
    is_boot: bool,
    visited: &mut std::collections::HashSet<String>,
) -> bool {
    if visited.len() >= 32 || !visited.insert(name.to_string()) {
        return false;
    }
    if is_ignored_block_name(name) {
        return true;
    }

    let entry = sys_block_dir.join(name);
    if !entry.exists() {
        return false;
    }

    if entry.join("partition").exists() {
        let parent_name = std::fs::canonicalize(&entry)
            .ok()
            .and_then(|p| p.parent()?.file_name()?.to_str().map(str::to_owned));
        if let Some(parent) = parent_name {
            return sysfs_block_is_removable(sys_block_dir, &parent, is_boot, visited);
        }
        return false;
    }

    if std::fs::read_to_string(entry.join("removable")).is_ok_and(|s| s.trim() == "1") {
        return true;
    }

    if std::fs::canonicalize(&entry).is_ok_and(|canon| is_external_sysfs_path(&canon)) {
        return true;
    }

    // Some PCIe SD card readers set removable=0. Reject SD cards for non-boot
    // mounts, while internal eMMC uses type "MMC".
    if !is_boot && std::fs::read_to_string(entry.join("device/type")).is_ok_and(|s| s.trim() == "SD") {
        return true;
    }

    if let Ok(slaves) = std::fs::read_dir(entry.join("slaves")) {
        for slave in slaves.flatten() {
            if let Some(slave_name) = slave.file_name().to_str()
                && sysfs_block_is_removable(sys_block_dir, slave_name, is_boot, visited)
            {
                return true;
            }
        }
    }

    false
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::path::PathBuf;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn raw(device_key: &str, mount: &str, fs: &str, total: u64, available: u64) -> RawDisk {
        RawDisk {
            device_key: device_key.into(),
            mount: mount.into(),
            fs: fs.into(),
            total,
            available,
            removable: false,
            platform_ignored: false,
        }
    }

    #[test]
    fn filters_removable_phone_virtual_and_network_mounts() {
        let mut usb = raw("/dev/sdb1", "/mnt/usb", "vfat", 32 << 30, 10 << 30);
        usb.removable = true;

        let mut phone_mass = raw("/dev/sdc1", "/mnt/phone", "exfat", 128 << 30, 50 << 30);
        phone_mass.platform_ignored = true;

        let disks = select_disks(vec![
            raw("/dev/dm-1", "/", "ext4", 1000, 400),
            raw("/dev/dm-3", "/home/work", "ext4", 2000, 1500),
            usb,
            phone_mass,
            raw("gvfsd-fuse", "/mnt/android", "fuse.gvfsd-fuse", 128 << 30, 50 << 30),
            raw("jmtpfs", "/mnt/pixel", "fuse.jmtpfs", 128 << 30, 50 << 30),
            raw("ifuse", "/mnt/iphone", "fuse.ifuse", 128 << 30, 50 << 30),
            raw("/dev/sdd1", "/media/user/THUMB", "exfat", 64 << 30, 60 << 30),
            raw("/dev/sde1", "/run/media/user/USB", "vfat", 16 << 30, 8 << 30),
            raw("overlay", "/var/lib/docker/overlay2/abc/merged", "overlay", 1000, 400),
            raw("nas:/data", "/mnt/nas", "nfs4", 4000, 2000),
            raw("/dev/disk3s5", "/System/Volumes/Data", "apfs", 1000, 400),
            raw("/dev/nvme0n1p4", "/mnt/empty", "ext4", 0, 0),
        ]);

        assert_eq!(
            disks,
            vec![
                Disk { mount: "/".into(), total: 1000, used: 600 },
                Disk { mount: "/home/work".into(), total: 2000, used: 500 },
            ]
        );
    }

    #[test]
    fn deduplicates_bind_mounts_ignores_boot_and_sorts_root_first() {
        let disks = select_disks(vec![
            raw("/dev/dm-1", "/srv/bind", "ext4", 1000, 200),
            raw("/dev/nvme1n1p2", "/boot", "ext4", 500, 300),
            raw("/dev/nvme1n1p1", "/boot/efi", "vfat", 500, 490),
            raw("/dev/nvme1n1p4", "/efi", "vfat", 500, 490),
            raw("/dev/dm-1", "/", "ext4", 1000, 200),
            raw("/dev/dm-2", "/data", "xfs", 4000, 1000),
            raw("/dev/dm-3", "/archive", "ext4", 2000, 500),
        ]);

        assert_eq!(
            disks,
            vec![
                Disk { mount: "/".into(), total: 1000, used: 800 },
                Disk { mount: "/archive".into(), total: 2000, used: 1500 },
                Disk { mount: "/data".into(), total: 4000, used: 3000 },
            ]
        );
    }

    #[test]
    fn parses_and_selects_configured_disks_in_order() {
        let specs = vec![
            parse_disk_spec("/").unwrap(),
            parse_disk_spec("/home/alice/projects/:/projects").unwrap(),
            parse_disk_spec("/home/alice/data:/data").unwrap(),
        ];
        assert_eq!(specs[0], DiskSpec { mount: "/".into(), label: "/".into() });
        assert_eq!(
            specs[1],
            DiskSpec { mount: "/home/alice/projects".into(), label: "/projects".into() }
        );
        assert!(parse_disk_spec("").is_err());
        assert!(parse_disk_spec("relative/path").is_err());
        assert!(parse_disk_spec("/data:").is_err());
        assert!(parse_disk_spec(":label").is_err());

        let mut by_mount = HashMap::new();
        by_mount.insert("/".into(), (1000, 300));
        by_mount.insert("/boot".into(), (500, 400));
        by_mount.insert("/home/alice/projects".into(), (2000, 1500));
        by_mount.insert("/home/alice/data".into(), (4000, 1000));

        let mut warned = HashSet::new();
        let selected = select_configured_disks(&specs, &by_mount, &mut warned);
        assert_eq!(
            selected,
            vec![
                Disk { mount: "/".into(), total: 1000, used: 700 },
                Disk { mount: "/projects".into(), total: 2000, used: 500 },
                Disk { mount: "/data".into(), total: 4000, used: 3000 },
            ]
        );
        assert!(warned.is_empty());
    }

    #[test]
    fn keeps_internal_fuseblk_and_zfs_and_root_on_removable() {
        let mut pi_root = raw("/dev/mmcblk0p2", "/", "ext4", 64 << 30, 30 << 30);
        pi_root.removable = true;

        let disks = select_disks(vec![
            pi_root,
            raw("/dev/nvme0n1p4", "/mnt/win", "fuseblk", 500 << 30, 100 << 30),
            raw("tank/data", "/tank", "zfs", 8000 << 30, 4000 << 30),
        ]);

        assert_eq!(disks.len(), 3);
        assert_eq!(disks[0].mount, "/");
        assert_eq!(disks[1].mount, "/mnt/win");
        assert_eq!(disks[2].mount, "/tank");
    }

    #[test]
    fn checks_external_sysfs_paths_and_block_names() {
        assert!(is_external_sysfs_path(Path::new(
            "/sys/devices/pci0000:00/0000:00:14.0/usb2/2-1/2-1:1.0/host4/target4:0:0/4:0:0:0/block/sdb"
        )));
        assert!(is_external_sysfs_path(Path::new(
            "/sys/devices/pci0000:00/firewire/fw0/block/sdc"
        )));
        assert!(!is_external_sysfs_path(Path::new(
            "/sys/devices/pci0000:00/0000:00:03.3/0000:01:00.0/nvme/nvme1/nvme1n1"
        )));
        assert!(!is_external_sysfs_path(Path::new(
            "/sys/devices/pci0000:00/0000:00:17.0/ata1/host0/target0:0:0/0:0:0:0/block/sda"
        )));

        for ignored in ["loop0", "loop73", "ram0", "zram0", "sr0", "scd0", "fd0", "nbd0"] {
            assert!(is_ignored_block_name(ignored), "{ignored}");
        }
        for kept in ["sda", "sdb1", "nvme0n1p1", "dm-0", "md0", "vda1", "mmcblk0p1"] {
            assert!(!is_ignored_block_name(kept), "{kept}");
        }
    }

    #[test]
    fn walks_sysfs_partitions_usb_paths_and_dm_slaves() {
        let nonce = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
        let root: PathBuf = std::env::temp_dir().join(format!("hostpulse-sysfs-test-{nonce}"));
        let devices = root.join("devices");
        let sys_block = root.join("class/block");
        fs::create_dir_all(&sys_block).unwrap();

        // Fixed NVMe disk with a partition and a dm-crypt layer above it.
        let nvme_dir = devices.join("pci0000:00/nvme/nvme0/nvme0n1");
        let nvme_p1 = nvme_dir.join("nvme0n1p1");
        fs::create_dir_all(&nvme_p1).unwrap();
        fs::write(nvme_dir.join("removable"), "0\n").unwrap();
        fs::write(nvme_p1.join("partition"), "1\n").unwrap();

        let dm_fixed = devices.join("virtual/block/dm-1");
        fs::create_dir_all(dm_fixed.join("slaves")).unwrap();
        fs::write(dm_fixed.join("removable"), "0\n").unwrap();

        // External USB disk with removable=0 (like many USB SSD enclosures and
        // phones) and a dm-crypt layer above its partition.
        let usb_dir = devices.join("pci0000:00/usb2/2-1/block/sdb");
        let usb_p1 = usb_dir.join("sdb1");
        fs::create_dir_all(&usb_p1).unwrap();
        fs::write(usb_dir.join("removable"), "0\n").unwrap();
        fs::write(usb_p1.join("partition"), "1\n").unwrap();

        let dm_usb = devices.join("virtual/block/dm-2");
        fs::create_dir_all(dm_usb.join("slaves")).unwrap();
        fs::write(dm_usb.join("removable"), "0\n").unwrap();

        // Removable thumb drive with removable=1.
        let thumb_dir = devices.join("pci0000:00/ata1/block/sdc");
        fs::create_dir_all(&thumb_dir).unwrap();
        fs::write(thumb_dir.join("removable"), "1\n").unwrap();

        // PCIe SD card reader that reports removable=0 with device/type=SD.
        let sd_dir = devices.join("pci0000:00/mmc_host/mmc0/block/mmcblk0");
        fs::create_dir_all(sd_dir.join("device")).unwrap();
        fs::write(sd_dir.join("removable"), "0\n").unwrap();
        fs::write(sd_dir.join("device/type"), "SD\n").unwrap();

        #[cfg(unix)]
        {
            use std::os::unix::fs::symlink;
            symlink(&nvme_dir, sys_block.join("nvme0n1")).unwrap();
            symlink(&nvme_p1, sys_block.join("nvme0n1p1")).unwrap();
            symlink(&dm_fixed, sys_block.join("dm-1")).unwrap();
            symlink(&nvme_p1, dm_fixed.join("slaves/nvme0n1p1")).unwrap();

            symlink(&usb_dir, sys_block.join("sdb")).unwrap();
            symlink(&usb_p1, sys_block.join("sdb1")).unwrap();
            symlink(&dm_usb, sys_block.join("dm-2")).unwrap();
            symlink(&usb_p1, dm_usb.join("slaves/sdb1")).unwrap();

            symlink(&thumb_dir, sys_block.join("sdc")).unwrap();
            symlink(&sd_dir, sys_block.join("mmcblk0")).unwrap();
        }

        assert!(!linux_device_is_temporary("/dev/dm-1", "/home", "ext4", &sys_block));
        assert!(!linux_device_is_temporary("/dev/nvme0n1p1", "/boot", "ext4", &sys_block));
        assert!(linux_device_is_temporary("/dev/sdb1", "/mnt/ext", "ext4", &sys_block));
        assert!(linux_device_is_temporary("/dev/dm-2", "/mnt/secret", "ext4", &sys_block));
        assert!(linux_device_is_temporary("/dev/sdc", "/mnt/thumb", "vfat", &sys_block));
        assert!(linux_device_is_temporary("/dev/mmcblk0", "/mnt/sd", "exfat", &sys_block));
        assert!(!linux_device_is_temporary("/dev/mmcblk0", "/boot/firmware", "vfat", &sys_block));
        assert!(!linux_device_is_temporary("/dev/sdb1", "/", "ext4", &sys_block));
        assert!(linux_device_is_temporary("jmtpfs", "/mnt/phone", "fuse.jmtpfs", &sys_block));
        assert!(linux_device_is_temporary("/dev/sr0", "/mnt/cd", "iso9660", &sys_block));
        assert!(!linux_device_is_temporary("rpool/data", "/data", "zfs", &sys_block));

        let _ = fs::remove_dir_all(&root);
    }
}
