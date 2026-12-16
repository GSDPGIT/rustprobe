//! Shared timing and publication for low-frequency hardware samples.
use std::{sync::{Arc, Mutex}, time::{Duration, Instant}};
#[cfg(any(target_os = "linux", target_os = "macos"))]
use std::{
    io::Read,
    process::{Command, Stdio},
};

#[derive(Default)]
pub(super) struct Refresh(Option<Instant>);

impl Refresh {
    pub fn due(&mut self, now: Instant, interval: Duration) -> bool {
        let ready = self.0.is_none_or(|last| now.saturating_duration_since(last) >= interval);
        if ready {
            self.0 = Some(now);
        }
        ready
    }
}

#[cfg(any(windows, target_os = "macos"))]
pub(super) use sensors::{device_poll, DeviceFeed, GPU_CADENCE};

#[cfg(any(windows, target_os = "macos"))]
mod sensors {
    use super::{Background, Duration, Instant, Refresh};
    use crate::collect::{shared, GpuInfo, Samples, SmartInfo};

    pub(in crate::collect) const GPU_CADENCE: Duration = Duration::from_secs(3);

    type Devices = (Samples<GpuInfo>, Samples<SmartInfo>, Option<f32>);

    pub(in crate::collect) type DeviceFeed = Background<Devices>;

    // None means the driver skipped this poll; Some(empty) clears a device list.
    // Both the background slot and outgoing metrics borrow the same sample storage.
    pub(in crate::collect) fn device_poll(
        mut read: impl FnMut(Instant, bool) -> (Option<Vec<GpuInfo>>, Option<Vec<SmartInfo>>),
    ) -> impl FnMut(Instant) -> Devices {
        let mut refresh = Refresh::default();
        let mut sensors = Devices::default();
        move |now| {
            let (video, storage) = read(now, refresh.due(now, Duration::from_secs(600)));
            if video.is_some() || storage.is_some() {
                let (gpus, disks, hottest) = &mut sensors;
                if let Some(list) = video {
                    *gpus = shared(list);
                }
                if let Some(list) = storage {
                    *disks = shared(list);
                }
                let gpu = gpus.iter().flat_map(|list| list.iter().filter_map(|g| g.temp));
                let disk = disks.iter().flat_map(|list| list.iter().filter_map(|s| s.temp));
                *hottest = gpu.chain(disk).reduce(f64::max).map(|t| t as f32);
            }
            sensors.clone()
        }
    }
}

pub(super) struct Background<T>(Arc<Mutex<T>>);

impl<T: Default + Clone + Send + 'static> Background<T> {
    pub fn start(name: &str, period: Duration, poll: impl FnMut(Instant) -> T + Send + 'static) -> Self {
        Self::start_with(name, period, move || Some(poll))
    }

    // The factory crosses threads, not the native handles that it opens.
    pub fn start_with<F: FnMut(Instant) -> T>(
        name: &str,
        period: Duration,
        setup: impl FnOnce() -> Option<F> + Send + 'static,
    ) -> Self {
        let cache = Arc::new(Mutex::new(T::default()));
        let sink = Arc::downgrade(&cache);
        let worker = std::thread::Builder::new().name(name.into()).spawn(move || {
            let Some(mut poll) = setup() else { return };
            while sink.strong_count() > 0 {
                // Never hold a lock or keep the collector alive while waiting on hardware.
                let sample = poll(Instant::now());
                let Some(shared) = sink.upgrade() else { return };
                if let Ok(mut slot) = shared.lock() {
                    *slot = sample;
                }
                drop(shared);
                let mut remaining = period;
                while !remaining.is_zero() && sink.strong_count() > 0 {
                    let step = remaining.min(Duration::from_millis(500));
                    std::thread::sleep(step);
                    remaining -= step;
                }
            }
        });
        if let Err(err) = worker {
            eprintln!("cannot start {name} hardware worker: {err}");
        }
        Self(cache)
    }

    pub fn inspect<R: Default>(&self, read: impl FnOnce(&T) -> R) -> R {
        self.0.lock().map(|slot| read(&slot)).unwrap_or_default()
    }

    pub fn read(&self) -> T {
        self.inspect(Clone::clone)
    }
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
/// Spawns a read-only diagnostic tool (`smartctl` / `nvidia-smi`), drains stdout on a helper
/// thread to prevent OS pipe-buffer deadlocks, and kills the child if `deadline` elapses.
pub(super) fn run_cmd_bounded(program: &str, args: &[&str], deadline: Duration) -> Option<Vec<u8>> {
    let mut child = Command::new(program)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;

    let mut stdout = child.stdout.take()?;
    let reader = std::thread::spawn(move || {
        let mut data = Vec::with_capacity(4096);
        let _ = (&mut stdout).take(128 * 1024).read_to_end(&mut data);
        data
    });

    let since = Instant::now();
    while let Ok(status) = child.try_wait() {
        if status.is_some() {
            return reader.join().ok().filter(|b| !b.is_empty());
        }
        if since.elapsed() >= deadline {
            break;
        }
        std::thread::sleep(Duration::from_millis(15));
    }
    let _ = child.kill();
    let _ = child.wait();
    None
}

scenarios!(@group check (mut refresh = Refresh::default()) {
    polling_deadlines_follow_actual_samples_and_changed_intervals {
        let start = Instant::now();
        let gap = Duration::from_secs(10);
        assert!(refresh.due(start, gap));
        assert!(!refresh.due(start + gap / 2, gap));
        assert!(refresh.due(start + gap, gap));
        assert!(!refresh.due(start, gap));
        assert!(refresh.due(start + gap * 3, gap));
        assert!(!refresh.due(start + gap * 3, gap));
        assert!(refresh.due(start + gap * 3 + gap / 2, gap / 2));
    }
});

#[cfg(any(windows, target_os = "macos"))]
scenarios!(@group check {
    device_cache_expires_at_ten_minutes_and_accepts_an_empty_refresh {
        let start = Instant::now();
        let mut poll = device_poll(|at, due| {
            let disks = due.then(|| {
                let sample = super::hw_parsers::parse_smartctl_json(
                    "fixture",
                    br#"{"model_name":"disk","temperature":{"current":41}}"#,
                );
                sample.filter(|_| at == start).into_iter().collect()
            });
            (None, disks)
        });
        let first = poll(start);
        let cached = poll(start + Duration::from_secs(599));
        assert_eq!(first.2, Some(41.0));
        assert_eq!(cached.2, Some(41.0));
        assert!(Arc::ptr_eq(&first.1.unwrap(), &cached.1.unwrap()));
        assert_eq!(poll(start + Duration::from_secs(600)).2, None);
    }
});
