//! Host zoneinfo resolution for hub local time and per-node billing calendars.

use std::{
    collections::HashMap,
    path::PathBuf,
    sync::{Arc, LazyLock, Mutex},
};
use chrono::{DateTime, Duration, FixedOffset, Local, NaiveDate, NaiveDateTime, TimeZone, Timelike, Utc};

// An absent rule set follows the host, not a fixed copy of its current offset.
#[derive(Clone, Default, Debug)]
pub(crate) struct Zone(Option<Arc<Rules>>);

#[derive(Debug)]
struct Rules {
    key: Arc<str>,
    data: tz::TimeZone,
}

impl PartialEq for Zone {
    fn eq(&self, other: &Self) -> bool {
        self.name() == other.name()
    }
}

static ZONE_CACHE: LazyLock<Mutex<HashMap<Arc<str>, Arc<Rules>>>> = LazyLock::new(Default::default);

fn tzdata_root() -> PathBuf {
    std::env::var_os("TZDIR")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/usr/share/zoneinfo"))
}

fn is_valid_iana_name(candidate: &str) -> bool {
    candidate.len() <= 64 && candidate.split('/').all(|part| {
        !part.is_empty() && part.bytes().all(|ch| ch.is_ascii_alphanumeric() || b"_+-".contains(&ch))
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
            let entries = std::fs::read_dir(&path).ok()?;
            let exact = std::ffi::OsStr::new(part);
            entries.flatten().find(|item| item.file_name() == exact)?;
            path.push(part);
        }
    }
    std::fs::read(root.join(name)).ok()
}

impl Zone {
    fn name(&self) -> Option<&str> {
        self.0.as_ref().map(|rules| rules.key.as_ref())
    }

    pub(crate) fn parse(raw: &str) -> Option<Self> {
        if raw.is_empty() {
            return Some(Self::default());
        }
        if let Some(hit) = crate::db::lock(&ZONE_CACHE).get(raw) {
            return Some(Self(Some(Arc::clone(hit))));
        }
        is_valid_iana_name(raw).then_some(())?;
        // File I/O and tz parsing should never block unrelated cache hits.
        // An explicit UTC setting must never follow the host's local
        // midnight, even on Windows or minimal images without tzdata.
        let data = match raw {
            "UTC" | "Etc/UTC" => tz::TimeZone::utc(),
            _ => tz::TimeZone::from_tz_data(&read_zone_file(raw)?).ok()?,
        };
        let key = Arc::<str>::from(raw);
        let mut cache = crate::db::lock(&ZONE_CACHE);
        let rules = cache.entry(key.clone()).or_insert_with(|| Arc::new(Rules { key, data }));
        Some(Self(Some(rules.clone())))
    }

    pub(crate) fn missing_database() -> bool {
        !tzdata_root().join("UTC").exists()
    }

    pub(crate) fn hub(configured: Option<&str>) -> Self {
        configured.and_then(Self::parse).unwrap_or_default()
    }

    pub(crate) fn billing(node_tz: &str, fallback: &Self) -> Self {
        if node_tz.is_empty() {
            return fallback.clone();
        }
        Self::parse(node_tz).unwrap_or_else(|| fallback.clone())
    }

    pub(crate) fn offset(&self, utc: DateTime<Utc>) -> FixedOffset {
        let Some(rules) = self.0.as_ref() else { return *utc.with_timezone(&Local).offset() };
        let seconds = rules.data.find_local_time_type(utc.timestamp()).map_or(0, |info| info.ut_offset());
        FixedOffset::east_opt(seconds).unwrap_or(chrono::Offset::fix(&Utc))
    }

    pub(crate) fn local(&self, utc: DateTime<Utc>) -> DateTime<FixedOffset> {
        utc.with_timezone(&self.offset(utc))
    }

    pub(crate) fn date(&self, utc: DateTime<Utc>) -> NaiveDate {
        self.local(utc).date_naive()
    }

    fn resolve_exact(&self, wall: NaiveDateTime) -> Option<DateTime<Utc>> {
        if self.0.is_none() {
            return Local.from_local_datetime(&wall).earliest().map(|dt| dt.with_timezone(&Utc));
        }
        // The largest matching offset gives the earlier instant during a
        // fold. Use a stack array: a skipped hour may require 60 attempts.
        let pivot = wall.and_utc();
        let mut offsets = [-1, 0, 1].map(|d| self.offset(pivot + Duration::days(d)).local_minus_utc());
        offsets.sort_unstable();
        for i in (0..offsets.len()).rev() {
            let offset = offsets[i];
            if offsets.get(i + 1) != Some(&offset) {
                let instant = pivot - Duration::seconds(i64::from(offset));
                if self.offset(instant).local_minus_utc() == offset {
                    return Some(instant);
                }
            }
        }
        None
    }

    pub(crate) fn instant(&self, wall: NaiveDateTime) -> DateTime<Utc> {
        self.resolve_exact(wall).or_else(|| {
            let start = wall.with_second(0).unwrap_or(wall);
            (1..=1440).find_map(|n| self.resolve_exact(start + Duration::minutes(n)))
        }).unwrap_or_else(|| wall.and_utc())
    }

