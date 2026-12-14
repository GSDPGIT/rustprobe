//! Host zoneinfo resolution for hub local time and per-node billing calendars.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, LazyLock, Mutex};

use chrono::{
    DateTime, Duration, FixedOffset, Local, NaiveDate, NaiveDateTime, Offset, TimeZone, Timelike,
    Utc,
};

#[derive(Clone, Debug)]
pub enum Zone {
    System,
    Named(Arc<Named>),
}

#[derive(Debug)]
pub struct Named {
    pub name: String,
    tz_rules: tz::TimeZone,
}

impl PartialEq for Zone {
    fn eq(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::System, Self::System) => true,
            (Self::Named(lhs), Self::Named(rhs)) => lhs.name == rhs.name,
            _ => false,
        }
    }
}

static ZONE_CACHE: LazyLock<Mutex<HashMap<String, Arc<Named>>>> = LazyLock::new(Default::default);

fn tzdata_root() -> PathBuf {
    std::env::var_os("TZDIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/usr/share/zoneinfo"))
}

fn is_valid_iana_name(candidate: &str) -> bool {
    if candidate.len() > 64 {
        return false;
    }
    candidate.split('/').all(|seg| {
        !seg.is_empty()
            && seg != "."
            && seg != ".."
            && seg
                .bytes()
                .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, b'_' | b'+' | b'-'))
    })
}

fn read_zone_file(name: &str) -> Option<Vec<u8>> {
    let root = tzdata_root();
    // Windows normally ignores case. Match the actual IANA spelling on
    // cache misses, including aliases not listed in zone.tab.
    #[cfg(windows)]
    {
        let mut path = root.clone();
        for part in name.split('/') {
            if !std::fs::read_dir(&path)
                .ok()?
                .flatten()
                .any(|entry| entry.file_name() == std::ffi::OsStr::new(part))
            {
                return None;
            }
            path.push(part);
        }
    }
    std::fs::read(root.join(name)).ok()
}

impl Zone {
    pub fn parse(raw: &str) -> Option<Self> {
        if raw.is_empty() {
            return Some(Self::System);
        }
        if !is_valid_iana_name(raw) {
            return None;
        }
        let mut cache = ZONE_CACHE.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(hit) = cache.get(raw) {
            return Some(Self::Named(Arc::clone(hit)));
        }
        let payload = read_zone_file(raw)?;
        let tz_rules = tz::TimeZone::from_tz_data(&payload).ok()?;
        let entry = Arc::new(Named {
            name: raw.to_owned(),
            tz_rules,
        });
        cache.insert(raw.to_owned(), Arc::clone(&entry));
        Some(Self::Named(entry))
    }

    pub fn missing_database() -> bool {
        !tzdata_root().join("UTC").exists()
    }

    pub fn hub(configured: Option<&str>) -> Self {
        configured.and_then(Self::parse).unwrap_or(Self::System)
    }

    pub fn billing(node_tz: &str, fallback: &Self) -> Self {
        if node_tz.is_empty() {
            return fallback.clone();
        }
        Self::parse(node_tz).unwrap_or_else(|| fallback.clone())
    }

    pub fn offset(&self, utc: DateTime<Utc>) -> FixedOffset {
        match self {
            Self::System => utc.with_timezone(&Local).offset().fix(),
            Self::Named(named) => {
                let secs = named
                    .tz_rules
                    .find_local_time_type(utc.timestamp())
                    .map_or(0, |info| info.ut_offset());
                FixedOffset::east_opt(secs).unwrap_or_else(|| {
                    FixedOffset::east_opt(0).expect("UTC+0 offset is always valid")
                })
            }
        }
    }

    pub fn local(&self, utc: DateTime<Utc>) -> DateTime<FixedOffset> {
        utc.with_timezone(&self.offset(utc))
    }

    pub fn date(&self, utc: DateTime<Utc>) -> NaiveDate {
        self.local(utc).date_naive()
    }

    fn resolve_exact(&self, wall: NaiveDateTime) -> Option<DateTime<Utc>> {
        match self {
            Self::System => Local
                .from_local_datetime(&wall)
                .earliest()
                .map(|dt| dt.with_timezone(&Utc)),
            Self::Named(_) => {
                let pivot = wall.and_utc();
                let mut candidates: Vec<i32> = [-1i64, 0, 1]
                    .into_iter()
                    .map(|shift| self.offset(pivot + Duration::days(shift)).local_minus_utc())
                    .collect();
                candidates.sort_unstable_by(|a, b| b.cmp(a));
                candidates.dedup();
                candidates
                    .into_iter()
                    .map(|off| pivot - Duration::seconds(i64::from(off)))
                    .find(|&ts| self.offset(ts).local_minus_utc() == (pivot - ts).num_seconds() as i32)
            }
        }
    }

    pub fn instant(&self, wall: NaiveDateTime) -> DateTime<Utc> {
        if let Some(hit) = self.resolve_exact(wall) {
            return hit;
        }
        let base_min = wall.with_second(0).unwrap_or(wall);
        (1..=1440)
            .find_map(|mins| self.resolve_exact(base_min + Duration::minutes(mins)))
            .unwrap_or_else(|| wall.and_utc())
    }

