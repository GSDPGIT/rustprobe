//! Shared timing and publication for low-frequency hardware samples.
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
#[cfg(any(target_os = "linux", target_os = "macos"))]
use std::{
    io::Read,
    process::{Command, Stdio},
};

#[derive(Default)]
pub(super) struct Refresh(Option<Instant>);

impl Refresh {
    pub fn due(&mut self, now: Instant, interval: Duration) -> bool {
        if self.0.is_some_and(|last| now.saturating_duration_since(last) < interval) {
            return false;
        }
        self.0 = Some(now);
        true
    }
}

#[cfg(any(windows, target_os = "macos"))]
pub(super) fn device_temperature(gpus: &[super::GpuInfo], disks: &[super::SmartInfo]) -> Option<f32> {
    gpus.iter()
        .filter_map(|g| g.temp)
        .chain(disks.iter().filter_map(|s| s.temp))
        .reduce(f64::max)
        .map(|t| t as f32)
}

#[cfg(any(windows, target_os = "macos"))]
pub(super) type DeviceFeed = Background<(Vec<super::GpuInfo>, Vec<super::SmartInfo>, Option<f32>)>;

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

    let started = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(_)) => return reader.join().ok().filter(|b| !b.is_empty()),
            Ok(None) if started.elapsed() < deadline => std::thread::sleep(Duration::from_millis(15)),
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
        }
    }
}

#[test]
fn polling_deadlines_follow_actual_samples_and_changed_intervals() {
    let mut refresh = Refresh::default();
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
