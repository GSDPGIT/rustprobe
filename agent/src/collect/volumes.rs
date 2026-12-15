//! Shared mount parsing and dataset accounting for disk and pool reports.
use std::borrow::Cow;
use std::collections::{HashMap, HashSet};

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
    pub mount: Cow<'a, str>,
    pub used: u64,
    available: u64,
}

impl Pool<'_> {
    pub fn size(&self) -> u64 {
        self.used.saturating_add(self.available)
    }
}

impl<'a> ZfsUsage<'a> {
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

    pub fn pools(self) -> impl Iterator<Item = (&'a str, Pool<'a>)> {
        self.pools.into_iter()
    }
}

#[test]
fn datasets_share_free_space_and_keep_the_first_shortest_mount() {
    let mut usage = ZfsUsage::default();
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
