//! Shared mount parsing and dataset accounting for disk and pool reports.
use std::{borrow::Cow, collections::{HashMap, HashSet}};

// Use the same width-normalized statvfs counters on Linux and BSD.
// Dataset capacity excludes reserved blocks; disk usage does not.
#[cfg(target_family = "unix")]
#[derive(Debug, Clone, Copy)]
pub(super) struct VolumeStat {
    pub(super) used: u64,
    pub(super) avail: u64,
    #[cfg(target_os = "linux")]
    pub(super) total: u64,
    #[cfg(target_os = "linux")]
    pub(super) fsid: u64,
}

#[cfg(target_family = "unix")]
impl VolumeStat {
    pub(super) fn read(mount: &str) -> Option<Self> {
        let raw = rustix::fs::statvfs(mount).ok()?;
        let unit = if raw.f_frsize > 0 { raw.f_frsize } else { raw.f_bsize };
        Some(Self {
            used: raw.f_blocks.saturating_sub(raw.f_bfree).saturating_mul(unit),
            avail: raw.f_bavail.saturating_mul(unit),
            #[cfg(target_os = "linux")]
            total: raw.f_blocks.saturating_mul(unit),
            #[cfg(target_os = "linux")]
            fsid: raw.f_fsid,
        })
    }

    #[cfg(target_os = "linux")]
    pub(super) fn usage(self) -> (u64, u64) {
        (self.total, self.used)
    }

    pub(super) fn dataset(self) -> (u64, u64) {
        (self.used, self.avail)
    }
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
    match raw.contains("\\040") {
        true => Cow::Owned(raw.replace("\\040", " ")),
        false => Cow::Borrowed(raw),
    }
}

#[derive(Debug, Default)]
pub(crate) struct ZfsUsage<'a> {
    datasets: HashSet<&'a str>,
    pools: HashMap<&'a str, Pool<'a>>,
}

#[derive(Debug)]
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
    #[cfg(target_family = "unix")]
    pub(crate) fn from_mounts(table: &'a str) -> Self {
        let mut usage = Self::default();
        for (device, path, kind) in iter_mount_entries(table) {
            if kind == "zfs" {
                usage.record(device, path, |mount| VolumeStat::read(mount).map(VolumeStat::dataset));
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
        if !device.contains('@') && self.datasets.insert(device) {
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
