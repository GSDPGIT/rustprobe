//! Linux `/proc/self/mounts` parsing, shadowed/hidden mount detection, and
//! ZFS/Btrfs-aware disk capacity accounting.

use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::Path;

use super::super::{DiskMount, MAX_DISK_MOUNTS, MIN_DISK_MOUNT_BYTES};

#[derive(Clone, Copy, Debug)]
pub(super) struct VolumeStat {
    pub total: u64,
    pub used: u64,
    pub avail: u64,
    pub fsid: u64,
}

struct ZfsPoolAcc {
    pool: String,
    shortest_mount: String,
    used: u64,
    max_avail: u64,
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

pub(super) fn iter_mount_entries(table: &str) -> impl Iterator<Item = (&str, &str, &str)> {
    table.lines().filter_map(|row| {
        let mut cols = row.split_whitespace();
        Some((cols.next()?, cols.next()?, cols.next()?))
    })
}

fn decode_mount_path(raw: &str) -> String {
    if raw.contains("\\040") { raw.replace("\\040", " ") } else { raw.to_string() }
}

fn is_eligible_mount(dev: &str, fstype: &str) -> bool {
    if is_ignored_fs(fstype) {
        return false;
    }
    if !dev.starts_with('/') && fstype != "zfs" && fstype != "btrfs" {
        return false;
    }
    !(fstype == "zfs" && dev.contains('@'))
}

fn overlay_root_fstype<'a>(
    entries: &[(&'a str, &'a str, &'a str)],
    topmost: &HashMap<&'a str, usize>,
) -> Option<&'a str> {
    let &idx = topmost.get("/")?;
    let fs = entries[idx].2;
    matches!(fs, "overlay" | "fuse.fuse-overlayfs").then_some(fs)
}

fn collect_real_mounts(table: &str) -> Vec<(String, String)> {
    let entries: Vec<(&str, &str, &str)> = iter_mount_entries(table).collect();
    let topmost: HashMap<&str, usize> =
        entries.iter().enumerate().map(|(idx, &(_, mp, _))| (mp, idx)).collect();
    let mut results: Vec<(String, String)> = Vec::new();

    for (idx, &(dev, mp, fs)) in entries.iter().enumerate() {
        if topmost.get(mp) != Some(&idx) || !is_eligible_mount(dev, fs) {
            continue;
        }
        let dedup_key = if fs == "zfs" { dev.split('/').next().unwrap_or(dev) } else { dev };
        if !results.iter().any(|(existing, _)| existing == dedup_key) {
            results.push((dedup_key.to_string(), decode_mount_path(mp)));
        }
    }
    if results.is_empty() && overlay_root_fstype(&entries, &topmost).is_some() {
        results.push(("/".to_string(), "/".to_string()));
    }
    results
}

#[cfg(test)]
pub(super) fn list_real_mountpoints(table: &str) -> Vec<String> {
    collect_real_mounts(table).into_iter().map(|(_, mp)| mp).collect()
}

pub fn shadowed_mounts(table: &str) -> Vec<String> {
    let entries: Vec<(&str, &str, &str)> = iter_mount_entries(table).collect();
    entries
        .iter()
        .enumerate()
        .filter_map(|(idx, &(dev, mp, fs))| {
            if !dev.starts_with('/') || is_ignored_fs(fs) {
                return None;
            }
            let covered_by_virtual = entries[idx + 1..]
                .iter()
                .find(|(_, later_mp, _)| *later_mp == mp)
                .is_some_and(|(_, _, later_fs)| is_ignored_fs(later_fs));
            covered_by_virtual.then(|| decode_mount_path(mp))
        })
        .collect()
}

pub fn hidden_mounts(host_table: &str, self_table: &str) -> Vec<String> {
    let visible_devs: HashSet<String> =
        collect_real_mounts(self_table).into_iter().map(|(dev, _)| dev).collect();
    collect_real_mounts(host_table)
        .into_iter()
        .filter(|(dev, _)| !visible_devs.contains(dev))
        .map(|(_, mp)| mp)
        .collect()
}

pub fn unreadable_mounts(table: &str) -> Vec<(String, rustix::io::Errno)> {
    collect_real_mounts(table)
        .into_iter()
        .filter_map(|(_, mp)| rustix::fs::statvfs(mp.as_str()).err().map(|err| (mp, err)))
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
    let entries: Vec<(&str, &str, &str)> = iter_mount_entries(table).collect();
    let topmost: HashMap<&str, usize> =
        entries.iter().enumerate().map(|(idx, &(_, mp, _))| (mp, idx)).collect();
    let btrfs_index = if entries.iter().any(|&(_, _, fs)| fs == "btrfs") {
        build_btrfs_dev_index(sys_btrfs)
    } else {
        HashMap::new()
    };

    let mut seen_devs: HashSet<String> = HashSet::new();
    let mut seen_btrfs_ids: HashSet<u64> = HashSet::new();
    let mut seen_zfs_sets: HashSet<&str> = HashSet::new();
    let mut zfs_acc: Vec<ZfsPoolAcc> = Vec::new();
    let mut sum_total = 0u64;
    let mut sum_used = 0u64;
    let mut breakdown: Vec<DiskMount> = Vec::new();

    fn push_volume(
        sum_total: &mut u64,
        sum_used: &mut u64,
        breakdown: &mut Vec<DiskMount>,
        mount: String,
        fs: &str,
        total: u64,
        used: u64,
    ) {
        *sum_total = sum_total.saturating_add(total);
        *sum_used = sum_used.saturating_add(used);
        if total > MIN_DISK_MOUNT_BYTES {
            breakdown.push(DiskMount { mount, fs: fs.to_string(), total, used });
        }
    }

    for (idx, &(dev, raw_mp, fs)) in entries.iter().enumerate() {
        if topmost.get(raw_mp) != Some(&idx) || !is_eligible_mount(dev, fs) {
            continue;
        }
        let mount = decode_mount_path(raw_mp);
        if fs == "zfs" {
            if !seen_zfs_sets.insert(dev) {
                continue;
            }
            let Some(vol) = stat_volume(&mount) else { continue };
            let pool_name = dev.split('/').next().unwrap_or(dev);
            if let Some(acc) = zfs_acc.iter_mut().find(|item| item.pool == pool_name) {
                acc.used = acc.used.saturating_add(vol.used);
                acc.max_avail = acc.max_avail.max(vol.avail);
                if mount.len() < acc.shortest_mount.len() {
                    acc.shortest_mount = mount;
                }
            } else {
                zfs_acc.push(ZfsPoolAcc {
                    pool: pool_name.to_string(),
                    shortest_mount: mount,
                    used: vol.used,
                    max_avail: vol.avail,
                });
            }
            continue;
        }

        let dev_key = if fs == "btrfs" { btrfs_index.get(dev).map_or(dev, String::as_str) } else { dev };
        if seen_devs.contains(dev_key) {
            continue;
        }
        let Some(vol) = stat_volume(&mount) else { continue };
        if fs == "btrfs" && vol.fsid != 0 && !seen_btrfs_ids.insert(vol.fsid) {
            continue;
        }
        seen_devs.insert(dev_key.to_string());
        push_volume(&mut sum_total, &mut sum_used, &mut breakdown, mount, fs, vol.total, vol.used);
    }

    for pool in zfs_acc {
        push_volume(
            &mut sum_total,
            &mut sum_used,
            &mut breakdown,
            pool.shortest_mount,
            "zfs",
            pool.used.saturating_add(pool.max_avail),
            pool.used,
        );
    }

    if seen_devs.is_empty() && sum_total == 0 {
        if let Some(ov_fs) = overlay_root_fstype(&entries, &topmost) {
            if let Some(vol) = stat_volume("/") {
                push_volume(
                    &mut sum_total,
                    &mut sum_used,
                    &mut breakdown,
                    "/".to_string(),
                    ov_fs,
                    vol.total,
                    vol.used,
                );
            }
        }
    }

    breakdown.sort_by(|a, b| a.mount.cmp(&b.mount));
    breakdown.truncate(MAX_DISK_MOUNTS);
    (sum_total, sum_used, breakdown)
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
