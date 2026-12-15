//! Linux `/proc/self/mounts` parsing, shadowed/hidden mount detection, and
//! ZFS/Btrfs-aware disk capacity accounting.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::Path;

use super::super::volumes::{iter_mount_entries, mount_path, pool_of, ZfsUsage};
use super::super::{DiskInventory, DiskMount};

#[derive(Clone, Copy, Debug)]
pub(super) struct VolumeStat {
    pub total: u64,
    pub used: u64,
    pub avail: u64,
    pub fsid: u64,
}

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
    for (dev, path, fs) in iter_mount_entries(table).rev() {
        if !seen.insert(path) {
            continue;
        }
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
    let mut next = HashMap::new();
    let mut shadowed = Vec::new();
    for (device, path, kind) in iter_mount_entries(table).rev() {
        let ignored = is_ignored_fs(kind);
        let covering = next.insert(path, ignored);
        if covering == Some(true) && !ignored && device.starts_with('/') {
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

fn query_statvfs(mountpoint: &str) -> Option<VolumeStat> {
    let raw = rustix::fs::statvfs(mountpoint).ok()?;
    let unit = if raw.f_frsize > 0 { raw.f_frsize } else { raw.f_bsize };
    Some(VolumeStat {
        total: raw.f_blocks.saturating_mul(unit),
        used: raw.f_blocks.saturating_sub(raw.f_bfree).saturating_mul(unit),
        avail: raw.f_bavail.saturating_mul(unit),
        fsid: raw.f_fsid,
    })
}

fn build_btrfs_dev_index(sys_btrfs: &Path) -> HashMap<String, String> {
    let mut index = HashMap::new();
    let Ok(uuids) = fs::read_dir(sys_btrfs) else { return index };
    for entry in uuids.flatten() {
        let uuid_name = entry.file_name();
        let Some(uuid) = uuid_name.to_str() else { continue };
        let Ok(members) = fs::read_dir(entry.path().join("devices")) else { continue };
        let group_id = format!("btrfs:{uuid}");
        for member in members.flatten() {
            if let Some(dev_name) = member.file_name().to_str() {
                index.insert(format!("/dev/{dev_name}"), group_id.clone());
            }
        }
    }
    index
}

pub(super) fn scan_disks(table: &str, sys_btrfs: &Path) -> (u64, u64, Vec<DiskMount>) {
    scan_disks_with(table, sys_btrfs, query_statvfs)
}

pub(super) fn scan_disks_with(
    table: &str,
    sys_btrfs: &Path,
    mut stat_volume: impl FnMut(&str) -> Option<VolumeStat>,
) -> (u64, u64, Vec<DiskMount>) {
    let (entries, overlay) = live_mounts(table);
    let btrfs_index = if entries.iter().any(|&(_, _, fs)| fs == "btrfs") {
        build_btrfs_dev_index(sys_btrfs)
    } else {
        HashMap::new()
    };

    let mut seen_devs = HashSet::new();
    let mut seen_btrfs_ids: HashSet<u64> = HashSet::new();
    let mut zfs = ZfsUsage::default();
    let mut volumes = DiskInventory::default();

    for (dev, raw_mp, fs) in entries {
        if fs == "zfs" {
            zfs.record(dev, raw_mp, |mp| stat_volume(mp).map(|v| (v.used, v.avail)));
            continue;
        }
        let dev_key = if fs == "btrfs" { btrfs_index.get(dev).map_or(dev, String::as_str) } else { dev };
        if seen_devs.contains(dev_key) {
            continue;
        }
        let mount = mount_path(raw_mp);
        let Some(vol) = stat_volume(&mount) else { continue };
        if fs == "btrfs" && vol.fsid != 0 && !seen_btrfs_ids.insert(vol.fsid) {
            continue;
        }
        seen_devs.insert(dev_key);
        volumes.record(mount, vol.total, vol.used, || fs.to_owned());
    }

    for (_, pool) in zfs.pools() {
        let total = pool.size();
        volumes.record(pool.mount, total, pool.used, || "zfs".into());
    }

    if seen_devs.is_empty() && volumes.total == 0 {
        if let Some(fs) = overlay {
            if let Some(root) = stat_volume("/") {
                volumes.record("/", root.total, root.used, || fs.to_owned());
            }
        }
    }

    volumes.finish()
}

#[cfg(test)]
pub(super) fn sum_mount_usage(mounts: &[String]) -> (u64, u64) {
    mounts.iter().fold((0u64, 0u64), |(tot, used), mp| {
        match query_statvfs(mp.as_str()) {
            Some(vol) => (tot.saturating_add(vol.total), used.saturating_add(vol.used)),
            None => (tot, used),
        }
    })
}