    pub(crate) fn names() -> Vec<String> {
        let root = tzdata_root();
        let mut list = Vec::new();
        let table = ["zone1970.tab", "zone.tab"].into_iter().find_map(|file| std::fs::read_to_string(root.join(file)).ok());
        if let Some(text) = table {
            let rows = text.lines().filter(|line| !line.starts_with('#'));
            let names = rows.filter_map(|line| line.split('\t').nth(2));
            list.extend(names.filter(|key| is_valid_iana_name(key)).map(String::from));
        }
        let mut list = crate::sorted_selection(list);
        list.retain(|name| name != "UTC");
        list.insert(0, "UTC".to_owned());
        list
    }

    pub(crate) fn describe(&self) -> String {
        let label = self.name().map(String::from).unwrap_or_else(|| match Self::system_name() {
            sys if sys.is_empty() => "the system zone".to_owned(),
            sys => format!("the system zone, {sys}"),
        });
        let seconds = self.offset(Utc::now()).local_minus_utc();
        format!("{label} ({})", utc_offset(seconds))
    }

    pub(crate) fn system_name() -> String {
        let env = std::env::var("TZ").ok();
        if let Some(value) = env.as_deref().map(|s| s.trim_start_matches(':')).filter(|s| !s.is_empty()) {
            return value.rsplit("zoneinfo/").next().unwrap_or(value).to_owned();
        }
        let link = std::fs::read_link("/etc/localtime").ok();
        match link.as_ref().and_then(|path| path.to_str()?.rsplit_once("zoneinfo/")) {
            Some((_, zone)) => zone.to_owned(),
            None => std::fs::read_to_string("/etc/timezone").map_or_else(|_| String::new(), |s| s.trim().to_owned()),
        }
    }
}

pub(crate) fn utc_offset(offset_secs: i32) -> String {
    let prefix = if offset_secs < 0 { '-' } else { '+' };
    let total_mins = offset_secs.unsigned_abs() / 60;
    format!("UTC{prefix}{:02}:{:02}", total_mins / 60, total_mins % 60)
}

scenarios! {
    shared {
        fn parse_wall(spec: &str) -> NaiveDateTime {
            NaiveDateTime::parse_from_str(spec, "%Y-%m-%d %H:%M:%S").unwrap()
        }
    }

    @check {
        explicit_utc_does_not_depend_on_host_zoneinfo {
            let now = parse_wall("2026-12-12 00:02:00").and_utc();
            for name in ["UTC", "Etc/UTC"] {
                let zone = Zone::hub(Some(name));
                assert_eq!(zone.name(), Some(name));
                assert_eq!(zone.offset(now).local_minus_utc(), 0);
                assert_eq!(zone.instant(now.naive_utc()), now);
                assert_eq!(Zone::billing(name, &Zone::default()), zone);
            }
            let catalog = Zone::names();
            assert_eq!(catalog.first().map(String::as_str), Some("UTC"));
            assert_eq!(catalog.iter().filter(|name| *name == "UTC").count(), 1);
        }

        parse_validation_and_zone_catalog {
            assert_eq!(Zone::parse(""), Some(Zone::default()));
            let cn = Zone::parse("Asia/Shanghai").unwrap();
            assert_eq!(cn.name(), Some("Asia/Shanghai"));
            let again = Zone::parse("Asia/Shanghai").unwrap();
            assert!(Arc::ptr_eq(cn.0.as_ref().unwrap(), again.0.as_ref().unwrap()));
            for (invalid, reason) in [
                ("asia/shanghai", "noncanonical case"),
                ("UTC+8", "UTC offset"),
                ("CST-8", "POSIX offset"),
                ("../zoneinfo/UTC", "traversal"),
                ("/etc/localtime", "absolute path"),
                ("Asia//Shanghai", "empty segment"),
                ("zone.tab", "catalog, not a zone"),
            ] {
                assert_eq!(Zone::parse(invalid), None, "{reason}: unexpectedly parsed {invalid}");
            }

            let pacific = Zone::parse("America/Los_Angeles").unwrap();
            assert_eq!(Zone::billing("", &pacific), pacific);
            assert_eq!(Zone::billing("Invalid/Zone", &pacific), pacific);
            assert_eq!(Zone::hub(Some("Invalid/Zone")), Zone::default());

            let catalog = Zone::names();
            assert_eq!(catalog.first().map(String::as_str), Some("UTC"));
            assert!(catalog.iter().any(|z| z == "Asia/Kolkata"));
            assert!(!catalog.iter().any(|z| z == "Asia/Calcutta"));
            assert!(catalog.iter().all(|z| Zone::parse(z).is_some()));

            assert_eq!(utc_offset(5 * 3600 + 45 * 60), "UTC+05:45");
            assert_eq!(utc_offset(-(3 * 3600 + 30 * 60)), "UTC-03:30");
        }

        dst_transitions_and_fractional_offsets {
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
}
