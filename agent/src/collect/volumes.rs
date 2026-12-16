//! Shared mount parsing and dataset accounting for disk and pool reports.
use std::{borrow::Cow, collections::{HashMap, HashSet}};

#[cfg(unix)]
fn dataset_bytes(blocks: u64, free: u64, available: u64, unit: u64) -> (u64, u64) {
    let used = blocks.saturating_sub(free);
    (used.saturating_mul(unit), available.saturating_mul(unit))
}

#[cfg(target_os = "linux")]
#[derive(Clone, Copy, Debug)]
pub(super) struct VolumeStat {
    pub(super) total: u64,
    pub(super) used: u64,
    pub(super) avail: u64,
    pub(super) fsid: u64,
}

#[cfg(target_os = "linux")]
impl VolumeStat {
    pub(super) fn read(mountpoint: &str) -> Option<VolumeStat> {
        let raw = rustix::fs::statvfs(mountpoint).ok()?;
        let unit = if raw.f_frsize > 0 { raw.f_frsize } else { raw.f_bsize };
        let (used, avail) = dataset_bytes(raw.f_blocks, raw.f_bfree, raw.f_bavail, unit);
        Some(VolumeStat {
            total: raw.f_blocks.saturating_mul(unit),
            used,
            avail,
            fsid: raw.f_fsid,
        })
    }

    pub(super) fn usage(self) -> (u64, u64) {
        (self.total, self.used)
    }

    pub(super) fn dataset(self) -> (u64, u64) {
        (self.used, self.avail)
    }
}

#[cfg(target_os = "linux")]
fn unix_statvfs_used_avail(mount: &str) -> Option<(u64, u64)> {
    VolumeStat::read(mount).map(VolumeStat::dataset)
}

#[cfg(all(unix, not(target_os = "linux")))]
#[allow(clippy::unnecessary_cast)] // Counter widths vary by Unix target.
fn unix_statvfs_used_avail(mount: &str) -> Option<(u64, u64)> {
    let c_mount = std::ffi::CString::new(mount).ok()?;
    let mut st: libc::statvfs = unsafe { std::mem::zeroed() };
    let rc = unsafe { libc::statvfs(c_mount.as_ptr(), &raw mut st) };
    (rc == 0).then_some(())?;
    let unit = if st.f_frsize > 0 { st.f_frsize as u64 } else { st.f_bsize as u64 };
    Some(dataset_bytes(st.f_blocks as u64, st.f_bfree as u64, st.f_bavail as u64, unit))
}

pub(crate) fn iter_mount_entries(table: &str) -> impl DoubleEndedIterator<Item = (&str, &str, &str)> {
    table.lines().filter_map(|row| {
        let mut cols = row.split_whitespace();
        Some((cols.next()?, cols.next()?, cols.next()?))
    })
}

pub(super) fn pool_of(device: &str) -> &str {
    device.split_once('/').map_or(device, |(name, _)| name)
}

pub(super) fn mount_path(raw: &str) -> Cow<'_, str> {
    if raw.contains("\\040") { raw.replace("\\040", " ").into() } else { raw.into() }
}

#[derive(Default)]
pub(crate) struct ZfsUsage<'a> {
    datasets: HashSet<&'a str>,
    pools: HashMap<&'a str, Pool<'a>>,
}

pub(crate) struct Pool<'a> {
    pub(super) mount: Cow<'a, str>,
    pub(super) used: u64,
    available: u64,
}

impl Pool<'_> {
    pub(super) fn size(&self) -> u64 {
        self.used.saturating_add(self.available)
    }
}

impl<'a> ZfsUsage<'a> {
    #[cfg(unix)]
    pub(crate) fn from_mounts(table: &'a str) -> Self {
        let mut usage = Self::default();
        for (device, path, kind) in iter_mount_entries(table) {
            if kind == "zfs" {
                usage.record(device, path, unix_statvfs_used_avail);
            }
        }
        usage
    }

    pub(crate) fn capacity(&self, name: &str) -> (u64, u64) {
        self.pools.get(name).map_or((0, 0), |pool| (pool.size(), pool.used))
    }

    // Datasets share free space. Count the first mount of each dataset,
    // sum the used bytes, and keep one free-space reading per pool.
    pub fn record(&mut self, device: &'a str, path: &'a str, stat: impl FnOnce(&str) -> Option<(u64, u64)>) {
        if device.contains('@') || !self.datasets.insert(device) {
            return;
        }
        let mount = mount_path(path);
        let Some((used, available)) = stat(&mount) else { return };
        use std::collections::hash_map::Entry;
        match self.pools.entry(pool_of(device)) {
            Entry::Vacant(slot) => {
                slot.insert(Pool { mount, used, available });
            }
            Entry::Occupied(mut slot) => {
                let pool = slot.get_mut();
                pool.used = pool.used.saturating_add(used);
                pool.available = pool.available.max(available);
                if mount.len() < pool.mount.len() {
                    pool.mount = mount;
                }
            }
        }
    }

    #[cfg(any(target_os = "linux", test))]
    pub fn pools(self) -> impl Iterator<Item = (&'a str, Pool<'a>)> {
        self.pools.into_iter()
    }
}

scenarios!(@group check (mut usage = ZfsUsage::default()) {
    datasets_share_free_space_and_keep_the_first_shortest_mount {
        let table = "a/data /long/path zfs\na/data /repeat zfs\na@snap /snap zfs\na/log /a\\040b zfs\na/etc /etc zfs";
        for (dev, path, _) in iter_mount_entries(table) {
            usage.record(dev, path, |mount| match mount {
                "/long/path" => Some((10, 20)),
                "/a b" => Some((15, 40)),
                "/etc" => Some((5, 30)),
                _ => unreachable!(),
            });
        }
        let mut pools = usage.pools();
        let (name, pool) = pools.next().expect("one ZFS pool");
        assert_eq!((name, pool.mount.as_ref(), pool.used, pool.size()), ("a", "/a b", 30, 70));
        assert!(pools.next().is_none());
    }
});
