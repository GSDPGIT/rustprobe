//! Linux `/proc/self/mounts` parsing, shadowed/hidden mount detection, and
//! ZFS/Btrfs-aware disk capacity accounting.

use std::{collections::{HashMap, HashSet}, path::Path};
use super::super::hw_parsers::children;

use super::super::volumes::{iter_mount_entries, mount_path, pool_of, ZfsUsage};
use super::super::DiskInventory;

pub(super) use super::super::volumes::VolumeStat;

pub(super) fn is_ignored_fs(fs: &str) -> bool {
    // Subtypes such as fuse.sshfs follow their base filesystem, not a
    // partial prefix (e.g. nfs4foo). Split at most once per mount.
    let base = fs.split_once('.').map_or(fs, |(kind, _)| kind);
    matches!(
        base,
        "tmpfs"
            | "devtmpfs"
            | "proc"
            | "sysfs"
            | "cgroup"
            | "cgroup2"
            | "devpts"
            | "mqueue"
            | "hugetlbfs"
            | "debugfs"
            | "tracefs"
            | "securityfs"
            | "pstore"
            | "bpf"
            | "configfs"
            | "fusectl"
            | "binfmt_misc"
            | "autofs"
            | "squashfs"
            | "ramfs"
            | "efivarfs"
            | "nsfs"
            | "overlay"
            | "ecryptfs"
            | "fuse"
            | "rpc_pipefs"
            | "nfs"
            | "nfs4"
            | "cifs"
            | "smb3"
            | "ceph"
            | "glusterfs"
            | "9p"
    )
}

fn is_eligible_mount(dev: &str, fstype: &str) -> bool {
    match fstype {
        "zfs" => !dev.contains('@'),
        "btrfs" => true,
        _ => dev.starts_with('/') && !is_ignored_fs(fstype),
    }
}

// Newer mounts cover earlier entries, even when the new filesystem is
// excluded. Walk backwards to avoid indexing every row twice, then restore
// table order for stable device deduplication and per-pool tie breaking.
type Mount<'a> = (&'a str, &'a str, &'a str);

fn live_mounts(table: &str) -> (Vec<Mount<'_>>, Option<&str>) {
    let mut seen = HashSet::new();
    let mut overlay = None;
    let mut visible = Vec::new();
    let top = iter_mount_entries(table).rev().filter(|&(_, path, _)| seen.insert(path));
    for (dev, path, fs) in top {
        if path == "/" && matches!(fs, "overlay" | "fuse.fuse-overlayfs") {
            overlay = Some(fs);
        }
        if is_eligible_mount(dev, fs) {
            visible.push((dev, path, fs));
        }
    }
    visible.reverse();
    (visible, overlay)
}

// Keep raw paths borrowed until a caller needs to display or stat one.
fn collect_real_mounts(table: &str) -> impl Iterator<Item = (&str, &str)> {
    let (mut entries, overlay) = live_mounts(table);
    if entries.is_empty() && overlay.is_some() {
        entries.push(("/", "/", "overlay"));
    }
    let mut devices = HashSet::new();
    entries.into_iter().filter_map(move |(device, path, kind)| {
        let key = if kind == "zfs" { pool_of(device) } else { device };
        devices.insert(key).then_some((key, path))
    })
}

#[cfg(test)]
pub(super) fn list_real_mountpoints(table: &str) -> Vec<String> {
    collect_real_mounts(table).map(|(_, mp)| mount_path(mp).into_owned()).collect()
}

pub fn shadowed_mounts(table: &str) -> Vec<String> {
    let mut covered = HashSet::new();
    let mut shadowed = Vec::new();
    for (device, path, kind) in iter_mount_entries(table).rev() {
        if is_ignored_fs(kind) {
            covered.insert(path);
        } else if covered.remove(path) && device.starts_with('/') {
            shadowed.push(mount_path(path).into_owned());
        }
    }
    shadowed.reverse();
    shadowed
}

pub fn hidden_mounts(host_table: &str, self_table: &str) -> Vec<String> {
    let visible: HashSet<_> = collect_real_mounts(self_table).map(|(dev, _)| dev).collect();
    collect_real_mounts(host_table)
        .filter(|(dev, _)| !visible.contains(dev))
        .map(|(_, path)| mount_path(path).into_owned())
        .collect()
}

pub fn unreadable_mounts(table: &str) -> Vec<(String, rustix::io::Errno)> {
    collect_real_mounts(table)
        .filter_map(|(_, raw)| {
            let path = mount_path(raw);
            let error = rustix::fs::statvfs(path.as_ref()).err()?;
            Some((path.into_owned(), error))
        })
        .collect()
}

fn build_btrfs_dev_index(sys_btrfs: &Path) -> HashMap<String, String> {
    let mut index = HashMap::new();
    for uuid in children(sys_btrfs) {
        let Ok(name) = uuid.file_name().into_string() else { continue };
        let group = format!("btrfs:{name}");
        for device in children(&uuid.path().join("devices")) {
            if let Ok(dev) = device.file_name().into_string() {
                index.insert(format!("/dev/{dev}"), group.clone());
            }
        }
    }
    index
}

pub(super) fn scan_disks(table: &str, sys_btrfs: &Path, volumes: DiskInventory) -> DiskInventory {
    scan_disks_with(table, sys_btrfs, volumes, VolumeStat::read)
}

pub(super) fn scan_disks_with(
    table: &str,
    sys_btrfs: &Path,
    mut volumes: DiskInventory,
    mut stat_volume: impl FnMut(&str) -> Option<VolumeStat>,
) -> DiskInventory {
    let (entries, overlay) = live_mounts(table);
    let btrfs_index = std::cell::LazyCell::new(|| build_btrfs_dev_index(sys_btrfs));

    let mut seen_devs = HashSet::new();
    let mut seen_btrfs_ids: HashSet<u64> = HashSet::new();
    let mut zfs = ZfsUsage::default();

    for (dev, raw_mp, fs) in entries {
        let key = match fs {
            "zfs" => {
                zfs.record(dev, raw_mp, |mp| stat_volume(mp).map(VolumeStat::dataset));
                continue;
            }
            "btrfs" => {
                btrfs_index.get(dev).map_or(dev, String::as_str)
            }
            _ => dev,
        };
        let mount = mount_path(raw_mp);
        let measured = (!seen_devs.contains(key)).then(|| stat_volume(&mount)).flatten();
        if let Some(vol) = measured {
            if fs != "btrfs" || vol.fsid == 0 || seen_btrfs_ids.insert(vol.fsid) {
                seen_devs.insert(key);
                volumes.record(mount, vol.usage(), || fs.to_owned());
            }
        }
    }

    for (_, pool) in zfs.pools() {
        let total = pool.size();
        volumes.record(pool.mount, (total, pool.used), || "zfs".into());
    }

    if seen_devs.is_empty() && volumes.total == 0 {
        if let Some(fs) = overlay {
            if let Some(root) = stat_volume("/") {
                volumes.record("/", root.usage(), || fs.to_owned());
            }
        }
    }

    volumes
}

#[cfg(test)]
pub(super) fn sum_mount_usage(mounts: &[String]) -> (u64, u64) {
    mounts.iter().fold((0u64, 0u64), |(tot, used), mp| {
        match VolumeStat::read(mp) {
            Some(vol) => (tot.saturating_add(vol.total), used.saturating_add(vol.used)),
            None => (tot, used),
        }
    })
}