    pub fn names() -> Vec<String> {
        let root = tzdata_root();
        let tab = std::fs::read_to_string(root.join("zone1970.tab"))
            .or_else(|_| std::fs::read_to_string(root.join("zone.tab")))
            .unwrap_or_default();
        let mut list: Vec<String> = tab
            .lines()
            .filter(|ln| !ln.starts_with('#'))
            .filter_map(|ln| ln.split('\t').nth(2))
            .filter(|z| is_valid_iana_name(z))
            .map(str::to_owned)
            .collect();
        list.sort_unstable();
        list.dedup();
        if root.join("UTC").is_file() {
            list.insert(0, "UTC".to_owned());
        }
        list
    }

    pub fn describe(&self) -> String {
        let off = utc_offset(self.offset(Utc::now()).local_minus_utc());
        match self {
            Self::Named(named) => format!("{} ({off})", named.name),
            Self::System => {
                let sys = Self::system_name();
                if sys.is_empty() {
                    format!("the system zone ({off})")
                } else {
                    format!("the system zone, {sys} ({off})")
                }
            }
        }
    }

    pub fn system_name() -> String {
        if let Ok(env_tz) = std::env::var("TZ") {
            let trimmed = env_tz.trim_start_matches(':');
            if !trimmed.is_empty() {
                return trimmed
                    .rsplit_once("zoneinfo/")
                    .map_or(trimmed, |(_, z)| z)
                    .to_owned();
            }
        }
        if let Ok(link) = std::fs::read_link("/etc/localtime") {
            if let Some((_, z)) = link.to_str().and_then(|s| s.rsplit_once("zoneinfo/")) {
                return z.to_owned();
            }
        }
        std::fs::read_to_string("/etc/timezone")
            .map(|s| s.trim().to_owned())
            .unwrap_or_default()
    }
}

pub fn utc_offset(offset_secs: i32) -> String {
    let prefix = if offset_secs < 0 { '-' } else { '+' };
    let total_mins = offset_secs.unsigned_abs() / 60;
    format!("UTC{prefix}{:02}:{:02}", total_mins / 60, total_mins % 60)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse_wall(spec: &str) -> NaiveDateTime {
        NaiveDateTime::parse_from_str(spec, "%Y-%m-%d %H:%M:%S").unwrap()
    }

    #[test]
    fn parse_validation_and_zone_catalog() {
        assert_eq!(Zone::parse(""), Some(Zone::System));
        assert!(matches!(Zone::parse("Asia/Shanghai"), Some(Zone::Named(z)) if z.name == "Asia/Shanghai"));
        for invalid in [
            "asia/shanghai",
            "UTC+8",
            "CST-8",
            "../zoneinfo/UTC",
            "/etc/localtime",
            "Asia//Shanghai",
            "zone.tab",
        ] {
            assert_eq!(Zone::parse(invalid), None, "unexpectedly parsed {invalid}");
        }

        let pacific = Zone::parse("America/Los_Angeles").unwrap();
        assert_eq!(Zone::billing("", &pacific), pacific);
        assert_eq!(Zone::billing("Invalid/Zone", &pacific), pacific);
        assert_eq!(Zone::hub(Some("Invalid/Zone")), Zone::System);

        let catalog = Zone::names();
        assert_eq!(catalog.first().map(String::as_str), Some("UTC"));
        assert!(catalog.iter().any(|z| z == "Asia/Kolkata"));
        assert!(!catalog.iter().any(|z| z == "Asia/Calcutta"));
        assert!(catalog.iter().all(|z| Zone::parse(z).is_some()));

        assert_eq!(utc_offset(5 * 3600 + 45 * 60), "UTC+05:45");
        assert_eq!(utc_offset(-(3 * 3600 + 30 * 60)), "UTC-03:30");
    }

    #[test]
    fn dst_transitions_and_fractional_offsets() {
        let la = Zone::parse("America/Los_Angeles").unwrap();
        let to_utc = |s: &str| parse_wall(s).and_utc();

        assert_eq!(la.instant(parse_wall("2026-03-08 02:30:17")), to_utc("2026-03-08 10:00:00"));
        assert_eq!(la.instant(parse_wall("2026-11-01 01:30:00")), to_utc("2026-11-01 08:30:00"));
        assert_eq!(la.instant(parse_wall("2026-11-01 02:30:00")), to_utc("2026-11-01 10:30:00"));
        assert_eq!(la.instant(parse_wall("2026-07-01 00:00:00")), to_utc("2026-07-01 07:00:00"));
        assert_eq!(la.date(to_utc("2026-07-01 06:59:59")).to_string(), "2026-06-30");
        assert_eq!(la.instant(parse_wall("2090-07-01 00:00:00")), to_utc("2090-07-01 07:00:00"));

        let syd = Zone::parse("Australia/Sydney").unwrap();
        assert_eq!(syd.instant(parse_wall("2026-04-05 00:00:00")), to_utc("2026-04-04 13:00:00"));
        assert_eq!(syd.instant(parse_wall("2026-04-05 02:30:00")), to_utc("2026-04-04 15:30:00"));
        assert_eq!(syd.instant(parse_wall("2026-10-04 02:30:00")), to_utc("2026-10-03 16:00:00"));

        let np = Zone::parse("Asia/Kathmandu").unwrap();
        assert_eq!(np.instant(parse_wall("2026-01-01 00:00:00")), to_utc("2025-12-31 18:15:00"));
    }
}
